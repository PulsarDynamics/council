//! End-to-end tests for the task board.
//!
//! Three tests:
//!
//! - `board_storage_roundtrip` — exercise `BoardStore::apply` directly
//!   (create / claim / complete / cancel). Pure storage test; safe to
//!   run in parallel with anything.
//!
//! - `dependency_unmet_blocks_claim` — also pure storage. Verifies that
//!   a claim is rejected when a dependency is not yet completed, and
//!   succeeds once it is.
//!
//! - `board_handler_forwards_command` — spawns a real `board::run`
//!   handler, publishes one command on the command channel, and asserts
//!   the corresponding `task_*` event lands on the events channel.
//!   **Requires `--test-threads=1`** to run reliably, because every
//!   spawned handler subscribes to the global `council:tasks:commands`
//!   channel — running two handlers in parallel causes each test's
//!   command to be applied twice (once per handler), which produces
//!   duplicate events and ordering surprises.
//!
//! All three skip cleanly when Redis is not reachable.

use std::time::{Duration, Instant};

use council_core::{
    BoardError, BoardStore, EventEnvelope, EventKind, Task, TaskCommand, TaskCommandEnvelope,
    TaskStatus, EVENTS_CHANNEL, TASKS_COMMANDS_CHANNEL,
};
use council_orchestrator::board;
use council_orchestrator::state::AppState;
use futures::StreamExt;
use redis::AsyncCommands;
use uuid::Uuid;

const REDIS_URL_ENV: &str = "COUNCIL_REDIS_URL";
const DEFAULT_REDIS_URL: &str = "redis://127.0.0.1:6379";

fn redis_url() -> String {
    std::env::var(REDIS_URL_ENV).unwrap_or_else(|_| DEFAULT_REDIS_URL.to_string())
}

async fn redis_available(url: &str) -> bool {
    let Ok(client) = redis::Client::open(url) else {
        return false;
    };
    let Ok(mut conn) = client.get_multiplexed_async_connection().await else {
        return false;
    };
    redis::cmd("PING")
        .query_async::<String>(&mut conn)
        .await
        .is_ok()
}

fn fresh_session() -> Uuid {
    Uuid::new_v4()
}

async fn cleanup(url: &str, session_id: Uuid) {
    let Ok(client) = redis::Client::open(url) else {
        return;
    };
    let Ok(mut conn) = client.get_multiplexed_async_connection().await else {
        return;
    };
    let patterns = [
        format!("council:session:{session_id}:task:*"),
        format!("council:session:{session_id}:tasks:*"),
    ];
    for pat in patterns {
        let _: Result<(), _> = redis::cmd("EVAL")
            .arg(
                r#"
                local keys = redis.call('KEYS', ARGV[1])
                if #keys > 0 then return redis.call('DEL', unpack(keys)) end
                return 0
                "#,
            )
            .arg(0)
            .arg(pat)
            .query_async::<()>(&mut conn)
            .await;
    }
}

// ---------------- pure storage tests (parallel-safe) ----------------

