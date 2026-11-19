//! `council-knowledge` — shared vector knowledge base for Council agents.
//!
//! Coordinates chunking, dense embedding (`LocalHashEmbedder` or OpenAI-compatible
//! `/embeddings`), sparse BM25-TF tokenization, Qdrant hybrid RRF storage, and
//! optional PostgreSQL document metadata deduplication.

use std::sync::Arc;

use chrono::Utc;
use council_store::{PgStore, UpsertKnowledgeDocument};
use sha2::{Digest, Sha256};
use uuid::Uuid;

pub mod chunker;
pub mod embedder;
pub mod error;
pub mod qdrant;
pub mod sparse;
pub mod types;

pub use chunker::{chunk_pages, chunk_text, Chunk, PageInput};
pub use embedder::{embedder_from_env, Embedder, HttpEmbedder, LocalHashEmbedder};
pub use error::KnowledgeError;
pub use qdrant::{KnowledgeBackend, KnowledgePoint, PointPayload, QdrantBackend};
pub use sparse::{tokenize_sparse, SparseVector};
pub use types::{
    Citation, DocumentChunk, IngestRequest, IngestResult, SearchFilter, SearchHit, SourceSummary,
    SourceType,
};

const EMBED_BATCH_SIZE: usize = 64;
const DEFAULT_QDRANT_URL: &str = "http://127.0.0.1:6333";

/// High-level knowledge ingestion and retrieval service shared across tools and APIs.
#[derive(Clone)]
pub struct KnowledgeService {
    backend: Arc<dyn KnowledgeBackend>,
    embedder: Arc<dyn Embedder>,
    pg_store: Option<PgStore>,
}

impl KnowledgeService {
    /// Construct a service from `COUNCIL_QDRANT_URL`, `COUNCIL_QDRANT_API_KEY`,
    /// and `COUNCIL_EMBEDDING_*` environment variables.
    pub fn from_env(pg_store: Option<PgStore>) -> Self {
        let qdrant_url = std::env::var("COUNCIL_QDRANT_URL")
            .ok()
            .filter(|u| !u.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_QDRANT_URL.to_string());
        let api_key = std::env::var("COUNCIL_QDRANT_API_KEY")
            .ok()
            .filter(|k| !k.trim().is_empty());
        let backend = Arc::new(QdrantBackend::new(qdrant_url, api_key));
        let embedder = embedder_from_env();
        Self::new(backend, embedder, pg_store)
    }

    /// Construct a service with explicit backend, embedder, and optional Postgres store.
    pub fn new(
        backend: Arc<dyn KnowledgeBackend>,
        embedder: Arc<dyn Embedder>,
        pg_store: Option<PgStore>,
    ) -> Self {
        Self {
            backend,
            embedder,
            pg_store,
        }
    }

    /// Borrow the underlying embedder.
    pub fn embedder(&self) -> &dyn Embedder {
        self.embedder.as_ref()
    }

