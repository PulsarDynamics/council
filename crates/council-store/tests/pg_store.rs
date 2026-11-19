//! Integration tests for [`council_store::PgStore`].
//!
//! Connects to PostgreSQL at `COUNCIL_DATABASE_URL` (default
//! `postgres://council:council@127.0.0.1:5434/council`) and skips cleanly if
//! PostgreSQL is unreachable.

use council_store::{NewProject, PgStore, UpsertKnowledgeDocument};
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
