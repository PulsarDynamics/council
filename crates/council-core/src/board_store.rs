//! Redis-backed task board storage.
//!
//! The orchestrator is the only writer. Agents send `TaskCommand`s on
//! `council:tasks:commands`; this store applies them atomically and reads
//! the canonical state. Read tools in the agent (`get_task`, `list_tasks`)
//! also use this store to query the board without going through the
//! command channel.
//!
//! Key layout (matches `docs/TASK_BOARD.md` §4):
//! - `council:session:{sid}:task:{tid}` — Hash, full task document
//! - `council:session:{sid}:tasks:all` — Sorted set, score = created_at ms
//! - `council:session:{sid}:tasks:by_status:{status}` — Set of task ids

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use redis::aio::ConnectionManager;
use redis::{AsyncCommands, Script};
use serde::Deserialize;
use uuid::Uuid;

use crate::task::{Task, TaskCommand, TaskPatch, TaskStatus};

/// Reasons a command can be rejected. `Redis` wraps any underlying I/O
/// error so the orchestrator can log a useful message without having to
/// inspect the variant.
#[derive(Debug, thiserror::Error)]
pub enum BoardError {
    #[error("task {0} not found in session {1}")]
    NotFound(Uuid, Uuid),
    #[error("task {task} cannot transition: current status is {status:?}")]
    NotTransitionable { task: Uuid, status: TaskStatus },
    #[error("task {task} cannot be claimed: dependency {dependency} is {dependency_status:?}")]
    DependencyUnmet {
        task: Uuid,
        dependency: Uuid,
        dependency_status: TaskStatus,
    },
    #[error("only owner '{owner}' may act on task {task}, not '{caller}'")]
    NotOwner {
        task: Uuid,
        owner: String,
        caller: String,
    },
    #[error("redis: {0}")]
    Redis(String),
}

impl From<redis::RedisError> for BoardError {
    fn from(e: redis::RedisError) -> Self {
        BoardError::Redis(e.to_string())
    }
}
impl From<serde_json::Error> for BoardError {
    fn from(e: serde_json::Error) -> Self {
        BoardError::Redis(format!("json: {e}"))
    }
}

/// The board storage handle. Cheap to clone — the inner `ConnectionManager`
/// is itself an `Arc`.
#[derive(Clone)]
pub struct BoardStore {
    conn: ConnectionManager,
}

impl BoardStore {
    pub fn new(conn: ConnectionManager) -> Self {
        Self { conn }
    }

    pub async fn connect(url: &str) -> Result<Self, BoardError> {
        let client = redis::Client::open(url).map_err(|e| BoardError::Redis(e.to_string()))?;
        let conn = ConnectionManager::new(client)
            .await
            .map_err(|e| BoardError::Redis(e.to_string()))?;
        Ok(Self { conn })
    }

    /// Apply a command atomically and return the updated task.
    pub async fn apply(&self, command: TaskCommand) -> Result<Task, BoardError> {
        let mut conn = self.conn.clone();
        match command {
            TaskCommand::CreateTask {
                session_id,
                title,
                description,
                created_by,
                depends_on,
                metadata,
            } => {
                Self::create(
                    &mut conn,
                    session_id,
                    title,
                    description,
                    created_by,
                    depends_on,
                    metadata,
                )
                .await
            }
            TaskCommand::ClaimTask {
                session_id,
                task_id,
                agent,
            } => Self::claim(&mut conn, session_id, task_id, &agent).await,
            TaskCommand::UpdateTask {
                session_id,
                task_id,
                agent: _,
                patch,
            } => Self::update(&mut conn, session_id, task_id, patch).await,
            TaskCommand::CompleteTask {
                session_id,
                task_id,
                agent,
                output,
            } => Self::complete(&mut conn, session_id, task_id, &agent, output).await,
            TaskCommand::FailTask {
                session_id,
                task_id,
                agent,
                error,
            } => Self::fail(&mut conn, session_id, task_id, &agent, error).await,
            TaskCommand::CancelTask {
                session_id,
                task_id,
                agent,
                reason,
            } => Self::cancel(&mut conn, session_id, task_id, &agent, reason).await,
        }
    }

