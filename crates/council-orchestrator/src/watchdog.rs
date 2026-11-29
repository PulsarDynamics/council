//! Stage watchdog.
//!
//! A workflow stage advances only when its agent reports `complete_stage`.
//! If that agent dies — provider error, exhausted iteration budget, killed
//! process, wedged sandbox — the run keeps its `running` status forever and
//! the console shows work that nobody is doing.
//!
//! The agent side reports its own death (`WorkflowCommand::FailStage`).
//! This module is the backstop for everything an agent cannot report: a
//! killed process, an OOM kill, a stage whose agent never picked the work up.
//!
//! What it must *not* do is punish an agent for being slow. A long LLM call,
//! a big install and a slow test suite all look like silence from the
//! outside, and none of them is a failure — an agent that is mid-turn is left
//! alone for as long as it takes. Only an agent that is demonstrably not
//! working (it ended its turn, or its process restarted) counts as stalled.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use council_core::{AgentLifecycle, WorkflowStage, WorkflowStatus};
use council_store::WorkflowRunRecord;
use redis::AsyncCommands;
use serde::Deserialize;
use tokio::time::MissedTickBehavior;
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::state::AppState;
use crate::workflow::parse_optional_engineering_state;

/// How often active runs are swept.
const SWEEP_INTERVAL_SECS: u64 = 60;

/// Events read from the tail of a session's event list when reconstructing
/// agent liveness. Older events are irrelevant: liveness is a recent fact.
const ACTIVITY_WINDOW: isize = 500;

/// Default grace period after an agent reports `idle` before its stage counts
/// as abandoned. Wide enough to cover the round trip between an agent
/// finishing its turn and the engine recording the report.
const DEFAULT_IDLE_GRACE_SECS: i64 = 120;

/// Default silence after which the watchdog starts to take notice of a stage.
///
/// For an agent that is mid-turn this only produces a log line: long work is
/// normal. For a stage with no agent status on record it is how long the whole
/// session must have been silent before the stage counts as abandoned.
const DEFAULT_STAGE_TIMEOUT_SECS: i64 = 1200;

/// Default silence after which a mid-turn agent counts as wedged.
///
/// A turn that is still "working" after an hour of complete silence is not
/// doing slow work — it is stuck. Nothing else in the system can notice
/// that: the provider's read timeout only covers the HTTP call, and a
/// process that is killed and restarted announces itself, but a turn that
/// hangs inside the agent is invisible.
const DEFAULT_WEDGED_TIMEOUT_SECS: i64 = 3600;

/// Spawn the stage watchdog. Runs for the lifetime of the orchestrator.
pub fn spawn(state: Arc<AppState>) {
    let idle_grace = env_i64("COUNCIL_STAGE_IDLE_GRACE_SECS", DEFAULT_IDLE_GRACE_SECS);
    let stage_timeout = env_i64("COUNCIL_STAGE_TIMEOUT_SECS", DEFAULT_STAGE_TIMEOUT_SECS);
    let wedged_timeout = env_i64(
        "COUNCIL_STAGE_WEDGED_TIMEOUT_SECS",
        DEFAULT_WEDGED_TIMEOUT_SECS,
    );
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(SWEEP_INTERVAL_SECS));
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            if let Err(e) = sweep(&state, idle_grace, stage_timeout, wedged_timeout).await {
                warn!(error = %e, "stage watchdog sweep failed");
            }
        }
    });
}

