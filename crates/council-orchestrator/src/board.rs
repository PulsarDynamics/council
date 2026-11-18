//! Task board command subscriber.
//!
//! Subscribes to `council:tasks:commands`, validates each command via
//! `BoardStore::apply`, and emits the resulting state event on
//! `council:events` (routed via `channels::TASKS`). On rejection an
//! `Error` event is emitted instead so the agent can see why.
//!
//! This is the only writer to the canonical task state in Redis. Agents
//! read directly via `BoardStore::get` / `list` (used by the read tools).

use std::sync::Arc;

use anyhow::Result;
use council_core::{
    channels, BoardError, Event, EventEnvelope, EventKind, TaskCommand, TaskCommandEnvelope,
};
use futures::StreamExt;
use tracing::{debug, warn};

use crate::state::AppState;

/// Subscribe to the task commands channel and process them in spawned
/// tasks so a slow handler doesn't block the bus. Returns when the Redis
/// stream ends (the caller should reconnect).
pub async fn run(state: Arc<AppState>) -> Result<()> {
    let mut stream = state.bus.subscribe_tasks_commands().await?;
    while let Some(env) = stream.next().await {
        let state = state.clone();
        tokio::spawn(async move {
            handle_command(env, &state).await;
        });
    }
    warn!("task board command stream ended");
    Ok(())
}

async fn handle_command(env: TaskCommandEnvelope, state: &AppState) {
    let session_id = env.command.session_id();
    let result = state.board_store.apply(env.command.clone()).await;
    match result {
        Ok(task) => {
            let event_kind = match env.command {
                TaskCommand::CreateTask { .. } => EventKind::TaskCreated { task },
                TaskCommand::ClaimTask { .. } => EventKind::TaskClaimed { task },
                TaskCommand::UpdateTask { patch, .. } => {
                    let changes = patch.changed_fields();
                    EventKind::TaskUpdated { task, changes }
                }
                TaskCommand::CompleteTask { .. } => EventKind::TaskCompleted { task },
                TaskCommand::FailTask { .. } => EventKind::TaskFailed { task },
                TaskCommand::CancelTask { .. } => EventKind::TaskCancelled { task },
            };
            let envelope = EventEnvelope::new(
                channels::TASKS,
                Event::new(session_id, event_kind),
            );
            if let Err(e) = state.bus.publish(&envelope).await {
                warn!(error = %e, session = %session_id, "failed to publish task event");
            }
        }
        Err(e) => {
            // Emit an Error event so the UI / agent sees why. Source is
            // "task_board" so the UI can color these distinctly.
            let err_kind = EventKind::Error {
                source: "task_board".into(),
                message: format_command_error(&e, &env.command),
            };
            let envelope = EventEnvelope::new(
                channels::TASKS,
                Event::new(session_id, err_kind),
            );
            let _ = state.bus.publish(&envelope).await;
            warn!(error = %e, session = %session_id, "task command rejected");
        }
    }
    debug!(%session_id, "task command handled");
}

fn format_command_error(e: &BoardError, cmd: &TaskCommand) -> String {
    let cmd_name = match cmd {
        TaskCommand::CreateTask { .. } => "create_task",
        TaskCommand::ClaimTask { .. } => "claim_task",
        TaskCommand::UpdateTask { .. } => "update_task",
        TaskCommand::CompleteTask { .. } => "complete_task",
        TaskCommand::FailTask { .. } => "fail_task",
        TaskCommand::CancelTask { .. } => "cancel_task",
    };
    format!("{cmd_name}: {e}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use council_core::TaskStatus;

    #[test]
    fn error_message_names_the_command() {
        let cmd = TaskCommand::ClaimTask {
            session_id: uuid::Uuid::new_v4(),
            task_id: uuid::Uuid::new_v4(),
            agent: "planner".into(),
        };
        let err = BoardError::NotTransitionable {
            task: uuid::Uuid::nil(),
            status: TaskStatus::Claimed,
        };
        let s = format_command_error(&err, &cmd);
        assert!(s.starts_with("claim_task:"), "got: {s}");
        assert!(s.contains("cannot transition"), "got: {s}");
    }
}