//! `council-knowledge` — shared vector knowledge base for Council agents.
//!
//! Coordinates chunking, dense embedding (`LocalHashEmbedder` or OpenAI-compatible
//! `/embeddings`), sparse BM25-TF tokenization, optional ColBERT multi-vector
//! encoding, Qdrant hybrid RRF + `MaxSim` storage, and optional PostgreSQL
//! document metadata deduplication.

use std::path::Path;
use std::sync::Arc;

use chrono::Utc;
use council_store::{PgStore, UpsertKnowledgeDocument};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

pub mod chunker;
pub mod embedder;
pub mod error;
pub mod html;
pub mod multimodal;
pub mod qdrant;
pub mod sparse;
pub mod types;

pub use chunker::{chunk_pages, chunk_text, Chunk, PageInput};
pub use embedder::{embedder_from_env, Embedder, HttpEmbedder, LocalHashEmbedder};
pub use error::KnowledgeError;
pub use html::html_to_markdown;
pub use multimodal::{IngestSidecarClient, ParsedDocument};
pub use qdrant::{KnowledgeBackend, KnowledgePoint, PointPayload, QdrantBackend};
pub use sparse::{tokenize_sparse, SparseVector};
pub use types::{
    Citation, DocumentChunk, IngestRequest, IngestResult, SearchFilter, SearchHit, SourceSummary,
    SourceType,
};

const EMBED_BATCH_SIZE: usize = 64;
const DEFAULT_QDRANT_URL: &str = "http://127.0.0.1:6333";

/// Request to index pre-split structured pages (e.g., from Docling PDF parsing).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IngestPagesRequest {
    pub collection: String,
    #[serde(default)]
    pub project_id: Option<Uuid>,
    #[serde(default)]
    pub session_id: Option<Uuid>,
    pub source_type: SourceType,
    pub source_uri: String,
    pub title: String,
    pub pages: Vec<PageInput>,
    #[serde(default)]
    pub metadata: serde_json::Value,
    pub ingested_by: String,
}

/// Request to ingest an uploaded file (Markdown, code, HTML, or PDF/office/image via sidecar).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IngestFileRequest {
    pub collection: String,
    #[serde(default)]
    pub project_id: Option<Uuid>,
    #[serde(default)]
    pub session_id: Option<Uuid>,
    pub filename: String,
    #[serde(default)]
    pub content_type: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub source_uri: Option<String>,
    pub bytes: Vec<u8>,
    #[serde(default)]
    pub metadata: serde_json::Value,
    pub ingested_by: String,
}

/// High-level knowledge ingestion and retrieval service shared across tools and APIs.
#[derive(Clone)]
pub struct KnowledgeService {
    backend: Arc<dyn KnowledgeBackend>,
    embedder: Arc<dyn Embedder>,
    pg_store: Option<PgStore>,
    sidecar: Option<IngestSidecarClient>,
}

