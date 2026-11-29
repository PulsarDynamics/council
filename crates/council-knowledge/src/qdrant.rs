//! Qdrant REST client implementing [`KnowledgeBackend`] with hybrid dense +
//! sparse BM25 RRF retrieval and auditable citation payloads.

use std::collections::HashMap;
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use reqwest::{Client, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tracing::debug;
use uuid::Uuid;

use crate::error::KnowledgeError;
use crate::sparse::SparseVector;
use crate::types::{Citation, DocumentChunk, SearchFilter, SearchHit, SourceSummary, SourceType};

const USER_AGENT: &str = concat!("council-knowledge/", env!("CARGO_PKG_VERSION"));
const SCROLL_PAGE_SIZE: usize = 100;
const SCROLL_MAX_PAGES: usize = 50;

/// Point ready for upsert into a [`KnowledgeBackend`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KnowledgePoint {
    pub id: Uuid,
    pub dense: Vec<f32>,
    pub sparse: SparseVector,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub multivector: Option<Vec<Vec<f32>>>,
    pub payload: PointPayload,
}

/// Auditable payload stored alongside each Qdrant point.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PointPayload {
    pub doc_id: Uuid,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<Uuid>,
    pub source_type: SourceType,
    pub source_uri: String,
    pub title: String,
    pub chunk_index: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub page: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line_start: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line_end: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub section: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bbox: Option<[f32; 4]>,
    pub text: String,
    #[serde(default)]
    pub metadata: Value,
    pub ingested_by: String,
    pub ingested_at: DateTime<Utc>,
}

impl PointPayload {
    fn to_citation(&self) -> Citation {
        Citation {
            doc_id: self.doc_id,
            source_type: self.source_type,
            source_uri: self.source_uri.clone(),
            title: self.title.clone(),
            chunk_index: self.chunk_index,
            page: self.page,
            line_start: self.line_start,
            line_end: self.line_end,
            section: self.section.clone(),
            bbox: self.bbox,
        }
    }

    fn to_document_chunk(&self) -> DocumentChunk {
        DocumentChunk {
            chunk_index: self.chunk_index,
            text: self.text.clone(),
            page: self.page,
            line_start: self.line_start,
            line_end: self.line_end,
            section: self.section.clone(),
            bbox: self.bbox,
        }
    }
}

/// Pluggable vector knowledge store backend.
#[async_trait]
pub trait KnowledgeBackend: Send + Sync {
    /// Ensure `collection` exists with matching dense dimensions, sparse IDF config,
    /// and optional `"colbert"` multi-vector (`MaxSim` + binary quantization) schema.
    async fn ensure_collection(
        &self,
        collection: &str,
        dense_dim: usize,
        multivector_dim: Option<usize>,
    ) -> Result<(), KnowledgeError>;

    /// Upsert a batch of points into `collection`.
    async fn upsert_points(
        &self,
        collection: &str,
        points: Vec<KnowledgePoint>,
    ) -> Result<(), KnowledgeError>;

    /// Delete all points belonging to `doc_id`.
    async fn delete_by_doc_id(&self, collection: &str, doc_id: Uuid) -> Result<(), KnowledgeError>;

    /// Run a hybrid dense + sparse RRF query (plus optional stage-2 `"colbert"` `MaxSim` rerank).
    async fn query_hybrid(
        &self,
        collection: &str,
        dense: Vec<f32>,
        sparse: SparseVector,
        query_multivector: Option<Vec<Vec<f32>>>,
        filter: &SearchFilter,
        limit: usize,
    ) -> Result<Vec<SearchHit>, KnowledgeError>;

    /// Fetch ordered chunks `[chunk_start, chunk_end]` for `doc_id`.
    async fn scroll_doc_chunks(
        &self,
        collection: &str,
        doc_id: Uuid,
        chunk_start: u32,
        chunk_end: u32,
    ) -> Result<Vec<DocumentChunk>, KnowledgeError>;

    /// List distinct sources stored in `collection` (fallback when Postgres is absent).
    async fn scroll_sources(
        &self,
        collection: &str,
        source_type: Option<SourceType>,
        limit: usize,
    ) -> Result<Vec<SourceSummary>, KnowledgeError>;
}

