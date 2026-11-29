//! Repository methods on [`PgStore`] for workflow runs, checkpoints,
//! human interrupts, and versioned artifacts.

use uuid::Uuid;

use crate::{
    ArtifactRecord, HumanInterruptRecord, NewArtifact, NewHumanInterrupt, NewWorkflowRun, PgStore,
    StoreError, UpdateWorkflowRun, WorkflowCheckpointRecord, WorkflowRunRecord,
};

impl PgStore {
    // ---------------- workflow runs ----------------

    /// Insert a new workflow run record.
    pub async fn create_workflow_run(
        &self,
        input: NewWorkflowRun,
    ) -> Result<WorkflowRunRecord, StoreError> {
        let id = input.id.unwrap_or_else(Uuid::new_v4);
        let row = sqlx::query_as::<_, WorkflowRunRecord>(
            r#"
            INSERT INTO workflow_runs (
                id, project_id, session_id, template, current_stage, status,
                company_state, engineering_state, retry_count, max_retries
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 0, $9)
            RETURNING
                id, project_id, session_id, template, current_stage, status,
                company_state, engineering_state, retry_count, max_retries,
                created_at, updated_at
            "#,
        )
        .bind(id)
        .bind(input.project_id)
        .bind(input.session_id)
        .bind(input.template)
        .bind(input.current_stage)
        .bind(input.status)
        .bind(input.company_state)
        .bind(input.engineering_state)
        .bind(input.max_retries)
        .fetch_one(&self.pool)
        .await?;

        Ok(row)
    }