    pub async fn get(&self, session_id: Uuid, task_id: Uuid) -> Result<Option<Task>, BoardError> {
        let mut conn = self.conn.clone();
        let key = key_task_hash(session_id, task_id);
        let map: HashMap<String, String> = conn.hgetall(&key).await?;
        if map.is_empty() {
            return Ok(None);
        }
        let task = deserialize_task(map)?;
        Ok(Some(task))
    }

    pub async fn list(
        &self,
        session_id: Uuid,
        status: Option<TaskStatus>,
    ) -> Result<Vec<Task>, BoardError> {
        let mut conn = self.conn.clone();
        let ids: Vec<String> = match status {
            Some(s) => {
                let key = key_tasks_status(session_id, s);
                conn.smembers(&key).await?
            }
            None => {
                let key = key_tasks_all(session_id);
                let pairs: Vec<(String, f64)> = conn.zrange_withscores(&key, 0, -1).await?;
                pairs.into_iter().map(|(id, _)| id).collect()
            }
        };
        let mut out = Vec::with_capacity(ids.len());
        for id_s in ids {
            let Ok(id) = Uuid::parse_str(&id_s) else {
                continue;
            };
            if let Some(t) = Self::get(self, session_id, id).await? {
                out.push(t);
            }
        }
        Ok(out)
    }

    // -------- internal command handlers --------

    async fn create(
        conn: &mut ConnectionManager,
        session_id: Uuid,
        title: String,
        description: String,
        created_by: String,
        depends_on: Vec<Uuid>,
        metadata: serde_json::Value,
    ) -> Result<Task, BoardError> {
        let now = Utc::now();
        let task = Task {
            id: Uuid::new_v4(),
            session_id,
            title,
            description,
            status: TaskStatus::Pending,
            created_by,
            owner: None,
            depends_on,
            metadata,
            output: None,
            error: None,
            created_at: now,
            updated_at: now,
            claimed_at: None,
            completed_at: None,
        };
        write_task(conn, &task).await?;
        // Bump task_count on the session meta hash (best-effort; ignore failure).
        let _: Result<i64, _> = conn.hincr(key_meta(session_id), "task_count", 1).await;
        Ok(task)
    }

    async fn claim(
        conn: &mut ConnectionManager,
        session_id: Uuid,
        task_id: Uuid,
        agent: &str,
    ) -> Result<Task, BoardError> {
        // Pre-check: status must be pending and all deps completed. Race-safe
        // because the worst outcome is "a dep completed" — which still allows
        // the claim to proceed. The Lua step then guards against two agents
        // claiming the same task.
        let key_hash = key_task_hash(session_id, task_id);
        let map: HashMap<String, String> = conn.hgetall(&key_hash).await?;
        if map.is_empty() {
            return Err(BoardError::NotFound(task_id, session_id));
        }
        let current = deserialize_task(map)?;
        if current.status != TaskStatus::Pending {
            return Err(BoardError::NotTransitionable {
                task: task_id,
                status: current.status,
            });
        }
        for dep in &current.depends_on {
            let dep_key = key_task_hash(session_id, *dep);
            let dep_map: HashMap<String, String> = conn.hgetall(&dep_key).await?;
            if dep_map.is_empty() {
                return Err(BoardError::NotFound(*dep, session_id));
            }
            let dep_status = dep_map
                .get("status")
                .and_then(|s| TaskStatus::parse(s))
                .unwrap_or(TaskStatus::Pending);
            if dep_status != TaskStatus::Completed {
                return Err(BoardError::DependencyUnmet {
                    task: task_id,
                    dependency: *dep,
                    dependency_status: dep_status,
                });
            }
        }

        // Atomic claim via Lua.
        let now = Utc::now().to_rfc3339();
        let script = CLAIM_SCRIPT;
        let pending_set = key_tasks_status(session_id, TaskStatus::Pending);
        let claimed_set = key_tasks_status(session_id, TaskStatus::Claimed);
        let result: Result<String, redis::RedisError> = Script::new(script)
            .key(&key_hash)
            .key(&pending_set)
            .key(&claimed_set)
            .arg(agent)
            .arg(&now)
            .arg(task_id.to_string())
            .invoke_async(conn)
            .await;
        let outcome = result?;
        if outcome != "ok" {
            return Err(BoardError::NotTransitionable {
                task: task_id,
                status: TaskStatus::Pending,
            });
        }

        // Re-read.
        let map: HashMap<String, String> = conn.hgetall(&key_hash).await?;
        let updated = deserialize_task(map)?;
        Ok(updated)
    }