/// Qdrant REST API implementation of [`KnowledgeBackend`].
#[derive(Debug, Clone)]
pub struct QdrantBackend {
    base_url: String,
    api_key: Option<String>,
    http: Client,
}

impl QdrantBackend {
    /// Create a Qdrant REST backend pointing at `base_url`.
    pub fn new(base_url: impl Into<String>, api_key: Option<String>) -> Self {
        let base_url = base_url.into().trim_end_matches('/').to_string();
        let http = Client::builder()
            .user_agent(USER_AGENT)
            .timeout(Duration::from_secs(30))
            .build()
            .expect("reqwest client");
        Self {
            base_url,
            api_key: api_key.filter(|k| !k.trim().is_empty()),
            http,
        }
    }

    /// Delete an entire collection (primarily used by integration test cleanup).
    pub async fn delete_collection(&self, collection: &str) -> Result<(), KnowledgeError> {
        let url = format!("{}/collections/{collection}", self.base_url);
        let resp = self.with_auth(self.http.delete(&url)).send().await?;
        if resp.status() == StatusCode::NOT_FOUND || resp.status().is_success() {
            return Ok(());
        }
        Err(qdrant_err("DELETE", &url, resp).await)
    }

    /// Check whether Qdrant reports ready.
    pub async fn ready(&self) -> bool {
        let url = format!("{}/readyz", self.base_url);
        match self.with_auth(self.http.get(&url)).send().await {
            Ok(resp) => resp.status().is_success(),
            Err(_) => false,
        }
    }

    fn with_auth(&self, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match &self.api_key {
            Some(key) => req.header("api-key", key),
            None => req,
        }
    }

    async fn create_payload_indexes(&self, collection: &str) {
        let url = format!("{}/collections/{collection}/index?wait=true", self.base_url);
        for field in ["doc_id", "source_type", "ingested_by", "source_uri"] {
            let body = json!({
                "field_name": field,
                "field_schema": "keyword"
            });
            let _ = self.with_auth(self.http.put(&url)).json(&body).send().await;
        }
    }

    async fn scroll_filtered(
        &self,
        collection: &str,
        filter: Option<Value>,
        max_points: usize,
    ) -> Result<Vec<PointPayload>, KnowledgeError> {
        let url = format!("{}/collections/{collection}/points/scroll", self.base_url);
        let mut out = Vec::new();
        let mut offset: Option<Value> = None;

        for _ in 0..SCROLL_MAX_PAGES {
            let mut body = json!({
                "limit": SCROLL_PAGE_SIZE,
                "with_payload": true,
                "with_vector": false,
            });
            if let Some(ref f) = filter {
                body["filter"] = f.clone();
            }
            if let Some(ref off) = offset {
                body["offset"] = off.clone();
            }

            let resp = self
                .with_auth(self.http.post(&url))
                .json(&body)
                .send()
                .await?;
            if resp.status() == StatusCode::NOT_FOUND {
                return Ok(Vec::new());
            }
            if !resp.status().is_success() {
                return Err(qdrant_err("POST", &url, resp).await);
            }

            let parsed: ScrollResponse = resp.json().await?;
            for pt in parsed.result.points {
                if let Some(payload_val) = pt.payload {
                    if let Ok(payload) = serde_json::from_value::<PointPayload>(payload_val) {
                        out.push(payload);
                        if out.len() >= max_points {
                            return Ok(out);
                        }
                    }
                }
            }

            match parsed.result.next_page_offset {
                Some(next) if !next.is_null() => offset = Some(next),
                _ => break,
            }
        }

        Ok(out)
    }
}