    /// Fetch a workflow run by its UUID.
    pub async fn get_workflow_run(
        &self,
        id: Uuid,
    ) -> Result<Option<WorkflowRunRecord>, StoreError> {
        let row = sqlx::query_as::<_, WorkflowRunRecord>(
            r#"
            SELECT
                id, project_id, session_id, template, current_stage, status,
                company_state, engineering_state, retry_count, max_retries,
                created_at, updated_at
            FROM workflow_runs
            WHERE id = $1
            "#,
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;

        Ok(row)
    }

    /// List workflow runs ordered newest-first, optionally filtered by `project_id`.
    pub async fn list_workflow_runs(
        &self,
        project_id: Option<Uuid>,
        limit: i64,
    ) -> Result<Vec<WorkflowRunRecord>, StoreError> {
        let capped = limit.clamp(1, 200);
        let rows = match project_id {
            Some(pid) => {
                sqlx::query_as::<_, WorkflowRunRecord>(
                    r#"
                    SELECT
                        id, project_id, session_id, template, current_stage, status,
                        company_state, engineering_state, retry_count, max_retries,
                        created_at, updated_at
                    FROM workflow_runs
                    WHERE project_id = $1
                    ORDER BY created_at DESC
                    LIMIT $2
                    "#,
                )
                .bind(pid)
                .bind(capped)
                .fetch_all(&self.pool)
                .await?
            }
            None => {
                sqlx::query_as::<_, WorkflowRunRecord>(
                    r#"
                    SELECT
                        id, project_id, session_id, template, current_stage, status,
                        company_state, engineering_state, retry_count, max_retries,
                        created_at, updated_at
                    FROM workflow_runs
                    ORDER BY created_at DESC
                    LIMIT $1
                    "#,
                )
                .bind(capped)
                .fetch_all(&self.pool)
                .await?
            }
        };

        Ok(rows)
    }

    /// List all runs currently in `running` or `waiting_human` state for startup recovery.
    pub async fn list_active_workflow_runs(&self) -> Result<Vec<WorkflowRunRecord>, StoreError> {
        let rows = sqlx::query_as::<_, WorkflowRunRecord>(
            r#"
            SELECT
                id, project_id, session_id, template, current_stage, status,
                company_state, engineering_state, retry_count, max_retries,
                created_at, updated_at
            FROM workflow_runs
            WHERE status IN ('running', 'waiting_human')
            ORDER BY created_at ASC
            "#,
        )
        .fetch_all(&self.pool)
        .await?;

        Ok(rows)
    }

    /// Update a workflow run's current stage, status, serialized states, and retry counter.
    pub async fn update_workflow_run(
        &self,
        id: Uuid,
        patch: UpdateWorkflowRun,
    ) -> Result<Option<WorkflowRunRecord>, StoreError> {
        let row = sqlx::query_as::<_, WorkflowRunRecord>(
            r#"
            UPDATE workflow_runs
            SET
                current_stage     = $2,
                status            = $3,
                company_state     = $4,
                engineering_state = $5,
                retry_count       = $6,
                updated_at        = NOW()
            WHERE id = $1
            RETURNING
                id, project_id, session_id, template, current_stage, status,
                company_state, engineering_state, retry_count, max_retries,
                created_at, updated_at
            "#,
        )
        .bind(id)
        .bind(patch.current_stage)
        .bind(patch.status)
        .bind(patch.company_state)
        .bind(patch.engineering_state)
        .bind(patch.retry_count)
        .fetch_optional(&self.pool)
        .await?;

        Ok(row)
    }

    // ---------------- checkpoints ----------------

    /// Append a monotonically numbered checkpoint snapshot (`seq = MAX(seq) + 1`, starting at `0`)
    /// for `run_id`.
    pub async fn append_checkpoint(
        &self,
        run_id: Uuid,
        stage: &str,
        state_snapshot: serde_json::Value,
    ) -> Result<WorkflowCheckpointRecord, StoreError> {
        let id = Uuid::new_v4();
        let row = sqlx::query_as::<_, WorkflowCheckpointRecord>(
            r#"
            INSERT INTO workflow_checkpoints (id, run_id, seq, stage, state_snapshot)
            VALUES (
                $1,
                $2,
                COALESCE((SELECT MAX(seq) + 1 FROM workflow_checkpoints WHERE run_id = $2), 0),
                $3,
                $4
            )
            RETURNING id, run_id, seq, stage, state_snapshot, created_at
            "#,
        )
        .bind(id)
        .bind(run_id)
        .bind(stage)
        .bind(state_snapshot)
        .fetch_one(&self.pool)
        .await?;

        Ok(row)
    }

    /// List checkpoints for `run_id` in ascending sequence order.
    pub async fn list_checkpoints(
        &self,
        run_id: Uuid,
    ) -> Result<Vec<WorkflowCheckpointRecord>, StoreError> {
        let rows = sqlx::query_as::<_, WorkflowCheckpointRecord>(
            r#"
            SELECT id, run_id, seq, stage, state_snapshot, created_at
            FROM workflow_checkpoints
            WHERE run_id = $1
            ORDER BY seq ASC
            "#,
        )
        .bind(run_id)
        .fetch_all(&self.pool)
        .await?;

        Ok(rows)
    }

    // ---------------- human interrupts ----------------

    /// Create a pending HITL interrupt for `run_id`.
    pub async fn create_interrupt(
        &self,
        input: NewHumanInterrupt,
    ) -> Result<HumanInterruptRecord, StoreError> {
        let id = input.id.unwrap_or_else(Uuid::new_v4);
        let row = sqlx::query_as::<_, HumanInterruptRecord>(
            r#"
            INSERT INTO human_interrupts (id, run_id, session_id, kind, payload, status)
            VALUES ($1, $2, $3, $4, $5, 'pending')
            RETURNING id, run_id, session_id, kind, payload, status, decision, created_at, resolved_at
            "#,
        )
        .bind(id)
        .bind(input.run_id)
        .bind(input.session_id)
        .bind(input.kind)
        .bind(input.payload)
        .fetch_one(&self.pool)
        .await?;

        Ok(row)
    }

    /// Fetch an interrupt by its UUID.
    pub async fn get_interrupt(
        &self,
        id: Uuid,
    ) -> Result<Option<HumanInterruptRecord>, StoreError> {
        let row = sqlx::query_as::<_, HumanInterruptRecord>(
            r#"
            SELECT id, run_id, session_id, kind, payload, status, decision, created_at, resolved_at
            FROM human_interrupts
            WHERE id = $1
            "#,
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;

        Ok(row)
    }

    /// List interrupts for `run_id` ordered chronologically, optionally filtered by `status`.
    pub async fn list_interrupts(
        &self,
        run_id: Uuid,
        status: Option<&str>,
    ) -> Result<Vec<HumanInterruptRecord>, StoreError> {
        let rows = match status {
            Some(st) => {
                sqlx::query_as::<_, HumanInterruptRecord>(
                    r#"
                    SELECT id, run_id, session_id, kind, payload, status, decision, created_at, resolved_at
                    FROM human_interrupts
                    WHERE run_id = $1 AND status = $2
                    ORDER BY created_at ASC
                    "#,
                )
                .bind(run_id)
                .bind(st)
                .fetch_all(&self.pool)
                .await?
            }
            None => {
                sqlx::query_as::<_, HumanInterruptRecord>(
                    r#"
                    SELECT id, run_id, session_id, kind, payload, status, decision, created_at, resolved_at
                    FROM human_interrupts
                    WHERE run_id = $1
                    ORDER BY created_at ASC
                    "#,
                )
                .bind(run_id)
                .fetch_all(&self.pool)
                .await?
            }
        };

        Ok(rows)
    }

    /// Return the most recent `pending` interrupt for `run_id`, if any.
    pub async fn get_latest_pending_interrupt(
        &self,
        run_id: Uuid,
    ) -> Result<Option<HumanInterruptRecord>, StoreError> {
        let row = sqlx::query_as::<_, HumanInterruptRecord>(
            r#"
            SELECT id, run_id, session_id, kind, payload, status, decision, created_at, resolved_at
            FROM human_interrupts
            WHERE run_id = $1 AND status = 'pending'
            ORDER BY created_at DESC
            LIMIT 1
            "#,
        )
        .bind(run_id)
        .fetch_optional(&self.pool)
        .await?;

        Ok(row)
    }

    /// Return a resolved interrupt to `pending` so the operator can decide again.
    ///
    /// Only reopens when the stored decision still equals `decision`, so a
    /// caller can undo exactly its own resolution and never someone else's.
    /// Returns `true` when a row was reopened.
    pub async fn reopen_interrupt(
        &self,
        id: Uuid,
        decision: &serde_json::Value,
    ) -> Result<bool, StoreError> {
        let result = sqlx::query(
            r#"
            UPDATE human_interrupts
            SET
                status      = 'pending',
                decision    = NULL,
                resolved_at = NULL
            WHERE id = $1 AND status = 'resolved' AND decision = $2
            "#,
        )
        .bind(id)
        .bind(decision)
        .execute(&self.pool)
        .await?;

        Ok(result.rows_affected() > 0)
    }

    /// Atomically mark a `pending` interrupt as `resolved` with `decision`.
    /// Returns `None` if the interrupt does not exist or was already resolved.
    pub async fn resolve_interrupt(
        &self,
        id: Uuid,
        decision: serde_json::Value,
    ) -> Result<Option<HumanInterruptRecord>, StoreError> {
        let row = sqlx::query_as::<_, HumanInterruptRecord>(
            r#"
            UPDATE human_interrupts
            SET
                status      = 'resolved',
                decision    = $2,
                resolved_at = NOW()
            WHERE id = $1 AND status = 'pending'
            RETURNING id, run_id, session_id, kind, payload, status, decision, created_at, resolved_at
            "#,
        )
        .bind(id)
        .bind(decision)
        .fetch_optional(&self.pool)
        .await?;

        Ok(row)
    }

    // ---------------- artifacts ----------------

    /// Insert a new versioned artifact (`version = MAX(version) + 1`, starting at `1`)
    /// scoped by `(run_id, kind)`.
    pub async fn create_artifact(&self, input: NewArtifact) -> Result<ArtifactRecord, StoreError> {
        let id = input.id.unwrap_or_else(Uuid::new_v4);
        let row = sqlx::query_as::<_, ArtifactRecord>(
            r#"
            INSERT INTO artifacts (id, run_id, kind, version, title, content_md, created_by)
            VALUES (
                $1,
                $2,
                $3,
                COALESCE((SELECT MAX(version) + 1 FROM artifacts WHERE run_id = $2 AND kind = $3), 1),
                $4,
                $5,
                $6
            )
            RETURNING id, run_id, kind, version, title, content_md, created_by, created_at
            "#,
        )
        .bind(id)
        .bind(input.run_id)
        .bind(input.kind)
        .bind(input.title)
        .bind(input.content_md)
        .bind(input.created_by)
        .fetch_one(&self.pool)
        .await?;

        Ok(row)
    }

    /// Fetch an artifact by its UUID.
    pub async fn get_artifact(&self, id: Uuid) -> Result<Option<ArtifactRecord>, StoreError> {
        let row = sqlx::query_as::<_, ArtifactRecord>(
            r#"
            SELECT id, run_id, kind, version, title, content_md, created_by, created_at
            FROM artifacts
            WHERE id = $1
            "#,
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;

        Ok(row)
    }

    /// Fetch the highest-versioned artifact of `kind` for `run_id`.
    pub async fn get_latest_artifact(
        &self,
        run_id: Uuid,
        kind: &str,
    ) -> Result<Option<ArtifactRecord>, StoreError> {
        let row = sqlx::query_as::<_, ArtifactRecord>(
            r#"
            SELECT id, run_id, kind, version, title, content_md, created_by, created_at
            FROM artifacts
            WHERE run_id = $1 AND kind = $2
            ORDER BY version DESC
            LIMIT 1
            "#,
        )
        .bind(run_id)
        .bind(kind)
        .fetch_optional(&self.pool)
        .await?;

        Ok(row)
    }

    /// Fetch a specific version of an artifact of `kind` for `run_id`.
    pub async fn get_artifact_by_version(
        &self,
        run_id: Uuid,
        kind: &str,
        version: i32,
    ) -> Result<Option<ArtifactRecord>, StoreError> {
        let row = sqlx::query_as::<_, ArtifactRecord>(
            r#"
            SELECT id, run_id, kind, version, title, content_md, created_by, created_at
            FROM artifacts
            WHERE run_id = $1 AND kind = $2 AND version = $3
            "#,
        )
        .bind(run_id)
        .bind(kind)
        .bind(version)
        .fetch_optional(&self.pool)
        .await?;

        Ok(row)
    }

    /// List artifacts for `run_id`, optionally filtered by `kind`.
    pub async fn list_artifacts(
        &self,
        run_id: Uuid,
        kind: Option<&str>,
    ) -> Result<Vec<ArtifactRecord>, StoreError> {
        let rows = match kind {
            Some(k) => {
                sqlx::query_as::<_, ArtifactRecord>(
                    r#"
                    SELECT id, run_id, kind, version, title, content_md, created_by, created_at
                    FROM artifacts
                    WHERE run_id = $1 AND kind = $2
                    ORDER BY created_at ASC, version ASC
                    "#,
                )
                .bind(run_id)
                .bind(k)
                .fetch_all(&self.pool)
                .await?
            }
            None => {
                sqlx::query_as::<_, ArtifactRecord>(
                    r#"
                    SELECT id, run_id, kind, version, title, content_md, created_by, created_at
                    FROM artifacts
                    WHERE run_id = $1
                    ORDER BY created_at ASC, version ASC
                    "#,
                )
                .bind(run_id)
                .fetch_all(&self.pool)
                .await?
            }
        };

        Ok(rows)
    }
}