#[tokio::test]
async fn board_storage_roundtrip() {
    if !redis_available(&redis_url()).await {
        eprintln!(
            "skipping board_storage_roundtrip: Redis not reachable at {}",
            redis_url()
        );
        return;
    }
    let url = redis_url();
    let session_id = fresh_session();
    let agent = "implementer";
    let store = BoardStore::connect(&url).await.expect("connect store");

    // CreateTask -> Pending
    let t = store
        .apply(TaskCommand::CreateTask {
            session_id,
            title: "wire the board".into(),
            description: "follow docs/TASK_BOARD.md".into(),
            created_by: agent.into(),
            depends_on: vec![],
            metadata: serde_json::json!({"priority": "high"}),
        })
        .await
        .expect("create");
    assert_eq!(t.status, TaskStatus::Pending);
    assert_eq!(t.session_id, session_id);

    // Verify it's queryable.
    let from_redis = store
        .get(session_id, t.id)
        .await
        .expect("get")
        .expect("present");
    assert_eq!(from_redis.status, TaskStatus::Pending);
    assert_eq!(from_redis.title, "wire the board");

    // ClaimTask -> Claimed
    let t = store
        .apply(TaskCommand::ClaimTask {
            session_id,
            task_id: t.id,
            agent: agent.into(),
        })
        .await
        .expect("claim");
    assert_eq!(t.status, TaskStatus::Claimed);
    assert_eq!(t.owner.as_deref(), Some(agent));
    assert!(t.claimed_at.is_some());

    // Verify status-set membership moved.
    let pending = store
        .list(session_id, Some(TaskStatus::Pending))
        .await
        .unwrap();
    assert!(!pending.iter().any(|x| x.id == t.id));
    let claimed = store
        .list(session_id, Some(TaskStatus::Claimed))
        .await
        .unwrap();
    assert!(claimed.iter().any(|x| x.id == t.id));

    // CompleteTask -> Completed
    let t = store
        .apply(TaskCommand::CompleteTask {
            session_id,
            task_id: t.id,
            agent: agent.into(),
            output: serde_json::json!({"files_changed": ["crates/council-core/src/task.rs"]}),
        })
        .await
        .expect("complete");
    assert_eq!(t.status, TaskStatus::Completed);
    assert!(t.completed_at.is_some());
    assert!(t.output.is_some());

    // Wrong owner can't complete a fresh task.
    let t2 = store
        .apply(TaskCommand::CreateTask {
            session_id,
            title: "second task".into(),
            description: "".into(),
            created_by: agent.into(),
            depends_on: vec![],
            metadata: serde_json::Value::Null,
        })
        .await
        .unwrap();
    store
        .apply(TaskCommand::ClaimTask {
            session_id,
            task_id: t2.id,
            agent: "someone-else".into(),
        })
        .await
        .expect("other claims");
    let err = store
        .apply(TaskCommand::CompleteTask {
            session_id,
            task_id: t2.id,
            agent: agent.into(), // not the owner
            output: serde_json::Value::Null,
        })
        .await
        .expect_err("wrong owner");
    assert!(matches!(err, BoardError::NotOwner { .. }));

    // CancelTask -> Cancelled
    let t3 = store
        .apply(TaskCommand::CreateTask {
            session_id,
            title: "will be cancelled".into(),
            description: "".into(),
            created_by: agent.into(),
            depends_on: vec![],
            metadata: serde_json::Value::Null,
        })
        .await
        .unwrap();
    let cancelled = store
        .apply(TaskCommand::CancelTask {
            session_id,
            task_id: t3.id,
            agent: agent.into(),
            reason: "no longer needed".into(),
        })
        .await
        .expect("cancel");
    assert_eq!(cancelled.status, TaskStatus::Cancelled);

    cleanup(&url, session_id).await;
}

#[tokio::test]
async fn dependency_unmet_blocks_claim() {
    if !redis_available(&redis_url()).await {
        eprintln!("skipping dependency_unmet_blocks_claim: Redis not reachable");
        return;
    }
    let url = redis_url();
    let session_id = fresh_session();
    let agent = "implementer";
    let store = BoardStore::connect(&url).await.expect("connect store");

    let dep = store
        .apply(TaskCommand::CreateTask {
            session_id,
            title: "first".into(),
            description: "must complete before second".into(),
            created_by: agent.into(),
            depends_on: vec![],
            metadata: serde_json::Value::Null,
        })
        .await
        .expect("create first");

    let second = store
        .apply(TaskCommand::CreateTask {
            session_id,
            title: "second".into(),
            description: "blocked on first".into(),
            created_by: agent.into(),
            depends_on: vec![dep.id],
            metadata: serde_json::Value::Null,
        })
        .await
        .expect("create second");
    assert_eq!(second.status, TaskStatus::Pending);

    // Claim should be rejected.
    let err = store
        .apply(TaskCommand::ClaimTask {
            session_id,
            task_id: second.id,
            agent: agent.into(),
        })
        .await
        .expect_err("claim should fail");
    match err {
        BoardError::DependencyUnmet { dependency, .. } => assert_eq!(dependency, dep.id),
        other => panic!("expected DependencyUnmet, got {other:?}"),
    }

    // Still pending after the failed claim.
    let after = store.get(session_id, second.id).await.unwrap().unwrap();
    assert_eq!(after.status, TaskStatus::Pending);

    // Complete the dep, then claim should succeed.
    store
        .apply(TaskCommand::ClaimTask {
            session_id,
            task_id: dep.id,
            agent: agent.into(),
        })
        .await
        .expect("claim dep");
    store
        .apply(TaskCommand::CompleteTask {
            session_id,
            task_id: dep.id,
            agent: agent.into(),
            output: serde_json::json!({"done": true}),
        })
        .await
        .expect("complete dep");

    let claimed = store
        .apply(TaskCommand::ClaimTask {
            session_id,
            task_id: second.id,
            agent: agent.into(),
        })
        .await
        .expect("claim second now succeeds");
    assert_eq!(claimed.status, TaskStatus::Claimed);
    assert_eq!(claimed.owner.as_deref(), Some(agent));

    cleanup(&url, session_id).await;
}

