//! Live Qdrant integration test for [`council_knowledge::KnowledgeService`].
//!
//! Connects to Qdrant at `COUNCIL_QDRANT_URL` (default `http://127.0.0.1:6333`)
//! and skips cleanly if Qdrant is not reachable.

use std::sync::Arc;

use council_knowledge::{
    IngestRequest, KnowledgeService, LocalHashEmbedder, QdrantBackend, SearchFilter, SourceType,
};
use serde_json::json;
use uuid::Uuid;

const DEFAULT_QDRANT_URL: &str = "http://127.0.0.1:6333";

fn qdrant_url() -> String {
    std::env::var("COUNCIL_QDRANT_URL").unwrap_or_else(|_| DEFAULT_QDRANT_URL.to_string())
}

#[tokio::test]
async fn qdrant_hybrid_ingest_search_and_citations() {
    let url = qdrant_url();
    let backend = Arc::new(QdrantBackend::new(&url, None));
    if !backend.ready().await {
        eprintln!("skipping qdrant_hybrid test: Qdrant not reachable at {url}");
        return;
    }

    let collection = format!("test_council_kb_{}", Uuid::new_v4());
    let service = KnowledgeService::new(
        backend.clone(),
        Arc::new(LocalHashEmbedder::default()),
        None,
    );

    let md_doc = service
        .ingest(IngestRequest {
            collection: collection.clone(),
            project_id: None,
            session_id: None,
            source_type: SourceType::Markdown,
            source_uri: "research/competitors.md".into(),
            title: "Competitor Pricing Report".into(),
            content: "# Competitors\n\n## Acme Retrieval\nAcme charges $49 per seat for hybrid vector search and OCR citations.\n\n## BetaDB\nBetaDB focuses on managed Postgres storage.\n".into(),
            metadata: json!({ "market": "ai-rag" }),
            ingested_by: "market_researcher".into(),
        })
        .await
        .expect("ingest markdown");
    assert!(md_doc.chunk_count >= 1);
    assert!(!md_doc.skipped_unchanged);

    let code_doc = service
        .ingest(IngestRequest {
            collection: collection.clone(),
            project_id: None,
            session_id: None,
            source_type: SourceType::Code,
            source_uri: "crates/auth/src/token.rs".into(),
            title: "token.rs".into(),
            content: "pub fn verify_jwt_signature(token: &str) -> bool {\n    !token.is_empty()\n}\n".into(),
            metadata: json!({ "lang": "rust" }),
            ingested_by: "architect".into(),
        })
        .await
        .expect("ingest code");
    assert_eq!(code_doc.chunk_count, 1);

    // Re-ingest same source_uri updates idempotently without duplicating chunks.
    let reingest = service
        .ingest(IngestRequest {
            collection: collection.clone(),
            project_id: None,
            session_id: None,
            source_type: SourceType::Code,
            source_uri: "crates/auth/src/token.rs".into(),
            title: "token.rs".into(),
            content: "pub fn verify_jwt_signature(token: &str) -> bool {\n    token.starts_with(\"v2.\")\n}\n".into(),
            metadata: json!({ "lang": "rust" }),
            ingested_by: "architect".into(),
        })
        .await
        .expect("reingest code");
    assert_eq!(reingest.doc_id, code_doc.doc_id);

    // Hybrid search should rank the competitor pricing chunk first and include citations.
    let hits = service
        .search(
            &collection,
            "Acme pricing hybrid vector search OCR citations",
            SearchFilter::default(),
            5,
        )
        .await
        .expect("hybrid search");
    assert!(!hits.is_empty(), "expected at least one search hit");
    assert_eq!(hits[0].citation.source_uri, "research/competitors.md");
    assert_eq!(hits[0].citation.doc_id, md_doc.doc_id);
    assert!(hits[0].citation.line_start.is_some());
    assert!(hits[0].citation.line_end.is_some());

    // Filtered search by source_type = Code returns the updated Rust snippet.
    let code_hits = service
        .search(
            &collection,
            "verify_jwt_signature",
            SearchFilter {
                source_type: Some(SourceType::Code),
                ..Default::default()
            },
            5,
        )
        .await
        .expect("filtered code search");
    assert_eq!(code_hits.len(), 1);
    assert_eq!(code_hits[0].citation.source_uri, "crates/auth/src/token.rs");
    assert!(code_hits[0].text.contains("v2."));

    // Scroll chunks & list sources.
    let chunks = service
        .get_document_chunks(&collection, md_doc.doc_id, 0, 10)
        .await
        .expect("get_document_chunks");
    assert_eq!(chunks.len(), md_doc.chunk_count);

    let sources = service
        .list_sources(&collection, None, 20)
        .await
        .expect("list_sources");
    assert_eq!(sources.len(), 2);

    // Cleanup temporary test collection.
    backend
        .delete_collection(&collection)
        .await
        .expect("cleanup collection");
}
