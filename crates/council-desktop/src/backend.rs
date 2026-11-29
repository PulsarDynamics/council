//! Background Tokio worker: HTTP client, Redis event subscriber, and optional embedded orchestrator.

use std::net::SocketAddr;
use std::path::Path;
use std::sync::mpsc::{Receiver, Sender};
use std::time::Duration;

use council_core::{EventEnvelope, ResumeDecision};
use council_knowledge::{IngestResult, SearchHit, SourceSummary};
use council_orchestrator::api::{
    AgentDto, CancelSessionRequest, ProvidersView, ResumeWorkflowRequest, SessionMeta,
    SubmitGoalRequest, SubmitGoalResponse, SwapProviderResponse,
};
use council_orchestrator::bus::Bus;
use council_store::{
    ArtifactRecord, HumanInterruptRecord, Project, WorkflowCheckpointRecord, WorkflowRunRecord,
};
use futures::StreamExt;
use reqwest::multipart::{Form, Part};
use rune::Waker;
use tracing::{info, warn};
use uuid::Uuid;

use crate::state::{BackendCommand, BackendMessage, StreamSource};

const DEFAULT_API_URL: &str = "http://127.0.0.1:8080";
const DEFAULT_REDIS_URL: &str = "redis://127.0.0.1:6379";

/// Spawn the background worker thread and Tokio runtime.
pub fn spawn_worker(
    cmd_rx: Receiver<BackendCommand>,
    msg_tx: Sender<BackendMessage>,
    waker: Waker,
) {
    let (async_cmd_tx, async_cmd_rx) = tokio::sync::mpsc::unbounded_channel::<BackendCommand>();

    std::thread::Builder::new()
        .name("council-cmd-bridge".into())
        .spawn(move || {
            while let Ok(cmd) = cmd_rx.recv() {
                if async_cmd_tx.send(cmd).is_err() {
                    break;
                }
            }
        })
        .ok();

    std::thread::Builder::new()
        .name("council-backend".into())
        .spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .thread_name("council-tokio")
                .build()
            else {
                return;
            };
            rt.block_on(run_worker(async_cmd_rx, msg_tx, waker));
        })
        .ok();
}

fn send_msg(tx: &Sender<BackendMessage>, waker: &Waker, msg: BackendMessage) {
    let _ = tx.send(msg);
    (waker)();
}

fn api_base_url() -> String {
    std::env::var("COUNCIL_API_URL")
        .ok()
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_API_URL.to_string())
}

