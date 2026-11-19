//! Integration tests for [`council_store::PgStore`].
//!
//! Connects to PostgreSQL at `COUNCIL_DATABASE_URL` (default
//! `postgres://council:council@127.0.0.1:5434/council`) and skips cleanly if
//! PostgreSQL is unreachable.

use council_store::{
    NewArtifact, NewHumanInterrupt, NewProject, NewWorkflowRun, PgStore, UpdateWorkflowRun,
    UpsertKnowledgeDocument,
};
use uuid::Uuid;

const DEFAULT_DATABASE_URL: &str = "postgres://council:council@127.0.0.1:5434/council";

fn database_url() -> String {
    std::env::var("COUNCIL_DATABASE_URL").unwrap_or_else(|_| DEFAULT_DATABASE_URL.to_string())
}

#[tokio::test]
async fn projects_and_knowledge_documents_roundtrip() {
    let url = database_url();
    let store = match PgStore::connect(&url).await {
        Ok(s) => s,
        Err(e) => {
            eprintln!("skipping pg_store test: postgres unreachable at {url}: {e}");
            return;
        }
    };

    store.migrate().await.expect("migrations");

    let tag = Uuid::new_v4();
    let collection = format!("test_project_{tag}");
    let created = store
        .create_project(NewProject {
            name: format!("Test Project {tag}"),
            idea: "Build an AI research assistant".into(),
            repo_path: Some("/tmp/test-repo".into()),
            base_branch: None,
            qdrant_collection: Some(collection.clone()),
        })
        .await
        .expect("create_project");
    assert_eq!(created.base_branch, "main");
    assert_eq!(created.qdrant_collection, collection);

    let fetched = store
        .get_project(created.id)
        .await
        .expect("get_project")
        .expect("project exists");
    assert_eq!(fetched.id, created.id);
    assert_eq!(fetched.name, created.name);

    let listed = store.list_projects(50).await.expect("list_projects");
    assert!(listed.iter().any(|p| p.id == created.id));

    // Upsert a knowledge document, then re-upsert on the same (collection, source_uri).
    let doc1 = store
        .upsert_knowledge_document(UpsertKnowledgeDocument {
            id: None,
            project_id: Some(created.id),
            collection_name: collection.clone(),
            source_type: "web".into(),
            source_uri: "https://example.com/pricing".into(),
            title: "Example Pricing".into(),
            content_hash: "hash_v1".into(),
            chunk_count: 3,
            metadata: serde_json::json!({ "tier": "pro" }),
            ingested_by: "market_researcher".into(),
        })
        .await
        .expect("upsert_knowledge_document v1");
    assert_eq!(doc1.chunk_count, 3);

    let doc2 = store
        .upsert_knowledge_document(UpsertKnowledgeDocument {
            id: Some(Uuid::new_v4()), // should preserve doc1.id on conflict
            project_id: Some(created.id),
            collection_name: collection.clone(),
            source_type: "markdown".into(),
            source_uri: "https://example.com/pricing".into(),
            title: "Example Pricing Updated".into(),
            content_hash: "hash_v2".into(),
            chunk_count: 5,
            metadata: serde_json::json!({ "tier": "enterprise" }),
            ingested_by: "prd_planner".into(),
        })
        .await
        .expect("upsert_knowledge_document v2");
    assert_eq!(doc2.id, doc1.id);
    assert_eq!(doc2.content_hash, "hash_v2");
    assert_eq!(doc2.chunk_count, 5);
    assert_eq!(doc2.title, "Example Pricing Updated");

    // Insert a second document with source_type = "code" to test filtering.
    let doc_code = store
        .upsert_knowledge_document(UpsertKnowledgeDocument {
            id: None,
            project_id: Some(created.id),
            collection_name: collection.clone(),
            source_type: "code".into(),
            source_uri: "src/lib.rs".into(),
            title: "lib.rs".into(),
            content_hash: "code_hash".into(),
            chunk_count: 2,
            metadata: serde_json::json!({}),
            ingested_by: "architect".into(),
        })
        .await
        .expect("upsert code doc");

    let by_uri = store
        .find_knowledge_document_by_uri(&collection, "https://example.com/pricing")
        .await
        .expect("find_by_uri")
        .expect("doc present");
    assert_eq!(by_uri.id, doc1.id);

    let all_docs = store
        .list_knowledge_documents(&collection, None, 50)
        .await
        .expect("list all docs");
    assert_eq!(all_docs.len(), 2);

    let code_only = store
        .list_knowledge_documents(&collection, Some("code"), 50)
        .await
        .expect("list code docs");
    assert_eq!(code_only.len(), 1);
    assert_eq!(code_only[0].id, doc_code.id);

    assert!(store
        .delete_knowledge_document(doc1.id)
        .await
        .expect("delete doc1"));
    assert!(store
        .get_knowledge_document(doc1.id)
        .await
        .expect("get after delete")
        .is_none());

    // Cleanup cascades remaining doc_code.
    assert!(store
        .delete_project(created.id)
        .await
        .expect("delete_project"));
    assert!(store
        .get_project(created.id)
        .await
        .expect("get deleted project")
        .is_none());
}