    async fn update(
        conn: &mut ConnectionManager,
        session_id: Uuid,
        task_id: Uuid,
        patch: TaskPatch,
    ) -> Result<Task, BoardError> {
        let key = key_task_hash(session_id, task_id);
        let map: HashMap<String, String> = conn.hgetall(&key).await?;
        if map.is_empty() {
            return Err(BoardError::NotFound(task_id, session_id));
        }
        let mut task = deserialize_task(map)?;
        let now = Utc::now();
        let mut moves: Vec<(TaskStatus, TaskStatus)> = Vec::new();
        if let Some(s) = patch.status {
            if s.is_terminal() {
                return Err(BoardError::NotTransitionable {
                    task: task_id,
                    status: s,
                });
            }
            if !matches!(s, TaskStatus::Claimed | TaskStatus::InProgress) {
                return Err(BoardError::NotTransitionable {
                    task: task_id,
                    status: s,
                });
            }
            moves.push((task.status, s));
            task.status = s;
        }
        if let Some(m) = patch.metadata {
            task.metadata = m;
        }
        if let Some(d) = patch.description {
            task.description = d;
        }
        task.updated_at = now;
        let fields = serialize_task_partial(&task);
        let _: () = conn.hset_multiple(&key, &fields).await?;
        for (from, to) in moves {
            let _: () = conn
                .srem(key_tasks_status(session_id, from), task_id.to_string())
                .await?;
            let _: () = conn
                .sadd(key_tasks_status(session_id, to), task_id.to_string())
                .await?;
        }
        Ok(task)
    }

    async fn complete(
        conn: &mut ConnectionManager,
        session_id: Uuid,
        task_id: Uuid,
        agent: &str,
        output: serde_json::Value,
    ) -> Result<Task, BoardError> {
        let key = key_task_hash(session_id, task_id);
        let now = Utc::now().to_rfc3339();
        let output_str = serde_json::to_string(&output)?;
        let from_set = key_tasks_status(session_id, TaskStatus::InProgress);
        let pending_set = key_tasks_status(session_id, TaskStatus::Pending);
        let claimed_set = key_tasks_status(session_id, TaskStatus::Claimed);
        let to_set = key_tasks_status(session_id, TaskStatus::Completed);
        let script = COMPLETE_SCRIPT;
        let result: Result<String, redis::RedisError> = Script::new(script)
            .key(&key)
            .key(&from_set)
            .key(&pending_set)
            .key(&claimed_set)
            .key(&to_set)
            .arg(agent)
            .arg(&now)
            .arg(&output_str)
            .arg(task_id.to_string())
            .invoke_async(conn)
            .await;
        let outcome = result?;
        match outcome.as_str() {
            "ok" => {}
            "not_owner" => {
                // Re-read to get the actual owner.
                let map: HashMap<String, String> = conn.hgetall(&key).await?;
                let owner = map.get("owner").cloned().unwrap_or_default();
                return Err(BoardError::NotOwner {
                    task: task_id,
                    owner,
                    caller: agent.to_string(),
                });
            }
            _ => {
                return Err(BoardError::NotTransitionable {
                    task: task_id,
                    status: TaskStatus::Pending,
                });
            }
        }
        let map: HashMap<String, String> = conn.hgetall(&key).await?;
        let updated = deserialize_task(map)?;
        Ok(updated)
    }