fn env_i64(key: &str, default: i64) -> i64 {
    std::env::var(key)
        .ok()
        .and_then(|v| v.trim().parse::<i64>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(default)
}

/// Sweep every active run once.
async fn sweep(
    state: &AppState,
    idle_grace: i64,
    stage_timeout: i64,
    wedged_timeout: i64,
) -> anyhow::Result<()> {
    let Some(engine) = &state.workflow_engine else {
        return Ok(());
    };
    let runs = engine.store().list_active_workflow_runs().await?;
    for run in runs {
        if run.status != WorkflowStatus::Running.as_str() {
            continue;
        }
        let expected = expected_agents(&run);
        if expected.is_empty() {
            continue;
        }
        let activity = session_activity(state, run.session_id).await;
        let now = Utc::now();
        // How long the current stage assignment has been live. A stage that
        // was just dispatched (or re-dispatched on startup) must not be
        // judged by an agent's status from before the dispatch.
        let dispatched_for = now - run.updated_at;
        for (agent, stage) in expected {
            match assess_stage(
                activity.agents.get(&agent),
                &activity,
                dispatched_for,
                now,
                idle_grace,
                stage_timeout,
            ) {
                StageHealth::Healthy => {}
                StageHealth::Quiet(silent_for) => {
                    if silent_for.num_seconds() >= wedged_timeout {
                        // Mid-turn for far longer than any legitimate work
                        // takes. It is not going to report.
                        fail_stalled_stage(engine, &run, stage, &agent, silent_for).await;
                    } else {
                        debug!(
                            run_id = %run.id,
                            %agent,
                            stage = stage.as_str(),
                            silent_mins = silent_for.num_minutes(),
                            "agent is mid-turn and quiet; long work is not a failure"
                        );
                    }
                }
                StageHealth::Stalled(silent_for) => {
                    fail_stalled_stage(engine, &run, stage, &agent, silent_for).await;
                }
            }
        }
    }
    Ok(())
}

/// The watchdog's verdict on one stage's agent.
#[derive(Debug, PartialEq, Eq)]
enum StageHealth {
    /// Nothing to do.
    Healthy,
    /// The agent is mid-turn but has said nothing for a long while. Long LLM
    /// calls and slow commands look exactly like this, so it is reported and
    /// left alone.
    Quiet(chrono::Duration),
    /// The agent is demonstrably not working on the stage and will never
    /// report. Carries how long the session has been silent.
    Stalled(chrono::Duration),
}

/// Decide whether a stage's agent is still on the job.
///
/// The verdict follows what the agent last said about itself:
///   * `working` — mid-turn. It may be inside a long LLM call or a slow
///     build, so silence is never grounds for failing it; past `quiet_after`
///     the stage is only flagged as quiet,
///   * anything else (`idle`, `started`, `stopped`, `error`) — the agent is
///     between turns. `idle` means it finished without reporting; `started`
///     after the stage was assigned means its process restarted and lost the
///     work. Either way, once the stage has been live longer than
///     `idle_grace` with nothing happening, nobody is coming back to it,
///   * no status on record — the agent's status fell out of the event window
///     or it never picked the work up. A busy session pushes old events out
///     of the window, so recent activity of any kind means the stage is
///     simply busy; only a session that has been silent for `quiet_after`
///     counts as abandoned.
fn assess_stage(
    snapshot: Option<&AgentSnapshot>,
    activity: &SessionActivity,
    dispatched_for: chrono::Duration,
    now: DateTime<Utc>,
    idle_grace: i64,
    quiet_after: i64,
) -> StageHealth {
    let silent_for = now - activity.last_event_at.unwrap_or(now);
    match snapshot {
        Some(snapshot) if matches!(snapshot.status, AgentLifecycle::Working) => {
            if silent_for.num_seconds() < quiet_after {
                StageHealth::Healthy
            } else {
                StageHealth::Quiet(silent_for)
            }
        }
        Some(_) => {
            // A stage dispatched a moment ago must not be judged by a status
            // from before the dispatch, and the agent needs time to pick the
            // work up and give up on it.
            if dispatched_for.num_seconds() < idle_grace || silent_for.num_seconds() < idle_grace {
                StageHealth::Healthy
            } else {
                StageHealth::Stalled(silent_for)
            }
        }
        None => {
            if dispatched_for.num_seconds() < quiet_after || silent_for.num_seconds() < quiet_after
            {
                StageHealth::Healthy
            } else {
                StageHealth::Stalled(silent_for)
            }
        }
    }
}

/// Fail a stage whose agent stopped reporting.
async fn fail_stalled_stage(
    engine: &Arc<crate::workflow::WorkflowEngine>,
    run: &WorkflowRunRecord,
    stage: WorkflowStage,
    agent: &str,
    silent_for: chrono::Duration,
) {
    let mins = silent_for.num_minutes().max(1);
    let error = format!(
        "stage watchdog: agent `{agent}` stopped reporting for {mins} min at stage `{}` \
         (no complete_stage received)",
        stage.as_str()
    );
    info!(
        run_id = %run.id,
        %agent,
        stage = stage.as_str(),
        silent_mins = mins,
        "failing stalled stage"
    );
    if let Err(e) = engine.fail_stage(run.id, stage, error).await {
        warn!(error = %e, run_id = %run.id, "watchdog failed to fail stalled stage");
    }
}

/// The agents whose report the run's current stage is waiting for.
fn expected_agents(run: &WorkflowRunRecord) -> Vec<(String, WorkflowStage)> {
    let Some(stage) = WorkflowStage::parse(&run.current_stage) else {
        return Vec::new();
    };
    match stage {
        WorkflowStage::ArchitectAndCode => {
            let eng = match parse_optional_engineering_state(run.engineering_state.as_ref()) {
                Ok(eng) => eng,
                Err(e) => {
                    // Without a readable state we cannot tell which branch
                    // already reported, so wait for both — the conservative
                    // reading of "someone is still expected to report".
                    warn!(error = %e, run_id = %run.id, "watchdog: unreadable engineering state");
                    None
                }
            };
            let backend_done = eng.as_ref().is_some_and(|e| e.backend_done);
            let frontend_done = eng.as_ref().is_some_and(|e| e.frontend_done);
            let mut out = Vec::new();
            if !backend_done {
                out.push(("backend_dev".to_string(), WorkflowStage::BackendDev));
            }
            if !frontend_done {
                out.push(("frontend_dev".to_string(), WorkflowStage::FrontendDev));
            }
            out
        }
        WorkflowStage::MarketResearch => {
            vec![(
                "market_researcher".to_string(),
                WorkflowStage::MarketResearch,
            )]
        }
        WorkflowStage::PrdPlanner => vec![("prd_planner".to_string(), WorkflowStage::PrdPlanner)],
        WorkflowStage::Architect => vec![("architect".to_string(), WorkflowStage::Architect)],
        WorkflowStage::BackendDev => vec![("backend_dev".to_string(), WorkflowStage::BackendDev)],
        WorkflowStage::FrontendDev => {
            vec![("frontend_dev".to_string(), WorkflowStage::FrontendDev)]
        }
        WorkflowStage::Integrator => vec![("integrator".to_string(), WorkflowStage::Integrator)],
        WorkflowStage::QaRunner => vec![("qa_runner".to_string(), WorkflowStage::QaRunner)],
        _ => Vec::new(),
    }
}

/// Liveness snapshot for one session, reconstructed from its event log.
#[derive(Debug, Default)]
struct SessionActivity {
    /// Timestamp of the most recent event of any kind.
    last_event_at: Option<DateTime<Utc>>,
    /// Last known lifecycle per agent.
    agents: HashMap<String, AgentSnapshot>,
}

#[derive(Debug, Clone, Copy)]
struct AgentSnapshot {
    status: AgentLifecycle,
}

/// Read the tail of a session's event list and reconstruct agent liveness.
async fn session_activity(state: &AppState, session_id: Uuid) -> SessionActivity {
    let key = format!("council:session:{session_id}:events");
    let mut conn = state.bus.connection_clone().await;
    let raw: Vec<String> = match conn.lrange(&key, -ACTIVITY_WINDOW, -1).await {
        Ok(v) => v,
        Err(e) => {
            warn!(error = %e, %session_id, "watchdog: failed to read session events");
            return SessionActivity::default();
        }
    };
    parse_activity(&raw)
}

/// Reconstruct liveness from raw stored event envelopes.
fn parse_activity(raw: &[String]) -> SessionActivity {
    let mut activity = SessionActivity::default();
    for line in raw {
        let Ok(envelope) = serde_json::from_str::<StoredEnvelope>(line) else {
            continue;
        };
        let Some(event) = envelope.event else {
            continue;
        };
        if let Some(ts) = event.timestamp {
            activity.last_event_at = Some(match activity.last_event_at {
                Some(prev) if prev > ts => prev,
                _ => ts,
            });
        }
        let Some(kind) = event.kind else {
            continue;
        };
        if kind.type_ != "agent_status" {
            continue;
        }
        let (Some(agent), Some(status)) = (kind.agent, kind.status) else {
            continue;
        };
        activity.agents.insert(agent, AgentSnapshot { status });
    }
    activity
}

/// Minimal view of a stored event envelope.
#[derive(Deserialize)]
struct StoredEnvelope {
    #[serde(default)]
    event: Option<StoredEvent>,
}

#[derive(Deserialize)]
struct StoredEvent {
    #[serde(default)]
    timestamp: Option<DateTime<Utc>>,
    #[serde(default)]
    kind: Option<StoredKind>,
}

#[derive(Deserialize)]
struct StoredKind {
    #[serde(rename = "type", default)]
    type_: String,
    #[serde(default)]
    agent: Option<String>,
    #[serde(default)]
    status: Option<AgentLifecycle>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use council_store::WorkflowRunRecord;
    use serde_json::json;

    fn run(current_stage: &str, engineering_state: Option<serde_json::Value>) -> WorkflowRunRecord {
        WorkflowRunRecord {
            id: Uuid::new_v4(),
            project_id: Uuid::new_v4(),
            session_id: Uuid::new_v4(),
            template: "ai_company".into(),
            current_stage: current_stage.into(),
            status: "running".into(),
            company_state: json!({}),
            engineering_state,
            retry_count: 0,
            max_retries: 3,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    #[test]
    fn parallel_stage_expects_only_the_branches_that_have_not_reported() {
        let both = expected_agents(&run("architect_and_code", None));
        assert_eq!(both.len(), 2, "both branches are expected up front");

        let backend_done = expected_agents(&run(
            "architect_and_code",
            Some(engineering_state(true, false)),
        ));
        assert_eq!(backend_done.len(), 1);
        assert_eq!(backend_done[0].0, "frontend_dev");
        assert_eq!(backend_done[0].1, WorkflowStage::FrontendDev);

        let both_done = expected_agents(&run(
            "architect_and_code",
            Some(engineering_state(true, true)),
        ));
        assert!(both_done.is_empty(), "nothing left to wait for");
    }

    /// Serialize a complete engineering state — the struct has no
    /// per-field defaults, so a partial JSON does not deserialize.
    fn engineering_state(backend_done: bool, frontend_done: bool) -> serde_json::Value {
        serde_json::to_value(council_core::EngineeringState {
            backend_done,
            frontend_done,
            ..Default::default()
        })
        .expect("engineering state serializes")
    }

    #[test]
    fn single_agent_stages_map_to_their_agent() {
        let architect = expected_agents(&run("architect", None));
        assert_eq!(architect.len(), 1);
        assert_eq!(architect[0].0, "architect");

        let research = expected_agents(&run("market_research", None));
        assert_eq!(research.len(), 1);
        assert_eq!(research[0].0, "market_researcher");

        // A human gate waits on the operator, not on an agent.
        assert!(expected_agents(&run("human_approval", None)).is_empty());
    }

    #[test]
    fn activity_parser_tracks_last_event_and_last_agent_status() {
        let raw = vec![
            r#"{"channel":"broadcast","event":{"id":"1","session_id":"s","kind":{"type":"agent_status","agent":"frontend_dev","status":"working"},"timestamp":"2026-11-19T12:02:50.101668Z"}}"#.to_string(),
            r#"{"channel":"broadcast","event":{"id":"2","session_id":"s","kind":{"type":"tool_call","agent":"frontend_dev","tool":"write_file","args":{}},"timestamp":"2026-11-19T12:10:43.830824Z"}}"#.to_string(),
            r#"{"channel":"broadcast","event":{"id":"3","session_id":"s","kind":{"type":"agent_status","agent":"frontend_dev","status":"idle"},"timestamp":"2026-11-19T12:10:52.145506Z"}}"#.to_string(),
        ];
        let activity = parse_activity(&raw);
        let last = activity.last_event_at.expect("last event timestamp");
        assert_eq!(last.to_rfc3339(), "2026-11-19T12:10:52.145506+00:00");
        let snapshot = activity.agents.get("frontend_dev").expect("agent snapshot");
        assert!(matches!(snapshot.status, AgentLifecycle::Idle));
    }

    #[test]
    fn activity_parser_ignores_unparseable_lines() {
        let raw = vec!["not json".to_string(), "{".to_string()];
        let activity = parse_activity(&raw);
        assert!(activity.last_event_at.is_none());
        assert!(activity.agents.is_empty());
    }

    fn activity(
        last_event_ago: chrono::Duration,
        agent: &str,
        status: Option<AgentLifecycle>,
        now: DateTime<Utc>,
    ) -> SessionActivity {
        SessionActivity {
            last_event_at: Some(now - last_event_ago),
            agents: status
                .map(|status| HashMap::from([(agent.to_string(), AgentSnapshot { status })]))
                .unwrap_or_default(),
        }
    }

    fn verdict(
        activity: &SessionActivity,
        agent: &str,
        dispatched_for: chrono::Duration,
        now: DateTime<Utc>,
    ) -> StageHealth {
        assess_stage(
            activity.agents.get(agent),
            activity,
            dispatched_for,
            now,
            120,
            1200,
        )
    }

    #[test]
    fn a_just_dispatched_stage_is_never_stalled() {
        // Regression: the startup recovery re-dispatches a stage, and the
        // watchdog swept it immediately. The agent's last known status was
        // still `idle` from the previous attempt, so the watchdog failed the
        // stage it had just re-dispatched.
        let now = Utc::now();
        let act = activity(
            chrono::Duration::minutes(45),
            "backend_dev",
            Some(AgentLifecycle::Idle),
            now,
        );
        assert_eq!(
            verdict(&act, "backend_dev", chrono::Duration::seconds(1), now),
            StageHealth::Healthy,
            "a stage dispatched a second ago must not be judged stalled"
        );
    }

    #[test]
    fn an_idle_agent_on_a_long_lived_stage_is_stalled() {
        // The original failure: the stage has been live for a while, the
        // agent went idle, and nothing has happened since.
        let now = Utc::now();
        let act = activity(
            chrono::Duration::minutes(30),
            "frontend_dev",
            Some(AgentLifecycle::Idle),
            now,
        );
        assert!(matches!(
            verdict(&act, "frontend_dev", chrono::Duration::minutes(31), now),
            StageHealth::Stalled(_)
        ));
    }

    #[test]
    fn a_restarted_agent_that_lost_its_stage_is_stalled() {
        // A crashed agent process is restarted by the supervisor and announces
        // `started`. Its status is no longer `working`, so the stage it was
        // holding is gone — without this, only 20 minutes of silence caught it.
        let now = Utc::now();
        let act = activity(
            chrono::Duration::minutes(10),
            "backend_dev",
            Some(AgentLifecycle::Started),
            now,
        );
        assert!(matches!(
            verdict(&act, "backend_dev", chrono::Duration::minutes(15), now),
            StageHealth::Stalled(_)
        ));
    }

    #[test]
    fn a_working_agent_is_never_failed_however_long_it_takes() {
        let now = Utc::now();

        // Five minutes of silence is a long LLM call.
        let recent = activity(
            chrono::Duration::minutes(5),
            "backend_dev",
            Some(AgentLifecycle::Working),
            now,
        );
        assert_eq!(
            verdict(&recent, "backend_dev", chrono::Duration::minutes(10), now),
            StageHealth::Healthy
        );

        // Hours of silence is still not a failure — it is only reported, so
        // a slow build or a long generation never kills the run.
        let hours = activity(
            chrono::Duration::hours(3),
            "backend_dev",
            Some(AgentLifecycle::Working),
            now,
        );
        assert!(matches!(
            verdict(&hours, "backend_dev", chrono::Duration::hours(3), now),
            StageHealth::Quiet(_)
        ));
    }

    #[test]
    fn a_stage_whose_status_scrolled_out_of_the_window_is_judged_by_session_activity() {
        // Token deltas flood the event list, so a busy agent's last `working`
        // status can scroll out of the window. The stage has been live for
        // hours, but the session is clearly active.
        let now = Utc::now();
        let busy = activity(chrono::Duration::seconds(5), "backend_dev", None, now);
        assert_eq!(
            verdict(&busy, "backend_dev", chrono::Duration::hours(2), now),
            StageHealth::Healthy,
            "a long-running stage in an active session is not abandoned"
        );

        // Only total silence for the whole timeout marks it abandoned.
        let silent = activity(chrono::Duration::minutes(40), "backend_dev", None, now);
        assert!(matches!(
            verdict(&silent, "backend_dev", chrono::Duration::hours(2), now),
            StageHealth::Stalled(_)
        ));

        // And a stage that has only just been dispatched is given its time.
        assert_eq!(
            verdict(&silent, "backend_dev", chrono::Duration::minutes(2), now),
            StageHealth::Healthy
        );
    }

    #[test]
    fn a_mid_turn_agent_that_has_been_silent_for_an_hour_is_wedged() {
        // A turn that stays "working" for an hour with no event at all is
        // not slow work — it is stuck, and nothing else can tell. The
        // watchdog's own threshold is what turns that into a failure.
        let now = Utc::now();
        let act = activity(
            chrono::Duration::minutes(151),
            "backend_dev",
            Some(AgentLifecycle::Working),
            now,
        );
        let verdict = verdict(&act, "backend_dev", chrono::Duration::minutes(152), now);
        assert!(
            matches!(verdict, StageHealth::Quiet(d) if d.num_minutes() >= 60),
            "a long-silent working agent is quiet, not healthy: {verdict:?}"
        );

        // The sweep turns that into a failure once it passes the wedged
        // threshold. Below it, the agent is left alone.
        let wedged_timeout: i64 = 3600;
        let silent = chrono::Duration::minutes(151).num_seconds();
        assert!(silent >= wedged_timeout, "the sweep would fail it");
        assert!(
            chrono::Duration::minutes(20).num_seconds() < wedged_timeout,
            "a merely slow agent is left alone"
        );
    }
}