fn redis_url() -> String {
    std::env::var("COUNCIL_REDIS_URL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_REDIS_URL.to_string())
}

fn force_mock_mode() -> bool {
    matches!(
        std::env::var("COUNCIL_MOCK").ok().as_deref(),
        Some("1") | Some("true") | Some("TRUE")
    )
}

fn should_embed_orchestrator() -> bool {
    !matches!(
        std::env::var("COUNCIL_EMBED_ORCHESTRATOR").ok().as_deref(),
        Some("0") | Some("false") | Some("FALSE")
    )
}

async fn check_health(client: &reqwest::Client, base: &str) -> bool {
    let url = format!("{base}/health");
    match client
        .get(url)
        .timeout(Duration::from_millis(900))
        .send()
        .await
    {
        Ok(resp) => resp.status().is_success(),
        Err(_) => false,
    }
}

async fn redis_reachable(url: &str) -> bool {
    let Ok(client) = redis::Client::open(url) else {
        return false;
    };
    let Ok(mut conn) = tokio::time::timeout(
        Duration::from_millis(800),
        client.get_multiplexed_async_connection(),
    )
    .await
    .map(|r| r.ok()) else {
        return false;
    };
    let Some(ref mut c) = conn else {
        return false;
    };
    let pong: redis::RedisResult<String> = redis::cmd("PING").query_async(c).await;
    pong.is_ok()
}

fn parse_local_bind(base: &str) -> Option<SocketAddr> {
    let stripped = base
        .strip_prefix("http://")
        .or_else(|| base.strip_prefix("https://"))?;
    let host_port = stripped.split('/').next()?;
    if host_port.starts_with("127.0.0.1:") || host_port.starts_with("localhost:") {
        let addr_str = host_port.replacen("localhost:", "127.0.0.1:", 1);
        addr_str.parse().ok()
    } else {
        None
    }
}

async fn connect_orchestrator(
    client: &reqwest::Client,
    base: &str,
    redis_url: &str,
    msg_tx: &Sender<BackendMessage>,
    waker: &Waker,
) -> bool {
    if force_mock_mode() {
        send_msg(
            msg_tx,
            waker,
            BackendMessage::StreamSourceChanged(StreamSource::Mock),
        );
        return false;
    }

    let mut healthy = check_health(client, base).await;
    if !healthy && should_embed_orchestrator() {
        if let Some(bind) = parse_local_bind(base) {
            if redis_reachable(redis_url).await {
                info!(%bind, "starting embedded council-orchestrator");
                tokio::spawn(async move {
                    if let Err(err) = council_orchestrator::serve(bind).await {
                        warn!(error = %err, "embedded orchestrator exited");
                    }
                });
                for _ in 0..20 {
                    tokio::time::sleep(Duration::from_millis(150)).await;
                    if check_health(client, base).await {
                        healthy = true;
                        break;
                    }
                }
            }
        }
    }

    if healthy {
        send_msg(
            msg_tx,
            waker,
            BackendMessage::StreamSourceChanged(StreamSource::Orchestrator),
        );
        if let Ok(agents) = fetch_agents(client, base).await {
            send_msg(msg_tx, waker, BackendMessage::AgentsLoaded(agents));
        }
        true
    } else {
        send_msg(
            msg_tx,
            waker,
            BackendMessage::StreamSourceChanged(StreamSource::Mock),
        );
        false
    }
}

fn spawn_redis_listener(redis_url: String, msg_tx: Sender<BackendMessage>, waker: Waker) {
    tokio::spawn(async move {
        let Ok(bus) = Bus::connect(&redis_url).await else {
            warn!(%redis_url, "redis bus connect failed; live event stream inactive");
            return;
        };
        let Ok(mut stream) = bus.subscribe().await else {
            warn!(%redis_url, "redis event subscribe failed");
            return;
        };
        while let Some(env) = stream.next().await {
            send_msg(&msg_tx, &waker, BackendMessage::WireEvent(env));
        }
    });
}

async fn run_worker(
    mut cmd_rx: tokio::sync::mpsc::UnboundedReceiver<BackendCommand>,
    msg_tx: Sender<BackendMessage>,
    waker: Waker,
) {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .unwrap_or_default();
    let base = api_base_url();
    let redis = redis_url();

    let connected = connect_orchestrator(&client, &base, &redis, &msg_tx, &waker).await;
    if connected {
        spawn_redis_listener(redis.clone(), msg_tx.clone(), waker.clone());
    }

    while let Some(cmd) = cmd_rx.recv().await {
        let client = client.clone();
        let base = base.clone();
        let redis = redis.clone();
        let msg_tx = msg_tx.clone();
        let waker = waker.clone();

        match cmd {
            BackendCommand::Reconnect => {
                if connect_orchestrator(&client, &base, &redis, &msg_tx, &waker).await {
                    spawn_redis_listener(redis, msg_tx.clone(), waker.clone());
                    let res = fetch_company_workspace(&client, &base).await;
                    send_msg(&msg_tx, &waker, BackendMessage::CompanyWorkspaceLoaded(res));
                }
            }
            other => {
                tokio::spawn(async move {
                    handle_command(&client, &base, other, &msg_tx, &waker).await;
                });
            }
        }
    }
}

async fn handle_command(
    client: &reqwest::Client,
    base: &str,
    cmd: BackendCommand,
    msg_tx: &Sender<BackendMessage>,
    waker: &Waker,
) {
    match cmd {
        BackendCommand::Reconnect => {}
        BackendCommand::SubmitGoal { goal } => {
            match post_json::<_, SubmitGoalResponse>(
                client,
                &format!("{base}/api/sessions"),
                &SubmitGoalRequest { goal: goal.clone() },
            )
            .await
            {
                Ok(res) => send_msg(
                    msg_tx,
                    waker,
                    BackendMessage::GoalSubmitted {
                        session_id: res.session_id,
                        goal,
                    },
                ),
                Err(e) => send_msg(msg_tx, waker, BackendMessage::GoalSubmitFailed(e)),
            }
        }
        BackendCommand::CancelSession { session_id, reason } => {
            let _ = post_json::<_, serde_json::Value>(
                client,
                &format!("{base}/api/control/cancel"),
                &CancelSessionRequest {
                    session_id,
                    reason: Some(reason),
                },
            )
            .await;
            send_msg(msg_tx, waker, BackendMessage::SessionCancelled);
        }
        BackendCommand::LoadSessionTasks { session_id } => {
            let tasks = get_json::<Vec<council_core::Task>>(
                client,
                &format!("{base}/api/sessions/{session_id}/tasks"),
            )
            .await
            .unwrap_or_default();
            send_msg(
                msg_tx,
                waker,
                BackendMessage::SessionTasksLoaded { session_id, tasks },
            );
        }
        BackendCommand::LoadSessions => {
            let res = get_json::<Vec<SessionMeta>>(client, &format!("{base}/api/sessions")).await;
            send_msg(msg_tx, waker, BackendMessage::SessionsLoaded(res));
        }
        BackendCommand::LoadSessionEvents { session_id } => {
            let events = get_json::<Vec<EventEnvelope>>(
                client,
                &format!("{base}/api/sessions/{session_id}/events"),
            )
            .await;
            send_msg(
                msg_tx,
                waker,
                BackendMessage::SessionEventsLoaded { session_id, events },
            );
        }
        BackendCommand::ForkSession {
            source_session_id,
            agent,
        } => {
            let body = serde_json::json!({
                "source_session_id": source_session_id,
                "agent": agent,
            });
            let res = post_json::<_, serde_json::Value>(
                client,
                &format!("{base}/api/control/fork"),
                &body,
            )
            .await
            .map(|v| {
                v.get("message")
                    .and_then(|m| m.as_str())
                    .unwrap_or("Session forked")
                    .to_string()
            });
            send_msg(msg_tx, waker, BackendMessage::ForkResult(res));
        }
        BackendCommand::LoadCompanyWorkspace => {
            let res = fetch_company_workspace(client, base).await;
            send_msg(msg_tx, waker, BackendMessage::CompanyWorkspaceLoaded(res));
        }
        BackendCommand::LoadWorkflowDetails { run_id } => {
            let res = fetch_workflow_details(client, base, run_id).await;
            send_msg(
                msg_tx,
                waker,
                BackendMessage::WorkflowDetailsLoaded {
                    run_id,
                    result: res,
                },
            );
        }
        BackendCommand::StartWorkflow(req) => {
            let res =
                post_json::<_, WorkflowRunRecord>(client, &format!("{base}/api/workflows"), &req)
                    .await;
            send_msg(msg_tx, waker, BackendMessage::WorkflowStarted(res));
        }
        BackendCommand::ResumeWorkflow {
            run_id,
            interrupt_id,
            decision,
        } => {
            let req = ResumeWorkflowRequest {
                interrupt_id,
                decision,
            };
            let res = post_json::<_, WorkflowRunRecord>(
                client,
                &format!("{base}/api/workflows/{run_id}/resume"),
                &req,
            )
            .await;
            send_msg(msg_tx, waker, BackendMessage::WorkflowResumed(res));
        }
        BackendCommand::RetryWorkflow { run_id } => {
            let res = post_empty::<WorkflowRunRecord>(
                client,
                &format!("{base}/api/workflows/{run_id}/retry"),
            )
            .await;
            send_msg(msg_tx, waker, BackendMessage::WorkflowRetried(res));
        }
        BackendCommand::CreateProject(req) => {
            let res = post_json::<_, Project>(client, &format!("{base}/api/projects"), &req).await;
            send_msg(msg_tx, waker, BackendMessage::ProjectCreated(res));
        }
        BackendCommand::LoadKnowledgeSources {
            collection,
            source_type,
        } => {
            let mut url = reqwest::Url::parse(&format!("{base}/api/knowledge/sources"))
                .expect("valid base url");
            {
                let mut q = url.query_pairs_mut();
                q.append_pair("collection", &collection);
                q.append_pair("limit", "100");
                if let Some(st) = source_type {
                    q.append_pair("source_type", &st);
                }
            }
            let res = get_json::<Vec<SourceSummary>>(client, url.as_str()).await;
            send_msg(msg_tx, waker, BackendMessage::KnowledgeSourcesLoaded(res));
        }
        BackendCommand::SearchKnowledge(req) => {
            let res = post_json::<_, Vec<SearchHit>>(
                client,
                &format!("{base}/api/knowledge/search"),
                &req,
            )
            .await;
            send_msg(msg_tx, waker, BackendMessage::KnowledgeSearchHits(res));
        }
        BackendCommand::UploadDocument {
            project_id,
            collection,
            path,
            title,
            source_uri,
        } => {
            let res = upload_file(
                client,
                base,
                project_id,
                &collection,
                &path,
                title.as_deref(),
                source_uri.as_deref(),
            )
            .await;
            send_msg(msg_tx, waker, BackendMessage::DocumentUploaded(res));
        }
        BackendCommand::LoadProviders => {
            let prov_res =
                get_json::<ProvidersView>(client, &format!("{base}/api/providers")).await;
            let agents = fetch_agents(client, base).await.unwrap_or_default();
            let res = prov_res.map(|v| (v, agents));
            send_msg(msg_tx, waker, BackendMessage::ProvidersLoaded(res));
        }
        BackendCommand::SwapProvider(req) => {
            let res = match post_json::<_, SwapProviderResponse>(
                client,
                &format!("{base}/api/control/swap"),
                &req,
            )
            .await
            {
                Ok(resp) => {
                    let agents = fetch_agents(client, base).await.unwrap_or_default();
                    Ok((resp.message, agents))
                }
                Err(e) => Err(e),
            };
            send_msg(msg_tx, waker, BackendMessage::ProviderSwapped(res));
        }
        BackendCommand::UpsertProvider(req) => {
            let res =
                post_json::<_, serde_json::Value>(client, &format!("{base}/api/providers"), &req)
                    .await
                    .map(|_| ());
            send_msg(msg_tx, waker, BackendMessage::ProviderMutated(res));
        }
        BackendCommand::DeleteProvider { name } => {
            let url = format!("{base}/api/providers/{name}");
            let res = delete_req(client, &url).await;
            send_msg(msg_tx, waker, BackendMessage::ProviderMutated(res));
        }
    }
}

async fn fetch_agents(client: &reqwest::Client, base: &str) -> Result<Vec<AgentDto>, String> {
    get_json(client, &format!("{base}/api/agents")).await
}

async fn fetch_company_workspace(
    client: &reqwest::Client,
    base: &str,
) -> Result<(Vec<Project>, Vec<WorkflowRunRecord>), String> {
    let projs_url = format!("{base}/api/projects?limit=50");
    let runs_url = format!("{base}/api/workflows");
    let (projs, runs) = tokio::join!(
        get_json::<Vec<Project>>(client, &projs_url),
        get_json::<Vec<WorkflowRunRecord>>(client, &runs_url)
    );
    Ok((projs?, runs?))
}

async fn fetch_workflow_details(
    client: &reqwest::Client,
    base: &str,
    run_id: Uuid,
) -> Result<
    (
        WorkflowRunRecord,
        Vec<WorkflowCheckpointRecord>,
        Vec<ArtifactRecord>,
        Vec<HumanInterruptRecord>,
    ),
    String,
> {
    let run_url = format!("{base}/api/workflows/{run_id}");
    let cps_url = format!("{base}/api/workflows/{run_id}/checkpoints");
    let arts_url = format!("{base}/api/workflows/{run_id}/artifacts");
    let ints_url = format!("{base}/api/workflows/{run_id}/interrupts");
    let (run, cps, arts, ints) = tokio::join!(
        get_json::<WorkflowRunRecord>(client, &run_url),
        get_json::<Vec<WorkflowCheckpointRecord>>(client, &cps_url),
        get_json::<Vec<ArtifactRecord>>(client, &arts_url),
        get_json::<Vec<HumanInterruptRecord>>(client, &ints_url)
    );
    Ok((run?, cps?, arts?, ints?))
}

async fn upload_file(
    client: &reqwest::Client,
    base: &str,
    project_id: Option<Uuid>,
    collection: &str,
    path: &Path,
    title: Option<&str>,
    source_uri: Option<&str>,
) -> Result<IngestResult, String> {
    let bytes = tokio::fs::read(path)
        .await
        .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    let filename = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "upload.bin".into());

    let mut form = Form::new()
        .part("file", Part::bytes(bytes).file_name(filename))
        .text("ingested_by", "user".to_string());
    if let Some(t) = title.map(str::trim).filter(|s| !s.is_empty()) {
        form = form.text("title", t.to_string());
    }
    if let Some(uri) = source_uri.map(str::trim).filter(|s| !s.is_empty()) {
        form = form.text("source_uri", uri.to_string());
    }
    let url = if let Some(pid) = project_id {
        format!("{base}/api/projects/{pid}/documents")
    } else {
        form = form.text("collection", collection.to_string());
        format!("{base}/api/knowledge/documents")
    };

    let resp = client
        .post(url)
        .multipart(form)
        .send()
        .await
        .map_err(|e| format!("upload failed: {e}"))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Err(format!("upload failed: {status} {body}"));
    }
    resp.json::<IngestResult>()
        .await
        .map_err(|e| format!("decode upload response: {e}"))
}

