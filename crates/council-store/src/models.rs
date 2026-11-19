//! Durable entity models stored in PostgreSQL.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// A Council project backed by an isolated repository/branch and Qdrant collection.
#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct Project {
    pub id: Uuid,
    pub name: String,
    pub idea: String,
    pub repo_path: Option<String>,
    pub base_branch: String,
    pub qdrant_collection: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Parameters for creating a new [`Project`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewProject {
    pub name: String,
    pub idea: String,
    pub repo_path: Option<String>,
    pub base_branch: Option<String>,
    pub qdrant_collection: Option<String>,
}

/// Metadata record for an ingested document stored in Qdrant.
#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct KnowledgeDocument {
    pub id: Uuid,
    pub project_id: Option<Uuid>,
    pub collection_name: String,
    pub source_type: String,
    pub source_uri: String,
    pub title: String,
    pub content_hash: String,
    pub chunk_count: i32,
    pub metadata: serde_json::Value,
    pub ingested_by: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Parameters for inserting or updating a [`KnowledgeDocument`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpsertKnowledgeDocument {
    pub id: Option<Uuid>,
    pub project_id: Option<Uuid>,
    pub collection_name: String,
    pub source_type: String,
    pub source_uri: String,
    pub title: String,
    pub content_hash: String,
    pub chunk_count: i32,
    pub metadata: serde_json::Value,
    pub ingested_by: String,
}

/// Persistent workflow execution record (`CompanyState` + `EngineeringState`).
#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct WorkflowRunRecord {
    pub id: Uuid,
    pub project_id: Uuid,
    pub session_id: Uuid,
    pub template: String,
    pub current_stage: String,
    pub status: String,
    pub company_state: serde_json::Value,
    pub engineering_state: Option<serde_json::Value>,
    pub retry_count: i32,
    pub max_retries: i32,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Parameters for creating a new [`WorkflowRunRecord`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewWorkflowRun {
    pub id: Option<Uuid>,
    pub project_id: Uuid,
    pub session_id: Uuid,
    pub template: String,
    pub current_stage: String,
    pub status: String,
    pub company_state: serde_json::Value,
    pub engineering_state: Option<serde_json::Value>,
    pub max_retries: i32,
}

/// Fields updated when advancing a [`WorkflowRunRecord`] through stages.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateWorkflowRun {
    pub current_stage: String,
    pub status: String,
    pub company_state: serde_json::Value,
    pub engineering_state: Option<serde_json::Value>,
    pub retry_count: i32,
}

/// Ordered state snapshot recorded at each workflow stage transition.
#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct WorkflowCheckpointRecord {
    pub id: Uuid,
    pub run_id: Uuid,
    pub seq: i32,
    pub stage: String,
    pub state_snapshot: serde_json::Value,
    pub created_at: DateTime<Utc>,
}

/// Durable human-in-the-loop interrupt awaiting operator decision.
#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct HumanInterruptRecord {
    pub id: Uuid,
    pub run_id: Uuid,
    pub session_id: Uuid,
    pub kind: String,
    pub payload: serde_json::Value,
    pub status: String,
    pub decision: Option<serde_json::Value>,
    pub created_at: DateTime<Utc>,
    pub resolved_at: Option<DateTime<Utc>>,
}

/// Parameters for creating a pending [`HumanInterruptRecord`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewHumanInterrupt {
    pub id: Option<Uuid>,
    pub run_id: Uuid,
    pub session_id: Uuid,
    pub kind: String,
    pub payload: serde_json::Value,
}

/// Versioned Markdown/spec artifact produced by an agent during a workflow run.
#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct ArtifactRecord {
    pub id: Uuid,
    pub run_id: Uuid,
    pub kind: String,
    pub version: i32,
    pub title: String,
    pub content_md: String,
    pub created_by: String,
    pub created_at: DateTime<Utc>,
}

/// Parameters for inserting a new versioned [`ArtifactRecord`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewArtifact {
    pub id: Option<Uuid>,
    pub run_id: Uuid,
    pub kind: String,
    pub title: String,
    pub content_md: String,
    pub created_by: String,
}
