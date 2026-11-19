//! Live Qdrant integration test for [`council_knowledge::KnowledgeService`].
//!
//! Connects to Qdrant at `COUNCIL_QDRANT_URL` (default `http://127.0.0.1:6333`)
//! and skips cleanly if Qdrant is not reachable.

use std::sync::Arc;

use chrono::Utc;
use council_knowledge::{
    IngestRequest, KnowledgeBackend, KnowledgePoint, KnowledgeService, LocalHashEmbedder,
    PointPayload, QdrantBackend, SearchFilter, SourceType, SparseVector,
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

#[tokio::test]
async fn qdrant_multivector_maxsim_two_stage_rerank() {
    let url = qdrant_url();
    let backend = QdrantBackend::new(&url, None);
    if !backend.ready().await {
        eprintln!("skipping qdrant_multivector test: Qdrant not reachable at {url}");
        return;
    }

    let collection = format!("test_council_mv_{}", Uuid::new_v4());
    backend
        .ensure_collection(&collection, 4, Some(4))
        .await
        .expect("ensure colbert collection");

    let doc_exact = Uuid::new_v4();
    let doc_other = Uuid::new_v4();
    let now = Utc::now();

    backend
        .upsert_points(
            &collection,
            vec![
                KnowledgePoint {
                    id: Uuid::new_v4(),
                    dense: vec![1.0, 0.0, 0.0, 0.0],
                    sparse: SparseVector {
                        indices: vec![1],
                        values: vec![1.0],
                    },
                    multivector: Some(vec![
                        vec![0.0, 1.0, 0.0, 0.0],
                        vec![0.0, 0.0, 1.0, 0.0],
                    ]),
                    payload: PointPayload {
                        doc_id: doc_other,
                        project_id: None,
                        session_id: None,
                        source_type: SourceType::Pdf,
                        source_uri: "deck/other.pdf".into(),
                        title: "Other Deck".into(),
                        chunk_index: 0,
                        page: Some(1),
                        line_start: None,
                        line_end: None,
                        section: None,
                        bbox: None,
                        text: "Unrelated token vectors".into(),
                        metadata: json!({}),
                        ingested_by: "tester".into(),
                        ingested_at: now,
                    },
                },
                KnowledgePoint {
                    id: Uuid::new_v4(),
                    dense: vec![0.9, 0.1, 0.0, 0.0],
                    sparse: SparseVector {
                        indices: vec![1],
                        values: vec![1.0],
                    },
                    multivector: Some(vec![
                        vec![0.0, 0.0, 0.0, 1.0],
                        vec![1.0, 0.0, 0.0, 0.0],
                    ]),
                    payload: PointPayload {
                        doc_id: doc_exact,
                        project_id: None,
                        session_id: None,
                        source_type: SourceType::Pdf,
                        source_uri: "deck/exact.pdf".into(),
                        title: "Exact Deck".into(),
                        chunk_index: 0,
                        page: Some(2),
                        line_start: None,
                        line_end: None,
                        section: None,
                        bbox: Some([10.0, 20.0, 200.0, 100.0]),
                        text: "Exact MaxSim match".into(),
                        metadata: json!({}),
                        ingested_by: "tester".into(),
                        ingested_at: now,
                    },
                },
            ],
        )
        .await
        .expect("upsert multivector points");

    let hits = backend
        .query_hybrid(
            &collection,
            vec![1.0, 0.0, 0.0, 0.0],
            SparseVector {
                indices: vec![1],
                values: vec![1.0],
            },
            Some(vec![vec![0.0, 0.0, 0.0, 1.0], vec![1.0, 0.0, 0.0, 0.0]]),
            &SearchFilter::default(),
            2,
        )
        .await
        .expect("two-stage maxsim query");
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].citation.doc_id, doc_exact);
    assert_eq!(hits[0].citation.page, Some(2));
    assert_eq!(hits[0].citation.bbox, Some([10.0, 20.0, 200.0, 100.0]));

    backend
        .delete_collection(&collection)
        .await
        .expect("cleanup mv collection");
}
