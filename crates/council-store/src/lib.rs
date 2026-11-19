//! `council-store` — durable PostgreSQL storage for Council.
//!
//! Stores projects, workflow runs, state checkpoints, HITL interrupts,
//! versioned artifacts, and metadata for Qdrant-indexed knowledge documents.

use std::time::Duration;

use sqlx::postgres::PgPoolOptions;
use sqlx::PgPool;
use tracing::debug;
use uuid::Uuid;

pub mod error;
pub mod models;
mod workflow_repo;

pub use error::StoreError;
pub use models::{
    ArtifactRecord, HumanInterruptRecord, KnowledgeDocument, NewArtifact, NewHumanInterrupt,
    NewProject, NewWorkflowRun, Project, UpdateWorkflowRun, UpsertKnowledgeDocument,
    WorkflowCheckpointRecord, WorkflowRunRecord,
};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_POOL_CONNECTIONS: u32 = 10;

/// PostgreSQL persistence handle backed by a [`PgPool`]. Cheap to clone.
#[derive(Clone)]
pub struct PgStore {
    pool: PgPool,
}

impl PgStore {
    /// Connect to PostgreSQL at `database_url` using a bounded pool.
    pub async fn connect(database_url: &str) -> Result<Self, StoreError> {
        let pool = PgPoolOptions::new()
            .max_connections(MAX_POOL_CONNECTIONS)
            .acquire_timeout(CONNECT_TIMEOUT)
            .connect(database_url)
            .await?;
        Ok(Self { pool })
    }

    /// Run embedded SQL migrations against the connected database.
    pub async fn migrate(&self) -> Result<(), StoreError> {
        sqlx::migrate!("./migrations").run(&self.pool).await?;
        debug!("council-store migrations applied");
        Ok(())
    }

    /// Borrow the underlying [`PgPool`].
    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    // ---------------- projects ----------------

    /// Insert a new project. Auto-generates `id` and `qdrant_collection` (`project_{id}`)
    /// when not explicitly supplied.
    pub async fn create_project(&self, input: NewProject) -> Result<Project, StoreError> {
        let id = Uuid::new_v4();
        let base_branch = input
            .base_branch
            .filter(|b| !b.trim().is_empty())
            .unwrap_or_else(|| "main".to_string());
        let qdrant_collection = input
            .qdrant_collection
            .filter(|c| !c.trim().is_empty())
            .unwrap_or_else(|| format!("project_{id}"));

        let project = sqlx::query_as::<_, Project>(
            r#"
            INSERT INTO projects (id, name, idea, repo_path, base_branch, qdrant_collection)
            VALUES ($1, $2, $3, $4, $5, $6)
            RETURNING id, name, idea, repo_path, base_branch, qdrant_collection, created_at, updated_at
            "#,
        )
        .bind(id)
        .bind(input.name)
        .bind(input.idea)
        .bind(input.repo_path)
        .bind(base_branch)
        .bind(qdrant_collection)
        .fetch_one(&self.pool)
        .await?;

        Ok(project)
    }