impl KnowledgeService {
    /// Construct a service from `COUNCIL_QDRANT_URL`, `COUNCIL_QDRANT_API_KEY`,
    /// `COUNCIL_EMBEDDING_*`, and optional `COUNCIL_INGEST_URL` environment variables.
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
        let sidecar = IngestSidecarClient::from_env();
        Self {
            backend,
            embedder,
            pg_store,
            sidecar,
        }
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
            sidecar: None,
        }
    }

    /// Attach an optional multimodal/ColBERT ingestion sidecar client.
    pub fn with_sidecar(mut self, sidecar: IngestSidecarClient) -> Self {
        self.sidecar = Some(sidecar);
        self
    }

    /// Borrow the underlying embedder.
    pub fn embedder(&self) -> &dyn Embedder {
        self.embedder.as_ref()
    }

    /// Chunk, embed, and upsert a document into `req.collection` with auditable citations.
    pub async fn ingest(&self, req: IngestRequest) -> Result<IngestResult, KnowledgeError> {
        let content_hash = sha256_hex(req.content.as_bytes());
        let chunks = chunk_text(&req.content, req.source_type);
        let meta = ChunkIngestMeta {
            collection: req.collection,
            project_id: req.project_id,
            session_id: req.session_id,
            source_type: req.source_type,
            source_uri: req.source_uri,
            title: req.title,
            metadata: req.metadata,
            ingested_by: req.ingested_by,
        };
        self.ingest_chunks(meta, chunks, content_hash).await
    }

    /// Chunk, embed, and upsert pre-split pages (preserving `page` and `bbox` citations).
    pub async fn ingest_pages(
        &self,
        req: IngestPagesRequest,
    ) -> Result<IngestResult, KnowledgeError> {
        let mut hasher = Sha256::new();
        for p in &req.pages {
            hasher.update(p.page.to_le_bytes());
            hasher.update(b":");
            hasher.update(p.text.as_bytes());
            hasher.update(b"\n");
        }
        let content_hash = bytes_to_hex(&hasher.finalize());
        let chunks = chunk_pages(&req.pages);
        let meta = ChunkIngestMeta {
            collection: req.collection,
            project_id: req.project_id,
            session_id: req.session_id,
            source_type: req.source_type,
            source_uri: req.source_uri,
            title: req.title,
            metadata: req.metadata,
            ingested_by: req.ingested_by,
        };
        self.ingest_chunks(meta, chunks, content_hash).await
    }

    /// Detect file format, extract text/pages (using the multimodal sidecar for PDFs/office/images),
    /// and index into Qdrant + Postgres.
    pub async fn ingest_file(
        &self,
        req: IngestFileRequest,
    ) -> Result<IngestResult, KnowledgeError> {
        let filename = req.filename.trim();
        if filename.is_empty() {
            return Err(KnowledgeError::InvalidInput(
                "filename must not be empty".into(),
            ));
        }

        let ext = Path::new(filename)
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();
        let content_type = req
            .content_type
            .as_deref()
            .unwrap_or("application/octet-stream")
            .trim()
            .to_ascii_lowercase();

        let source_uri = req
            .source_uri
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("upload://{filename}"));
        let title_override = req.title.filter(|t| !t.trim().is_empty());

        if is_rich_binary(&ext, &content_type) {
            let sidecar = self.sidecar.as_ref().ok_or_else(|| {
                KnowledgeError::InvalidInput(
                    "rich/binary document ingestion requires COUNCIL_INGEST_URL \
                     (run: docker compose --profile multimodal up -d ingest)"
                        .into(),
                )
            })?;
            let parsed = sidecar
                .parse_document(filename, &content_type, req.bytes)
                .await?;
            let title = title_override
                .or_else(|| (!parsed.title.trim().is_empty()).then_some(parsed.title))
                .unwrap_or_else(|| filename.to_string());

            if !parsed.pages.is_empty() {
                return self
                    .ingest_pages(IngestPagesRequest {
                        collection: req.collection,
                        project_id: req.project_id,
                        session_id: req.session_id,
                        source_type: SourceType::Pdf,
                        source_uri,
                        title,
                        pages: parsed.pages,
                        metadata: req.metadata,
                        ingested_by: req.ingested_by,
                    })
                    .await;
            }
            return self
                .ingest(IngestRequest {
                    collection: req.collection,
                    project_id: req.project_id,
                    session_id: req.session_id,
                    source_type: SourceType::Pdf,
                    source_uri,
                    title,
                    content: parsed.markdown,
                    metadata: req.metadata,
                    ingested_by: req.ingested_by,
                })
                .await;
        }

        let raw_text = String::from_utf8(req.bytes).map_err(|_| {
            KnowledgeError::InvalidInput(format!(
                "file '{filename}' is not valid UTF-8 text; binary files require a supported \
                 document extension (.pdf, .docx, .pptx, .png, .jpg) and COUNCIL_INGEST_URL"
            ))
        })?;

        if ext == "html" || ext == "htm" || content_type.starts_with("text/html") {
            let (html_title, markdown) = html_to_markdown(&raw_text);
            let title = title_override
                .or(html_title)
                .unwrap_or_else(|| filename.to_string());
            return self
                .ingest(IngestRequest {
                    collection: req.collection,
                    project_id: req.project_id,
                    session_id: req.session_id,
                    source_type: SourceType::Web,
                    source_uri,
                    title,
                    content: markdown,
                    metadata: req.metadata,
                    ingested_by: req.ingested_by,
                })
                .await;
        }

        let source_type = if is_code_extension(&ext) {
            SourceType::Code
        } else {
            SourceType::Markdown
        };
        let title = title_override.unwrap_or_else(|| filename.to_string());
        self.ingest(IngestRequest {
            collection: req.collection,
            project_id: req.project_id,
            session_id: req.session_id,
            source_type,
            source_uri,
            title,
            content: raw_text,
            metadata: req.metadata,
            ingested_by: req.ingested_by,
        })
        .await
    }

    async fn ingest_chunks(
        &self,
        meta: ChunkIngestMeta,
        chunks: Vec<Chunk>,
        content_hash: String,
    ) -> Result<IngestResult, KnowledgeError> {
        let collection = meta.collection.trim().to_string();
        if collection.is_empty() {
            return Err(KnowledgeError::InvalidInput(
                "collection must not be empty".into(),
            ));
        }
        if meta.source_uri.trim().is_empty() {
            return Err(KnowledgeError::InvalidInput(
                "source_uri must not be empty".into(),
            ));
        }

        let doc_id = if let Some(ref pg) = self.pg_store {
            if let Some(existing) = pg
                .find_knowledge_document_by_uri(&collection, &meta.source_uri)
                .await?
            {
                if existing.content_hash == content_hash {
                    return Ok(IngestResult {
                        doc_id: existing.id,
                        collection,
                        source_uri: meta.source_uri,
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
                format!("{collection}:{}", meta.source_uri).as_bytes(),
            )
        };

        if chunks.is_empty() {
            return Err(KnowledgeError::InvalidInput(
                "content produced zero indexable chunks".into(),
            ));
        }

        let multivector_dim = self.sidecar.as_ref().map(|s| s.multivector_dim());
        self.backend
            .ensure_collection(&collection, self.embedder.dimensions(), multivector_dim)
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
            let multivectors: Option<Vec<Vec<Vec<f32>>>> = match &self.sidecar {
                Some(sidecar) => Some(sidecar.encode_multivector(&texts).await?),
                None => None,
            };

            for (idx, (chunk, dense)) in batch.iter().zip(vectors).enumerate() {
                let point_id = Uuid::new_v5(
                    &Uuid::NAMESPACE_URL,
                    format!("{doc_id}:{}", chunk.chunk_index).as_bytes(),
                );
                let sparse = tokenize_sparse(&chunk.text);
                let multivector = multivectors.as_ref().and_then(|mvs| mvs.get(idx).cloned());
                points.push(KnowledgePoint {
                    id: point_id,
                    dense,
                    sparse,
                    multivector,
                    payload: PointPayload {
                        doc_id,
                        project_id: meta.project_id,
                        session_id: meta.session_id,
                        source_type: meta.source_type,
                        source_uri: meta.source_uri.clone(),
                        title: meta.title.clone(),
                        chunk_index: chunk.chunk_index,
                        page: chunk.page,
                        line_start: chunk.line_start,
                        line_end: chunk.line_end,
                        section: chunk.section.clone(),
                        bbox: chunk.bbox,
                        text: chunk.text.clone(),
                        metadata: meta.metadata.clone(),
                        ingested_by: meta.ingested_by.clone(),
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
                project_id: meta.project_id,
                collection_name: collection.clone(),
                source_type: meta.source_type.as_str().to_string(),
                source_uri: meta.source_uri.clone(),
                title: meta.title,
                content_hash,
                chunk_count: chunk_count as i32,
                metadata: meta.metadata,
                ingested_by: meta.ingested_by,
            })
            .await?;
        }

        Ok(IngestResult {
            doc_id,
            collection,
            source_uri: meta.source_uri,
            chunk_count,
            skipped_unchanged: false,
        })
    }

    /// Search `collection` using hybrid dense + sparse BM25 RRF fusion (plus stage-2
    /// `MaxSim` rerank when the multimodal sidecar is configured).
    pub async fn search(
        &self,
        collection: &str,
        query: &str,
        filter: SearchFilter,
        limit: usize,
    ) -> Result<Vec<SearchHit>, KnowledgeError> {
        let q = query.trim();
        if q.is_empty() {
            return Err(KnowledgeError::InvalidInput(
                "query must not be empty".into(),
            ));
        }
        let mut dense_batch = self.embedder.embed_batch(&[q.to_string()]).await?;
        let dense = dense_batch.pop().ok_or_else(|| {
            KnowledgeError::Embedder("embedder returned no vector for query".into())
        })?;
        let sparse = tokenize_sparse(q);
        let query_multivector = match &self.sidecar {
            Some(sidecar) => sidecar.encode_multivector(&[q.to_string()]).await?.pop(),
            None => None,
        };
        self.backend
            .query_hybrid(collection, dense, sparse, query_multivector, &filter, limit)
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

struct ChunkIngestMeta {
    collection: String,
    project_id: Option<Uuid>,
    session_id: Option<Uuid>,
    source_type: SourceType,
    source_uri: String,
    title: String,
    metadata: serde_json::Value,
    ingested_by: String,
}

fn is_rich_binary(ext: &str, content_type: &str) -> bool {
    matches!(
        ext,
        "pdf" | "docx" | "pptx" | "png" | "jpg" | "jpeg" | "webp"
    ) || content_type.starts_with("application/pdf")
        || content_type.starts_with("image/")
}

fn is_code_extension(ext: &str) -> bool {
    matches!(
        ext,
        "rs" | "ts"
            | "tsx"
            | "js"
            | "jsx"
            | "svelte"
            | "py"
            | "go"
            | "sql"
            | "toml"
            | "json"
            | "yaml"
            | "yml"
            | "css"
            | "sh"
    )
}

fn sha256_hex(bytes: &[u8]) -> String {
    bytes_to_hex(&Sha256::digest(bytes))
}

fn bytes_to_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn ingest_file_rejects_pdf_without_sidecar_and_parses_html() {
        let qdrant = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/collections/col_file"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&qdrant)
            .await;
        Mock::given(method("PUT"))
            .and(path("/collections/col_file"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "result": true })),
            )
            .mount(&qdrant)
            .await;
        Mock::given(method("PUT"))
            .and(path("/collections/col_file/index"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "result": true })),
            )
            .mount(&qdrant)
            .await;
        Mock::given(method("POST"))
            .and(path("/collections/col_file/points/delete"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "result": {} })),
            )
            .mount(&qdrant)
            .await;
        Mock::given(method("PUT"))
            .and(path("/collections/col_file/points"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "result": {} })),
            )
            .expect(1)
            .mount(&qdrant)
            .await;

        let service = KnowledgeService::new(
            Arc::new(QdrantBackend::new(qdrant.uri(), None)),
            Arc::new(LocalHashEmbedder::default()),
            None,
        );

        let pdf_err = service
            .ingest_file(IngestFileRequest {
                collection: "col_file".into(),
                project_id: None,
                session_id: None,
                filename: "deck.pdf".into(),
                content_type: Some("application/pdf".into()),
                title: None,
                source_uri: None,
                bytes: b"%PDF-1.4".to_vec(),
                metadata: serde_json::json!({}),
                ingested_by: "user".into(),
            })
            .await
            .unwrap_err();
        assert!(
            matches!(pdf_err, KnowledgeError::InvalidInput(msg) if msg.contains("COUNCIL_INGEST_URL"))
        );

        let res = service
            .ingest_file(IngestFileRequest {
                collection: "col_file".into(),
                project_id: None,
                session_id: None,
                filename: "pricing.html".into(),
                content_type: Some("text/html".into()),
                title: None,
                source_uri: None,
                bytes: b"<html><head><title>Pricing</title></head><body><h1>Pro</h1><p>$29/mo</p></body></html>".to_vec(),
                metadata: serde_json::json!({}),
                ingested_by: "user".into(),
            })
            .await
            .expect("html ingest_file");
        assert_eq!(res.source_uri, "upload://pricing.html");
        assert_eq!(res.chunk_count, 1);
    }
}