#[async_trait]
impl KnowledgeBackend for QdrantBackend {
    async fn ensure_collection(
        &self,
        collection: &str,
        dense_dim: usize,
        multivector_dim: Option<usize>,
    ) -> Result<(), KnowledgeError> {
        let url = format!("{}/collections/{collection}", self.base_url);
        let resp = self.with_auth(self.http.get(&url)).send().await?;
        if resp.status().is_success() {
            let info: Value = resp.json().await?;
            if let Some(existing_dim) = info
                .pointer("/result/config/params/vectors/dense/size")
                .and_then(|v| v.as_u64())
            {
                if existing_dim as usize != dense_dim {
                    return Err(KnowledgeError::DimensionMismatch {
                        collection: collection.to_string(),
                        expected: dense_dim,
                        actual: existing_dim as usize,
                    });
                }
            }
            return Ok(());
        }
        if resp.status() != StatusCode::NOT_FOUND {
            return Err(qdrant_err("GET", &url, resp).await);
        }

        let mut vectors = serde_json::Map::new();
        vectors.insert(
            "dense".into(),
            json!({
                "size": dense_dim,
                "distance": "Cosine"
            }),
        );
        if let Some(mv_dim) = multivector_dim {
            vectors.insert(
                "colbert".into(),
                json!({
                    "size": mv_dim,
                    "distance": "Cosine",
                    "multivector_config": { "comparator": "max_sim" },
                    "hnsw_config": { "m": 0 },
                    "quantization_config": { "binary": { "always_ram": true } }
                }),
            );
        }

        let body = json!({
            "vectors": Value::Object(vectors),
            "sparse_vectors": {
                "sparse": {
                    "modifier": "idf"
                }
            }
        });

        let create_resp = self
            .with_auth(self.http.put(&url))
            .json(&body)
            .send()
            .await?;
        if !create_resp.status().is_success() {
            return Err(qdrant_err("PUT", &url, create_resp).await);
        }
        debug!(
            collection,
            dense_dim,
            ?multivector_dim,
            "created Qdrant hybrid collection"
        );
        self.create_payload_indexes(collection).await;
        Ok(())
    }