    /// Chunk, embed, and upsert a document into `req.collection` with auditable citations.
    ///
    /// Deduplicates unchanged content when [`PgStore`] is attached, and replaces
    /// prior chunks atomically per `doc_id` when content changes.
    pub async fn ingest(&self, req: IngestRequest) -> Result<IngestResult, KnowledgeError> {
        let collection = req.collection.trim().to_string();
        if collection.is_empty() {
            return Err(KnowledgeError::InvalidInput("collection must not be empty".into()));
        }
        if req.source_uri.trim().is_empty() {
            return Err(KnowledgeError::InvalidInput("source_uri must not be empty".into()));
        }

        let content_hash = sha256_hex(req.content.as_bytes());
        let doc_id = if let Some(ref pg) = self.pg_store {
            if let Some(existing) = pg
                .find_knowledge_document_by_uri(&collection, &req.source_uri)
                .await?
            {
                if existing.content_hash == content_hash {
                    return Ok(IngestResult {
                        doc_id: existing.id,
                        collection,
                        source_uri: req.source_uri,
                        chunk_count: existing.chunk_count.max(0) as usize,
                        skipped_unchanged: true,
                    });
                }
                existing.id
            } else {
                Uuid::new_v4()
            }
        } else {
            Uuid::new_v5(
                &Uuid::NAMESPACE_URL,
                format!("{collection}:{}", req.source_uri).as_bytes(),
            )
        };

        let chunks = chunk_text(&req.content, req.source_type);
        if chunks.is_empty() {
            return Err(KnowledgeError::InvalidInput(
                "content produced zero indexable chunks".into(),
            ));
        }

        self.backend
            .ensure_collection(&collection, self.embedder.dimensions())
            .await?;
        self.backend.delete_by_doc_id(&collection, doc_id).await?;

        let now = Utc::now();
        let mut points = Vec::with_capacity(chunks.len());
        for batch in chunks.chunks(EMBED_BATCH_SIZE) {
            let texts: Vec<String> = batch.iter().map(|c| c.text.clone()).collect();
            let vectors = self.embedder.embed_batch(&texts).await?;
            if vectors.len() != batch.len() {
                return Err(KnowledgeError::Embedder(format!(
                    "batch embedder returned {} vectors for {} chunks",
                    vectors.len(),
                    batch.len()
                )));
            }
            for (chunk, dense) in batch.iter().zip(vectors) {
                let point_id = Uuid::new_v5(
                    &Uuid::NAMESPACE_URL,
                    format!("{doc_id}:{}", chunk.chunk_index).as_bytes(),
                );
                let sparse = tokenize_sparse(&chunk.text);
                points.push(KnowledgePoint {
                    id: point_id,
                    dense,
                    sparse,
                    payload: PointPayload {
                        doc_id,
                        project_id: req.project_id,
                        session_id: req.session_id,
                        source_type: req.source_type,
                        source_uri: req.source_uri.clone(),
                        title: req.title.clone(),
                        chunk_index: chunk.chunk_index,
                        page: chunk.page,
                        line_start: chunk.line_start,
                        line_end: chunk.line_end,
                        section: chunk.section.clone(),
                        bbox: chunk.bbox,
                        text: chunk.text.clone(),
                        metadata: req.metadata.clone(),
                        ingested_by: req.ingested_by.clone(),
                        ingested_at: now,
                    },
                });
            }
        }

        let chunk_count = points.len();
        self.backend.upsert_points(&collection, points).await?;

        if let Some(ref pg) = self.pg_store {
            pg.upsert_knowledge_document(UpsertKnowledgeDocument {
                id: Some(doc_id),
                project_id: req.project_id,
                collection_name: collection.clone(),
                source_type: req.source_type.as_str().to_string(),
                source_uri: req.source_uri.clone(),
                title: req.title,
                content_hash,
                chunk_count: chunk_count as i32,
                metadata: req.metadata,
                ingested_by: req.ingested_by,
            })
            .await?;
        }

        Ok(IngestResult {
            doc_id,
            collection,
            source_uri: req.source_uri,
            chunk_count,
            skipped_unchanged: false,
        })
    }

    /// Search `collection` using hybrid dense + sparse BM25 RRF fusion.
    pub async fn search(
        &self,
        collection: &str,
        query: &str,
        filter: SearchFilter,
        limit: usize,
    ) -> Result<Vec<SearchHit>, KnowledgeError> {
        let q = query.trim();
        if q.is_empty() {
            return Err(KnowledgeError::InvalidInput("query must not be empty".into()));
        }
        let mut dense_batch = self.embedder.embed_batch(&[q.to_string()]).await?;
        let dense = dense_batch.pop().ok_or_else(|| {
            KnowledgeError::Embedder("embedder returned no vector for query".into())
        })?;
        let sparse = tokenize_sparse(q);
        self.backend
            .query_hybrid(collection, dense, sparse, &filter, limit)
            .await
    }

    /// Retrieve an ordered range of chunks (`[chunk_start, chunk_end]`) for `doc_id`.
    pub async fn get_document_chunks(
        &self,
        collection: &str,
        doc_id: Uuid,
        chunk_start: u32,
        chunk_end: u32,
    ) -> Result<Vec<DocumentChunk>, KnowledgeError> {
        self.backend
            .scroll_doc_chunks(collection, doc_id, chunk_start, chunk_end)
            .await
    }

    /// List indexed sources in `collection`, preferring Postgres metadata when available.
    pub async fn list_sources(
        &self,
        collection: &str,
        source_type: Option<SourceType>,
        limit: usize,
    ) -> Result<Vec<SourceSummary>, KnowledgeError> {
        if let Some(ref pg) = self.pg_store {
            let docs = pg
                .list_knowledge_documents(
                    collection,
                    source_type.map(|st| st.as_str()),
                    limit.clamp(1, 500) as i64,
                )
                .await?;
            return Ok(docs
                .into_iter()
                .map(|d| SourceSummary {
                    doc_id: d.id,
                    title: d.title,
                    source_uri: d.source_uri,
                    source_type: SourceType::parse(&d.source_type).unwrap_or(SourceType::Markdown),
                    chunk_count: d.chunk_count.max(0) as usize,
                    ingested_by: d.ingested_by,
                    ingested_at: d.updated_at,
                })
                .collect());
        }

        self.backend
            .scroll_sources(collection, source_type, limit)
            .await
    }

    /// Delete all chunks for `doc_id` from Qdrant and remove its Postgres record if present.
    pub async fn delete_document(
        &self,
        collection: &str,
        doc_id: Uuid,
    ) -> Result<(), KnowledgeError> {
        self.backend.delete_by_doc_id(collection, doc_id).await?;
        if let Some(ref pg) = self.pg_store {
            let _ = pg.delete_knowledge_document(doc_id).await?;
        }
        Ok(())
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}