    /// Fetch a project by its UUID.
    pub async fn get_project(&self, id: Uuid) -> Result<Option<Project>, StoreError> {
        let project = sqlx::query_as::<_, Project>(
            r#"
            SELECT id, name, idea, repo_path, base_branch, qdrant_collection, created_at, updated_at
            FROM projects
            WHERE id = $1
            "#,
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;

        Ok(project)
    }

    /// List recent projects ordered by `created_at` descending.
    pub async fn list_projects(&self, limit: i64) -> Result<Vec<Project>, StoreError> {
        let capped = limit.clamp(1, 200);
        let rows = sqlx::query_as::<_, Project>(
            r#"
            SELECT id, name, idea, repo_path, base_branch, qdrant_collection, created_at, updated_at
            FROM projects
            ORDER BY created_at DESC
            LIMIT $1
            "#,
        )
        .bind(capped)
        .fetch_all(&self.pool)
        .await?;

        Ok(rows)
    }

    /// Delete a project by ID. Returns `true` if a row was removed.
    pub async fn delete_project(&self, id: Uuid) -> Result<bool, StoreError> {
        let res = sqlx::query("DELETE FROM projects WHERE id = $1")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }

    // ---------------- knowledge documents ----------------

    /// Insert or update a knowledge document keyed by `(collection_name, source_uri)`.
    pub async fn upsert_knowledge_document(
        &self,
        input: UpsertKnowledgeDocument,
    ) -> Result<KnowledgeDocument, StoreError> {
        let id = input.id.unwrap_or_else(Uuid::new_v4);
        let doc = sqlx::query_as::<_, KnowledgeDocument>(
            r#"
            INSERT INTO knowledge_documents (
                id, project_id, collection_name, source_type, source_uri,
                title, content_hash, chunk_count, metadata, ingested_by
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
            ON CONFLICT (collection_name, source_uri) DO UPDATE SET
                project_id   = COALESCE(EXCLUDED.project_id, knowledge_documents.project_id),
                source_type  = EXCLUDED.source_type,
                title        = EXCLUDED.title,
                content_hash = EXCLUDED.content_hash,
                chunk_count  = EXCLUDED.chunk_count,
                metadata     = EXCLUDED.metadata,
                ingested_by  = EXCLUDED.ingested_by,
                updated_at   = NOW()
            RETURNING
                id, project_id, collection_name, source_type, source_uri,
                title, content_hash, chunk_count, metadata, ingested_by,
                created_at, updated_at
            "#,
        )
        .bind(id)
        .bind(input.project_id)
        .bind(input.collection_name)
        .bind(input.source_type)
        .bind(input.source_uri)
        .bind(input.title)
        .bind(input.content_hash)
        .bind(input.chunk_count)
        .bind(input.metadata)
        .bind(input.ingested_by)
        .fetch_one(&self.pool)
        .await?;

        Ok(doc)
    }

    /// Fetch a knowledge document by its UUID.
    pub async fn get_knowledge_document(
        &self,
        id: Uuid,
    ) -> Result<Option<KnowledgeDocument>, StoreError> {
        let doc = sqlx::query_as::<_, KnowledgeDocument>(
            r#"
            SELECT
                id, project_id, collection_name, source_type, source_uri,
                title, content_hash, chunk_count, metadata, ingested_by,
                created_at, updated_at
            FROM knowledge_documents
            WHERE id = $1
            "#,
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;

        Ok(doc)
    }

    /// Look up a knowledge document by `(collection_name, source_uri)`.
    pub async fn find_knowledge_document_by_uri(
        &self,
        collection_name: &str,
        source_uri: &str,
    ) -> Result<Option<KnowledgeDocument>, StoreError> {
        let doc = sqlx::query_as::<_, KnowledgeDocument>(
            r#"
            SELECT
                id, project_id, collection_name, source_type, source_uri,
                title, content_hash, chunk_count, metadata, ingested_by,
                created_at, updated_at
            FROM knowledge_documents
            WHERE collection_name = $1 AND source_uri = $2
            "#,
        )
        .bind(collection_name)
        .bind(source_uri)
        .fetch_optional(&self.pool)
        .await?;

        Ok(doc)
    }

    /// List knowledge documents for `collection_name`, optionally filtered by `source_type`.
    pub async fn list_knowledge_documents(
        &self,
        collection_name: &str,
        source_type: Option<&str>,
        limit: i64,
    ) -> Result<Vec<KnowledgeDocument>, StoreError> {
        let capped = limit.clamp(1, 500);
        let rows = match source_type {
            Some(st) => {
                sqlx::query_as::<_, KnowledgeDocument>(
                    r#"
                    SELECT
                        id, project_id, collection_name, source_type, source_uri,
                        title, content_hash, chunk_count, metadata, ingested_by,
                        created_at, updated_at
                    FROM knowledge_documents
                    WHERE collection_name = $1 AND source_type = $2
                    ORDER BY created_at DESC
                    LIMIT $3
                    "#,
                )
                .bind(collection_name)
                .bind(st)
                .bind(capped)
                .fetch_all(&self.pool)
                .await?
            }
            None => {
                sqlx::query_as::<_, KnowledgeDocument>(
                    r#"
                    SELECT
                        id, project_id, collection_name, source_type, source_uri,
                        title, content_hash, chunk_count, metadata, ingested_by,
                        created_at, updated_at
                    FROM knowledge_documents
                    WHERE collection_name = $1
                    ORDER BY created_at DESC
                    LIMIT $2
                    "#,
                )
                .bind(collection_name)
                .bind(capped)
                .fetch_all(&self.pool)
                .await?
            }
        };

        Ok(rows)
    }

    /// Delete a knowledge document by ID. Returns `true` if a row was removed.
    pub async fn delete_knowledge_document(&self, id: Uuid) -> Result<bool, StoreError> {
        let res = sqlx::query("DELETE FROM knowledge_documents WHERE id = $1")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }
}