    async fn upsert_points(
        &self,
        collection: &str,
        points: Vec<KnowledgePoint>,
    ) -> Result<(), KnowledgeError> {
        if points.is_empty() {
            return Ok(());
        }
        let url = format!(
            "{}/collections/{collection}/points?wait=true",
            self.base_url
        );
        let serialized: Vec<Value> = points
            .into_iter()
            .map(|p| {
                let mut vector = serde_json::Map::new();
                vector.insert("dense".into(), json!(p.dense));
                if !p.sparse.indices.is_empty() {
                    vector.insert(
                        "sparse".into(),
                        json!({
                            "indices": p.sparse.indices,
                            "values": p.sparse.values,
                        }),
                    );
                }
                if let Some(mv) = p.multivector {
                    if !mv.is_empty() {
                        vector.insert("colbert".into(), json!(mv));
                    }
                }
                json!({
                    "id": p.id,
                    "vector": Value::Object(vector),
                    "payload": p.payload,
                })
            })
            .collect();

        let resp = self
            .with_auth(self.http.put(&url))
            .json(&json!({ "points": serialized }))
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(qdrant_err("PUT", &url, resp).await);
        }
        Ok(())
    }

    async fn delete_by_doc_id(&self, collection: &str, doc_id: Uuid) -> Result<(), KnowledgeError> {
        let url = format!(
            "{}/collections/{collection}/points/delete?wait=true",
            self.base_url
        );
        let body = json!({
            "filter": {
                "must": [
                    { "key": "doc_id", "match": { "value": doc_id.to_string() } }
                ]
            }
        });
        let resp = self
            .with_auth(self.http.post(&url))
            .json(&body)
            .send()
            .await?;
        if resp.status() == StatusCode::NOT_FOUND {
            return Ok(());
        }
        if !resp.status().is_success() {
            return Err(qdrant_err("POST", &url, resp).await);
        }
        Ok(())
    }

    async fn query_hybrid(
        &self,
        collection: &str,
        dense: Vec<f32>,
        sparse: SparseVector,
        query_multivector: Option<Vec<Vec<f32>>>,
        filter: &SearchFilter,
        limit: usize,
    ) -> Result<Vec<SearchHit>, KnowledgeError> {
        let limit = limit.clamp(1, 100);
        let prefetch_limit = (limit * 4).max(20);
        let filter_json = build_filter(filter);

        let build_dense_prefetch = |lim: usize| {
            let mut obj = json!({
                "query": dense.clone(),
                "using": "dense",
                "limit": lim,
            });
            if let Some(ref f) = filter_json {
                obj["filter"] = f.clone();
            }
            obj
        };

        let build_sparse_prefetch = |lim: usize| {
            let mut obj = json!({
                "query": {
                    "indices": sparse.indices.clone(),
                    "values": sparse.values.clone(),
                },
                "using": "sparse",
                "limit": lim,
            });
            if let Some(ref f) = filter_json {
                obj["filter"] = f.clone();
            }
            obj
        };

        let body = match query_multivector.filter(|mv| !mv.is_empty()) {
            Some(mv) => {
                let rerank_limit = (limit * 3).max(20);
                let inner_stage = if sparse.indices.is_empty() {
                    build_dense_prefetch(rerank_limit)
                } else {
                    json!({
                        "prefetch": [
                            build_dense_prefetch(prefetch_limit),
                            build_sparse_prefetch(prefetch_limit),
                        ],
                        "query": { "fusion": "rrf" },
                        "limit": rerank_limit,
                    })
                };
                json!({
                    "prefetch": [inner_stage],
                    "query": mv,
                    "using": "colbert",
                    "limit": limit,
                    "with_payload": true,
                })
            }
            None => {
                if sparse.indices.is_empty() {
                    let mut obj = json!({
                        "query": dense,
                        "using": "dense",
                        "limit": limit,
                        "with_payload": true,
                    });
                    if let Some(f) = filter_json {
                        obj["filter"] = f;
                    }
                    obj
                } else {
                    json!({
                        "prefetch": [
                            build_dense_prefetch(prefetch_limit),
                            build_sparse_prefetch(prefetch_limit),
                        ],
                        "query": { "fusion": "rrf" },
                        "limit": limit,
                        "with_payload": true,
                    })
                }
            }
        };

        let url = format!("{}/collections/{collection}/points/query", self.base_url);
        let resp = self
            .with_auth(self.http.post(&url))
            .json(&body)
            .send()
            .await?;
        if resp.status() == StatusCode::NOT_FOUND {
            return Ok(Vec::new());
        }
        if !resp.status().is_success() {
            return Err(qdrant_err("POST", &url, resp).await);
        }

        let parsed: QueryResponse = resp.json().await?;
        let mut hits = Vec::with_capacity(parsed.result.points.len());
        for pt in parsed.result.points {
            let Some(payload_val) = pt.payload else {
                continue;
            };
            let payload: PointPayload = serde_json::from_value(payload_val)?;
            let citation = payload.to_citation();
            hits.push(SearchHit {
                score: pt.score,
                text: payload.text,
                citation,
                ingested_by: payload.ingested_by,
                ingested_at: payload.ingested_at,
            });
        }
        Ok(hits)
    }

    async fn scroll_doc_chunks(
        &self,
        collection: &str,
        doc_id: Uuid,
        chunk_start: u32,
        chunk_end: u32,
    ) -> Result<Vec<DocumentChunk>, KnowledgeError> {
        let filter = json!({
            "must": [
                { "key": "doc_id", "match": { "value": doc_id.to_string() } }
            ]
        });
        let payloads = self
            .scroll_filtered(collection, Some(filter), 2_000)
            .await?;

        let mut chunks: Vec<DocumentChunk> = payloads
            .into_iter()
            .filter(|p| p.chunk_index >= chunk_start && p.chunk_index <= chunk_end)
            .map(|p| p.to_document_chunk())
            .collect();
        chunks.sort_by_key(|c| c.chunk_index);
        Ok(chunks)
    }

    async fn scroll_sources(
        &self,
        collection: &str,
        source_type: Option<SourceType>,
        limit: usize,
    ) -> Result<Vec<SourceSummary>, KnowledgeError> {
        let filter = source_type.map(|st| {
            json!({
                "must": [
                    { "key": "source_type", "match": { "value": st.as_str() } }
                ]
            })
        });
        let payloads = self.scroll_filtered(collection, filter, 5_000).await?;

        let mut by_doc: HashMap<Uuid, SourceSummary> = HashMap::new();
        for p in payloads {
            by_doc
                .entry(p.doc_id)
                .and_modify(|s| s.chunk_count += 1)
                .or_insert_with(|| SourceSummary {
                    doc_id: p.doc_id,
                    title: p.title,
                    source_uri: p.source_uri,
                    source_type: p.source_type,
                    chunk_count: 1,
                    ingested_by: p.ingested_by,
                    ingested_at: p.ingested_at,
                });
        }

        let mut list: Vec<SourceSummary> = by_doc.into_values().collect();
        list.sort_by_key(|b| std::cmp::Reverse(b.ingested_at));
        list.truncate(limit.clamp(1, 500));
        Ok(list)
    }
}