    async fn fail(
        conn: &mut ConnectionManager,
        session_id: Uuid,
        task_id: Uuid,
        agent: &str,
        error: String,
    ) -> Result<Task, BoardError> {
        let key = key_task_hash(session_id, task_id);
        let map: HashMap<String, String> = conn.hgetall(&key).await?;
        if map.is_empty() {
            return Err(BoardError::NotFound(task_id, session_id));
        }
        let current = deserialize_task(map)?;
        if current.owner.as_deref() != Some(agent) && current.created_by != agent {
            return Err(BoardError::NotOwner {
                task: task_id,
                owner: current.owner.unwrap_or_default(),
                caller: agent.to_string(),
            });
        }
        if current.status.is_terminal() {
            return Err(BoardError::NotTransitionable {
                task: task_id,
                status: current.status,
            });
        }
        let now = Utc::now();
        let from_set = key_tasks_status(session_id, current.status);
        let to_set = key_tasks_status(session_id, TaskStatus::Failed);
        let _: () = conn.srem(&from_set, task_id.to_string()).await?;
        let _: () = conn.sadd(&to_set, task_id.to_string()).await?;
        let _: () = conn
            .hset(&key, "status", TaskStatus::Failed.as_str())
            .await?;
        let _: () = conn.hset(&key, "error", error.as_str()).await?;
        let _: () = conn
            .hset(&key, "updated_at", now.to_rfc3339().as_str())
            .await?;
        let map: HashMap<String, String> = conn.hgetall(&key).await?;
        deserialize_task(map)
    }

    async fn cancel(
        conn: &mut ConnectionManager,
        session_id: Uuid,
        task_id: Uuid,
        agent: &str,
        reason: String,
    ) -> Result<Task, BoardError> {
        let key = key_task_hash(session_id, task_id);
        let map: HashMap<String, String> = conn.hgetall(&key).await?;
        if map.is_empty() {
            return Err(BoardError::NotFound(task_id, session_id));
        }
        let current = deserialize_task(map)?;
        if current.status.is_terminal() {
            return Err(BoardError::NotTransitionable {
                task: task_id,
                status: current.status,
            });
        }
        let from_set = key_tasks_status(session_id, current.status);
        let to_set = key_tasks_status(session_id, TaskStatus::Cancelled);
        let now = Utc::now();
        let _: () = conn.srem(&from_set, task_id.to_string()).await?;
        let _: () = conn.sadd(&to_set, task_id.to_string()).await?;
        let _: () = conn
            .hset(&key, "status", TaskStatus::Cancelled.as_str())
            .await?;
        let _: () = conn.hset(&key, "error", reason.as_str()).await?;
        let _: () = conn.hset(&key, "cancelled_by", agent).await?;
        let _: () = conn
            .hset(&key, "updated_at", now.to_rfc3339().as_str())
            .await?;
        let map: HashMap<String, String> = conn.hgetall(&key).await?;
        deserialize_task(map)
    }
}

// ---------------- key builders ----------------

pub fn key_task_hash(session_id: Uuid, task_id: Uuid) -> String {
    format!("council:session:{session_id}:task:{task_id}")
}

pub fn key_tasks_all(session_id: Uuid) -> String {
    format!("council:session:{session_id}:tasks:all")
}

pub fn key_tasks_status(session_id: Uuid, status: TaskStatus) -> String {
    format!(
        "council:session:{session_id}:tasks:by_status:{}",
        status.as_str()
    )
}

pub fn key_meta(session_id: Uuid) -> String {
    format!("council:session:{session_id}:meta")
}

// ---------------- serialization helpers ----------------