async fn get_json<T: serde::de::DeserializeOwned>(
    client: &reqwest::Client,
    url: &str,
) -> Result<T, String> {
    let resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| format!("request failed: {e}"))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Err(format!("{status} {body}"));
    }
    resp.json::<T>()
        .await
        .map_err(|e| format!("decode error: {e}"))
}

async fn post_json<B: serde::Serialize, T: serde::de::DeserializeOwned>(
    client: &reqwest::Client,
    url: &str,
    body: &B,
) -> Result<T, String> {
    let resp = client
        .post(url)
        .json(body)
        .send()
        .await
        .map_err(|e| format!("request failed: {e}"))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        return Err(format!("{status} {text}"));
    }
    resp.json::<T>()
        .await
        .map_err(|e| format!("decode error: {e}"))
}

async fn post_empty<T: serde::de::DeserializeOwned>(
    client: &reqwest::Client,
    url: &str,
) -> Result<T, String> {
    let resp = client
        .post(url)
        .send()
        .await
        .map_err(|e| format!("request failed: {e}"))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        return Err(format!("{status} {text}"));
    }
    resp.json::<T>()
        .await
        .map_err(|e| format!("decode error: {e}"))
}

async fn delete_req(client: &reqwest::Client, url: &str) -> Result<(), String> {
    let resp = client
        .delete(url)
        .send()
        .await
        .map_err(|e| format!("delete failed: {e}"))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        return Err(format!("{status} {text}"));
    }
    Ok(())
}

// Keep unused imports quiet if ResumeDecision isn't referenced directly outside ResumeWorkflowRequest.
const _: fn() = || {
    let _ = std::marker::PhantomData::<ResumeDecision>;
};