fn build_filter(filter: &SearchFilter) -> Option<Value> {
    let mut must = Vec::new();
    if let Some(st) = filter.source_type {
        must.push(json!({ "key": "source_type", "match": { "value": st.as_str() } }));
    }
    if let Some(doc_id) = filter.doc_id {
        must.push(json!({ "key": "doc_id", "match": { "value": doc_id.to_string() } }));
    }
    if let Some(ref agent) = filter.ingested_by {
        if !agent.trim().is_empty() {
            must.push(json!({ "key": "ingested_by", "match": { "value": agent } }));
        }
    }
    if must.is_empty() {
        None
    } else {
        Some(json!({ "must": must }))
    }
}

async fn qdrant_err(method: &str, url: &str, resp: reqwest::Response) -> KnowledgeError {
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    KnowledgeError::Qdrant(format!("{method} {url} failed with {status}: {text}"))
}

#[derive(Debug, Deserialize)]
struct QueryResponse {
    result: QueryResult,
}

#[derive(Debug, Deserialize)]
struct QueryResult {
    points: Vec<ScoredPoint>,
}

#[derive(Debug, Deserialize)]
struct ScoredPoint {
    score: f32,
    payload: Option<Value>,
}

#[derive(Debug, Deserialize)]
struct ScrollResponse {
    result: ScrollResult,
}

#[derive(Debug, Deserialize)]
struct ScrollResult {
    points: Vec<ScrollPoint>,
    #[serde(default)]
    next_page_offset: Option<Value>,
}

#[derive(Debug, Deserialize)]
struct ScrollPoint {
    payload: Option<Value>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{body_partial_json, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn ensure_collection_creates_hybrid_schema_and_checks_dim() {
        let server = MockServer::start().await;

        // First call: 404 -> PUT create + 4 index PUTs.
        Mock::given(method("GET"))
            .and(path("/collections/col_1"))
            .respond_with(ResponseTemplate::new(404))
            .up_to_n_times(1)
            .mount(&server)
            .await;

        Mock::given(method("PUT"))
            .and(path("/collections/col_1"))
            .and(body_partial_json(json!({
                "vectors": { "dense": { "size": 384, "distance": "Cosine" } },
                "sparse_vectors": { "sparse": { "modifier": "idf" } }
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "result": true })))
            .expect(1)
            .mount(&server)
            .await;

        Mock::given(method("PUT"))
            .and(path("/collections/col_1/index"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "result": true })))
            .mount(&server)
            .await;

        let backend = QdrantBackend::new(server.uri(), None);
        backend
            .ensure_collection("col_1", 384, None)
            .await
            .expect("create");