async fn write_task(conn: &mut ConnectionManager, task: &Task) -> Result<(), BoardError> {
    let key = key_task_hash(task.session_id, task.id);
    let fields = serialize_task_partial(task);
    let _: () = conn.hset_multiple(&key, &fields).await?;
    let _: () = conn
        .zadd(
            key_tasks_all(task.session_id),
            task.id.to_string(),
            task.created_at.timestamp_millis() as f64,
        )
        .await?;
    let _: () = conn
        .sadd(
            key_tasks_status(task.session_id, task.status),
            task.id.to_string(),
        )
        .await?;
    Ok(())
}

fn serialize_task_partial(task: &Task) -> Vec<(&'static str, String)> {
    let mut fields: Vec<(&'static str, String)> = Vec::with_capacity(14);
    fields.push(("id", task.id.to_string()));
    fields.push(("session_id", task.session_id.to_string()));
    fields.push(("title", task.title.clone()));
    fields.push(("description", task.description.clone()));
    fields.push(("status", task.status.as_str().into()));
    fields.push(("created_by", task.created_by.clone()));
    fields.push((
        "depends_on_json",
        serde_json::to_string(&task.depends_on).unwrap_or_else(|_| "[]".into()),
    ));
    fields.push((
        "metadata_json",
        serde_json::to_string(&task.metadata).unwrap_or_else(|_| "null".into()),
    ));
    if let Some(o) = &task.owner {
        fields.push(("owner", o.clone()));
    }
    if let Some(t) = task.claimed_at {
        fields.push(("claimed_at", t.to_rfc3339()));
    }
    if let Some(t) = task.completed_at {
        fields.push(("completed_at", t.to_rfc3339()));
    }
    if let Some(o) = &task.output {
        fields.push((
            "output_json",
            serde_json::to_string(o).unwrap_or_else(|_| "null".into()),
        ));
    }
    if let Some(e) = &task.error {
        fields.push(("error", e.clone()));
    }
    fields.push(("created_at", task.created_at.to_rfc3339()));
    fields.push(("updated_at", task.updated_at.to_rfc3339()));
    fields
}

#[derive(Debug, Deserialize)]
struct HashRow {
    id: String,
    session_id: String,
    title: String,
    description: String,
    status: String,
    created_by: String,
    #[serde(default)]
    owner: Option<String>,
    #[serde(default)]
    depends_on_json: String,
    #[serde(default)]
    metadata_json: String,
    #[serde(default)]
    output_json: Option<String>,
    #[serde(default)]
    error: Option<String>,
    created_at: String,
    updated_at: String,
    #[serde(default)]
    claimed_at: Option<String>,
    #[serde(default)]
    completed_at: Option<String>,
}

fn deserialize_task(map: HashMap<String, String>) -> Result<Task, BoardError> {
    let row: HashRow = deserialize_from_map(&map)?;
    let id = Uuid::parse_str(&row.id).map_err(|e| BoardError::Redis(format!("bad id: {e}")))?;
    let session_id = Uuid::parse_str(&row.session_id)
        .map_err(|e| BoardError::Redis(format!("bad session_id: {e}")))?;
    let status = TaskStatus::parse(&row.status)
        .ok_or_else(|| BoardError::Redis(format!("bad status: {}", row.status)))?;
    let depends_on: Vec<Uuid> = if row.depends_on_json.is_empty() {
        Vec::new()
    } else {
        serde_json::from_str(&row.depends_on_json)?
    };
    let metadata: serde_json::Value = if row.metadata_json.is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::from_str(&row.metadata_json)?
    };
    let output = match row.output_json.as_deref() {
        Some(s) if !s.is_empty() => Some(serde_json::from_str(s)?),
        _ => None,
    };
    let created_at = parse_dt(&row.created_at)?;
    let updated_at = parse_dt(&row.updated_at)?;
    let claimed_at = match row.claimed_at.as_deref() {
        Some(s) if !s.is_empty() => Some(parse_dt(s)?),
        _ => None,
    };
    let completed_at = match row.completed_at.as_deref() {
        Some(s) if !s.is_empty() => Some(parse_dt(s)?),
        _ => None,
    };
    Ok(Task {
        id,
        session_id,
        title: row.title,
        description: row.description,
        status,
        created_by: row.created_by,
        owner: row.owner,
        depends_on,
        metadata,
        output,
        error: row.error,
        created_at,
        updated_at,
        claimed_at,
        completed_at,
    })
}