// ---------------- handler roundtrip (needs --test-threads=1) ----------------

/// Verifies that `board::run` consumes a published command and produces the
/// expected `task_*` event on `council:events`.
///
/// NOTE: every spawned handler subscribes to the *global* commands
/// channel. Running this test in parallel with any other test in this
/// file that also spawns one will produce duplicate applies and events.
/// Run with `cargo test -p council-orchestrator --test e2e_task_board
/// -- --test-threads=1` for deterministic results.
#[tokio::test]
async fn board_handler_forwards_command() {
    if !redis_available(&redis_url()).await {
        eprintln!("skipping board_handler_forwards_command: Redis not reachable");
        return;
    }
    let url = redis_url();
    let session_id = fresh_session();
    let agent = "implementer";

    let bus = council_orchestrator::bus::Bus::connect(&url)
        .await
        .expect("connect bus");
    let store = BoardStore::connect(&url).await.expect("connect store");
    let state = AppState::new(bus, store.clone());

    let state_for_handler = state.clone();
    let handler = tokio::spawn(async move {
        let _ = board::run(state_for_handler).await;
    });

    let mut events = subscribe_session_events(&url, session_id)
        .await
        .expect("subscribe");

    // Publish a single CreateTask command.
    let client = redis::Client::open(url.clone()).unwrap();
    let mut conn = client.get_multiplexed_async_connection().await.unwrap();
    let env = TaskCommandEnvelope {
        command: TaskCommand::CreateTask {
            session_id,
            title: "handler smoke".into(),
            description: "".into(),
            created_by: agent.into(),
            depends_on: vec![],
            metadata: serde_json::Value::Null,
        },
    };
    let bytes = env.encode().unwrap();
    let _: i64 = conn.publish(TASKS_COMMANDS_CHANNEL, bytes).await.unwrap();

    // Wait for the TaskCreated event.
    let evt = wait_for(
        &mut events,
        |e| matches_task_kind(e, |k| matches!(k, EventKind::TaskCreated { .. })),
        Duration::from_secs(3),
    )
    .await
    .expect("TaskCreated event");
    let task = extract_task(&evt).expect("snapshot");
    assert_eq!(task.title, "handler smoke");
    assert_eq!(task.status, TaskStatus::Pending);

    cleanup(&url, session_id).await;
    handler.abort();
}

// ---------------- helpers ----------------

async fn subscribe_session_events(
    url: &str,
    session_id: Uuid,
) -> Result<futures::stream::BoxStream<'static, EventEnvelope>, redis::RedisError> {
    let client = redis::Client::open(url)?;
    let mut pubsub = client.get_async_pubsub().await?;
    pubsub.subscribe(EVENTS_CHANNEL).await?;
    Ok(pubsub
        .into_on_message()
        .filter_map(move |msg| {
            let sid = session_id;
            async move {
                let payload: Vec<u8> = msg.get_payload().ok()?;
                let env: EventEnvelope = serde_json::from_slice(&payload).ok()?;
                if env.event.session_id == sid {
                    Some(env)
                } else {
                    None
                }
            }
        })
        .boxed())
}

fn matches_task_kind<F: Fn(&EventKind) -> bool>(env: &EventEnvelope, f: F) -> bool {
    f(&env.event.kind)
}

fn extract_task(env: &EventEnvelope) -> Option<Task> {
    match &env.event.kind {
        EventKind::TaskCreated { task }
        | EventKind::TaskClaimed { task }
        | EventKind::TaskUpdated { task, .. }
        | EventKind::TaskCompleted { task }
        | EventKind::TaskFailed { task }
        | EventKind::TaskCancelled { task } => Some(task.clone()),
        _ => None,
    }
}

async fn wait_for<F>(
    stream: &mut futures::stream::BoxStream<'static, EventEnvelope>,
    pred: F,
    timeout: Duration,
) -> Option<EventEnvelope>
where
    F: Fn(&EventEnvelope) -> bool,
{
    let deadline = Instant::now() + timeout;
    loop {
        let now = Instant::now();
        if now >= deadline {
            return None;
        }
        let remaining = deadline - now;
        match tokio::time::timeout(remaining, stream.next()).await {
            Ok(Some(env)) => {
                if pred(&env) {
                    return Some(env);
                }
                continue;
            }
            Ok(None) => return None,
            Err(_) => return None,
        }
    }
}