        // Second call: GET returns mismatched dimension 768 -> DimensionMismatch.
        Mock::given(method("GET"))
            .and(path("/collections/col_1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "result": {
                    "config": { "params": { "vectors": { "dense": { "size": 768 } } } }
                }
            })))
            .mount(&server)
            .await;

        let err = backend
            .ensure_collection("col_1", 384, None)
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            KnowledgeError::DimensionMismatch {
                expected: 384,
                actual: 768,
                ..
            }
        ));
    }

    #[tokio::test]
    async fn upsert_and_query_hybrid_uses_rrf_and_parses_citation() {
        let server = MockServer::start().await;
        let doc_id = Uuid::new_v4();

        Mock::given(method("PUT"))
            .and(path("/collections/col_2/points"))
            .and(query_param("wait", "true"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "result": {} })))
            .expect(1)
            .mount(&server)
            .await;

        Mock::given(method("POST"))
            .and(path("/collections/col_2/points/query"))
            .and(body_partial_json(json!({
                "query": { "fusion": "rrf" },
                "with_payload": true
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "result": {
                    "points": [{
                        "id": Uuid::new_v4(),
                        "score": 0.87,
                        "payload": {
                            "doc_id": doc_id,
                            "source_type": "markdown",
                            "source_uri": "docs/SPEC.md",
                            "title": "Spec",
                            "chunk_index": 0,
                            "line_start": 10,
                            "line_end": 22,
                            "section": "# Architecture",
                            "text": "Hybrid retrieval combines dense and sparse RRF.",
                            "metadata": {},
                            "ingested_by": "planner",
                            "ingested_at": Utc::now()
                        }
                    }]
                }
            })))
            .expect(1)
            .mount(&server)
            .await;

        let backend = QdrantBackend::new(server.uri(), None);
        backend
            .upsert_points(
                "col_2",
                vec![KnowledgePoint {
                    id: Uuid::new_v4(),
                    dense: vec![1.0, 0.0],
                    sparse: SparseVector {
                        indices: vec![42],
                        values: vec![1.0],
                    },
                    multivector: None,
                    payload: PointPayload {
                        doc_id,
                        project_id: None,
                        session_id: None,
                        source_type: SourceType::Markdown,
                        source_uri: "docs/SPEC.md".into(),
                        title: "Spec".into(),
                        chunk_index: 0,
                        page: None,
                        line_start: Some(10),
                        line_end: Some(22),
                        section: Some("# Architecture".into()),
                        bbox: None,
                        text: "Hybrid retrieval combines dense and sparse RRF.".into(),
                        metadata: json!({}),
                        ingested_by: "planner".into(),
                        ingested_at: Utc::now(),
                    },
                }],
            )
            .await
            .expect("upsert");

        let hits = backend
            .query_hybrid(
                "col_2",
                vec![1.0, 0.0],
                SparseVector {
                    indices: vec![42],
                    values: vec![1.0],
                },
                None,
                &SearchFilter::default(),
                5,
            )
            .await
            .expect("query");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].citation.doc_id, doc_id);
        assert_eq!(hits[0].citation.source_uri, "docs/SPEC.md");
        assert_eq!(hits[0].citation.line_start, Some(10));
        assert_eq!(hits[0].citation.section.as_deref(), Some("# Architecture"));
    }

    #[tokio::test]
    async fn ensure_collection_and_query_support_colbert_multivector_maxsim() {
        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/collections/col_mv"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;

        Mock::given(method("PUT"))
            .and(path("/collections/col_mv"))
            .and(body_partial_json(json!({
                "vectors": {
                    "dense": { "size": 384, "distance": "Cosine" },
                    "colbert": {
                        "size": 128,
                        "distance": "Cosine",
                        "multivector_config": { "comparator": "max_sim" },
                        "hnsw_config": { "m": 0 },
                        "quantization_config": { "binary": { "always_ram": true } }
                    }
                },
                "sparse_vectors": { "sparse": { "modifier": "idf" } }
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "result": true })))
            .expect(1)
            .mount(&server)
            .await;

        Mock::given(method("PUT"))
            .and(path("/collections/col_mv/index"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "result": true })))
            .mount(&server)
            .await;

        Mock::given(method("POST"))
            .and(path("/collections/col_mv/points/query"))
            .and(body_partial_json(json!({
                "using": "colbert",
                "with_payload": true,
                "prefetch": [{
                    "query": { "fusion": "rrf" }
                }]
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "result": { "points": [] }
            })))
            .expect(1)
            .mount(&server)
            .await;

        let backend = QdrantBackend::new(server.uri(), None);
        backend
            .ensure_collection("col_mv", 384, Some(128))
            .await
            .expect("create colbert collection");

        let hits = backend
            .query_hybrid(
                "col_mv",
                vec![0.1; 384],
                SparseVector {
                    indices: vec![7],
                    values: vec![1.0],
                },
                Some(vec![vec![0.2; 128], vec![0.3; 128]]),
                &SearchFilter::default(),
                5,
            )
            .await
            .expect("two-stage query");
        assert!(hits.is_empty());
    }
}