fn deserialize_from_map<T: for<'de> Deserialize<'de>>(
    map: &HashMap<String, String>,
) -> Result<T, BoardError> {
    // serde_json::from_value requires a JSON-shaped input. Convert.
    let json_map: HashMap<&str, &str> = map.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let v = serde_json::Value::Object(
        json_map
            .into_iter()
            .map(|(k, v)| (k.to_string(), serde_json::Value::String(v.to_string())))
            .collect(),
    );
    Ok(serde_json::from_value(v)?)
}

fn parse_dt(s: &str) -> Result<DateTime<Utc>, BoardError> {
    DateTime::parse_from_rfc3339(s)
        .map(|d| d.with_timezone(&Utc))
        .map_err(|e| BoardError::Redis(format!("bad datetime {s}: {e}")))
}

// ---------------- Lua scripts ----------------
//
// Each script runs atomically on the Redis server (Lua execution is
// single-threaded inside Redis). This is what guards the claim race.

/// KEYS[1] = task hash
/// KEYS[2] = pending status set
/// KEYS[3] = claimed status set
/// ARGV[1] = agent
/// ARGV[2] = now (RFC3339)
/// ARGV[3] = task id
const CLAIM_SCRIPT: &str = r#"
    local status = redis.call('HGET', KEYS[1], 'status')
    if status ~= 'pending' then return 'not_claimable' end
    redis.call('HSET', KEYS[1],
        'status', 'claimed',
        'owner', ARGV[1],
        'claimed_at', ARGV[2],
        'updated_at', ARGV[2])
    redis.call('SREM', KEYS[2], ARGV[3])
    redis.call('SADD', KEYS[3], ARGV[3])
    return 'ok'
"#;

/// KEYS[1] = task hash
/// KEYS[2] = from-status set (expected to be InProgress)
/// KEYS[3] = pending set (fallback if status was Pending and agent bypassed Claim)
/// KEYS[4] = claimed set (fallback if status was Claimed and agent bypassed Start)
/// KEYS[5] = completed set
/// ARGV[1] = agent (must equal task owner)
/// ARGV[2] = now
/// ARGV[3] = output JSON
/// ARGV[4] = task id
const COMPLETE_SCRIPT: &str = r#"
    local owner = redis.call('HGET', KEYS[1], 'owner')
    if owner ~= ARGV[1] then return 'not_owner' end
    local status = redis.call('HGET', KEYS[1], 'status')
    if status == 'completed' or status == 'failed' or status == 'cancelled' then
        return 'terminal'
    end
    redis.call('HSET', KEYS[1],
        'status', 'completed',
        'output_json', ARGV[3],
        'completed_at', ARGV[2],
        'updated_at', ARGV[2])
    -- remove from whichever set the task was in
    redis.call('SREM', KEYS[2], ARGV[4])
    redis.call('SREM', KEYS[3], ARGV[4])
    redis.call('SREM', KEYS[4], ARGV[4])
    redis.call('SADD', KEYS[5], ARGV[4])
    return 'ok'
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_builders_are_stable() {
        let sid = Uuid::nil();
        let tid = Uuid::nil();
        assert_eq!(
            key_task_hash(sid, tid),
            "council:session:00000000-0000-0000-0000-000000000000:task:00000000-0000-0000-0000-000000000000"
        );
        assert_eq!(
            key_tasks_all(sid),
            "council:session:00000000-0000-0000-0000-000000000000:tasks:all"
        );
        assert_eq!(
            key_tasks_status(sid, TaskStatus::Pending),
            "council:session:00000000-0000-0000-0000-000000000000:tasks:by_status:pending"
        );
    }
}