#[tokio::test]
async fn workflow_checkpoints_interrupts_and_artifacts_roundtrip() {
    let url = database_url();
    let store = match PgStore::connect(&url).await {
        Ok(s) => s,
        Err(e) => {
            eprintln!("skipping pg_store workflow test: postgres unreachable at {url}: {e}");
            return;
        }
    };

    store.migrate().await.expect("migrations");

    let tag = Uuid::new_v4();
    let project = store
        .create_project(NewProject {
            name: format!("WF Test {tag}"),
            idea: "Launch automated QA platform".into(),
            repo_path: None,
            base_branch: None,
            qdrant_collection: Some(format!("wf_test_{tag}")),
        })
        .await
        .expect("create_project");

    let session_id = Uuid::new_v4();
    let run = store
        .create_workflow_run(NewWorkflowRun {
            id: None,
            project_id: project.id,
            session_id,
            template: "ai_company".into(),
            current_stage: "market_research".into(),
            status: "running".into(),
            company_state: serde_json::json!({ "idea": project.idea }),
            engineering_state: None,
            max_retries: 3,
        })
        .await
        .expect("create_workflow_run");
    assert_eq!(run.retry_count, 0);
    assert_eq!(run.status, "running");

    let fetched = store
        .get_workflow_run(run.id)
        .await
        .expect("get_workflow_run")
        .expect("run exists");
    assert_eq!(fetched.session_id, session_id);

    let active = store
        .list_active_workflow_runs()
        .await
        .expect("list_active_workflow_runs");
    assert!(active.iter().any(|r| r.id == run.id));

    // Checkpoints increment monotonically from 0 -> 1 -> 2.
    let cp0 = store
        .append_checkpoint(run.id, "market_research", serde_json::json!({ "step": 0 }))
        .await
        .expect("cp0");
    let cp1 = store
        .append_checkpoint(run.id, "prd_planner", serde_json::json!({ "step": 1 }))
        .await
        .expect("cp1");
    let cp2 = store
        .append_checkpoint(run.id, "human_approval", serde_json::json!({ "step": 2 }))
        .await
        .expect("cp2");
    assert_eq!((cp0.seq, cp1.seq, cp2.seq), (0, 1, 2));

    let cps = store
        .list_checkpoints(run.id)
        .await
        .expect("list_checkpoints");
    assert_eq!(
        cps.iter().map(|c| c.seq).collect::<Vec<_>>(),
        vec![0, 1, 2]
    );

    // Update run to waiting_human.
    let updated = store
        .update_workflow_run(
            run.id,
            UpdateWorkflowRun {
                current_stage: "human_approval".into(),
                status: "waiting_human".into(),
                company_state: serde_json::json!({ "idea": project.idea, "prd_status": "pending" }),
                engineering_state: Some(serde_json::json!({ "bugfix_target": "both" })),
                retry_count: 1,
            },
        )
        .await
        .expect("update_workflow_run")
        .expect("updated run present");
    assert_eq!(updated.status, "waiting_human");
    assert_eq!(updated.retry_count, 1);

    let by_proj = store
        .list_workflow_runs(Some(project.id), 20)
        .await
        .expect("list_workflow_runs");
    assert_eq!(by_proj.len(), 1);
    assert_eq!(by_proj[0].current_stage, "human_approval");

    // Artifacts auto-increment version per (run_id, kind).
    let prd_v1 = store
        .create_artifact(NewArtifact {
            id: None,
            run_id: run.id,
            kind: "prd".into(),
            title: "Initial PRD".into(),
            content_md: "# PRD v1".into(),
            created_by: "prd_planner".into(),
        })
        .await
        .expect("prd_v1");
    let prd_v2 = store
        .create_artifact(NewArtifact {
            id: None,
            run_id: run.id,
            kind: "prd".into(),
            title: "Revised PRD".into(),
            content_md: "# PRD v2".into(),
            created_by: "prd_planner".into(),
        })
        .await
        .expect("prd_v2");
    let research_v1 = store
        .create_artifact(NewArtifact {
            id: None,
            run_id: run.id,
            kind: "market_research".into(),
            title: "Market Research".into(),
            content_md: "# Research".into(),
            created_by: "market_researcher".into(),
        })
        .await
        .expect("research_v1");
    assert_eq!(prd_v1.version, 1);
    assert_eq!(prd_v2.version, 2);
    assert_eq!(research_v1.version, 1);

    let latest_prd = store
        .get_latest_artifact(run.id, "prd")
        .await
        .expect("get_latest_artifact")
        .expect("prd present");
    assert_eq!(latest_prd.id, prd_v2.id);

    let v1_by_ver = store
        .get_artifact_by_version(run.id, "prd", 1)
        .await
        .expect("get_artifact_by_version")
        .expect("v1 present");
    assert_eq!(v1_by_ver.id, prd_v1.id);
    assert_eq!(
        store.get_artifact(prd_v1.id).await.unwrap().unwrap().title,
        "Initial PRD"
    );
    assert_eq!(
        store.list_artifacts(run.id, Some("prd")).await.unwrap().len(),
        2
    );
    assert_eq!(store.list_artifacts(run.id, None).await.unwrap().len(), 3);

    // Human interrupts: create pending, fetch pending, resolve idempotently.
    let intr = store
        .create_interrupt(NewHumanInterrupt {
            id: None,
            run_id: run.id,
            session_id,
            kind: "prd_review".into(),
            payload: serde_json::json!({ "prd_artifact_id": prd_v2.id }),
        })
        .await
        .expect("create_interrupt");
    assert_eq!(intr.status, "pending");

    let pending = store
        .get_latest_pending_interrupt(run.id)
        .await
        .expect("get_latest_pending_interrupt")
        .expect("pending interrupt present");
    assert_eq!(pending.id, intr.id);
    assert_eq!(
        store
            .list_interrupts(run.id, Some("pending"))
            .await
            .unwrap()
            .len(),
        1
    );

    let resolved = store
        .resolve_interrupt(intr.id, serde_json::json!({ "approved": true }))
        .await
        .expect("resolve_interrupt")
        .expect("interrupt resolved");
    assert_eq!(resolved.status, "resolved");
    assert!(resolved.resolved_at.is_some());

    // Second resolution attempt returns None (idempotent guard).
    assert!(store
        .resolve_interrupt(intr.id, serde_json::json!({ "approved": false }))
        .await
        .expect("second resolve")
        .is_none());
    assert!(store
        .get_latest_pending_interrupt(run.id)
        .await
        .expect("pending after resolve")
        .is_none());
    assert_eq!(store.list_interrupts(run.id, None).await.unwrap().len(), 1);
    assert_eq!(
        store
            .get_interrupt(intr.id)
            .await
            .unwrap()
            .unwrap()
            .status,
        "resolved"
    );

    // Cleanup cascades runs, checkpoints, interrupts, and artifacts.
    assert!(store.delete_project(project.id).await.expect("delete_project"));
}
