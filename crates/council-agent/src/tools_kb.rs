//! Shared vector knowledge base tools (`kb_ingest`, `kb_search`,
//! `kb_get_document`, `kb_list_sources`) backed by [`KnowledgeService`].

use std::sync::Arc;

use async_trait::async_trait;
use council_core::{Tool, ToolContext, ToolOutput};
use council_knowledge::{IngestRequest, KnowledgeService, SearchFilter, SourceType};
use serde_json::{json, Value};
use uuid::Uuid;

pub(crate) fn resolve_collection(args: &Value, ctx: &ToolContext) -> String {
    if let Some(col) = args
        .get("collection")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return col.to_string();
    }
    if args.get("scope").and_then(|v| v.as_str()) == Some("global") {
        return "company_kb".to_string();
    }
    if let Some(project_id) = ctx.project_id {
        return format!("project_{project_id}");
    }
    format!("session_{}", ctx.session_id)
}

fn parse_optional_source_type(args: &Value) -> Result<Option<SourceType>, String> {
    let Some(raw) = args.get("source_type").and_then(|v| v.as_str()) else {
        return Ok(None);
    };
    if raw.trim().is_empty() {
        return Ok(None);
    }
    SourceType::parse(raw).map(Some).ok_or_else(|| {
        format!("invalid source_type {raw:?}; expected web|pdf|markdown|code|artifact")
    })
}

// ---------------- kb_ingest ----------------

/// Index a document or scraped page into Qdrant with auditable citations.
pub struct KbIngestTool {
    pub service: Arc<KnowledgeService>,
}

#[async_trait]
impl Tool for KbIngestTool {
    fn name(&self) -> &str {
        "kb_ingest"
    }
    fn description(&self) -> &str {
        "Chunk, embed, and store a document (Markdown, code, web scrape, PDF text, or artifact) \
         in the shared Qdrant knowledge base with auditable citation metadata."
    }
    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "title": { "type": "string", "description": "Human-readable title of the source." },
                "content": { "type": "string", "description": "Full UTF-8 text or Markdown content to index." },
                "source_uri": { "type": "string", "description": "Canonical URL or repository-relative file path." },
                "source_type": {
                    "type": "string",
                    "enum": ["web", "pdf", "markdown", "code", "artifact"],
                    "description": "Defaults to 'markdown'."
                },
                "collection": { "type": "string", "description": "Optional explicit Qdrant collection name." },
                "scope": {
                    "type": "string",
                    "enum": ["project", "global"],
                    "description": "Set 'global' to write to 'company_kb'; defaults to project/session scope."
                },
                "metadata": { "type": "object", "description": "Optional JSON metadata attached to chunks." }
            },
            "required": ["title", "content", "source_uri"]
        })
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> ToolOutput {
        let title = args
            .get("title")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "missing 'title'".to_string())?
            .to_string();
        let content = args
            .get("content")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "missing 'content'".to_string())?
            .to_string();
        let source_uri = args
            .get("source_uri")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "missing 'source_uri'".to_string())?
            .to_string();
        let source_type = parse_optional_source_type(&args)?.unwrap_or(SourceType::Markdown);
        let collection = resolve_collection(&args, ctx);
        let metadata = args.get("metadata").cloned().unwrap_or_else(|| json!({}));

        let res = self
            .service
            .ingest(IngestRequest {
                collection,
                project_id: ctx.project_id,
                session_id: Some(ctx.session_id),
                source_type,
                source_uri,
                title,
                content,
                metadata,
                ingested_by: ctx.agent_name.clone(),
            })
            .await
            .map_err(|e| format!("kb_ingest: {e}"))?;

        serde_json::to_value(res).map_err(|e| format!("serialize: {e}"))
    }
}

// ---------------- kb_search ----------------

/// Hybrid dense + sparse BM25 RRF semantic search returning chunks + citations.
pub struct KbSearchTool {
    pub service: Arc<KnowledgeService>,
}

#[async_trait]
impl Tool for KbSearchTool {
    fn name(&self) -> &str {
        "kb_search"
    }
    fn description(&self) -> &str {
        "Search the shared Qdrant knowledge base using hybrid dense + sparse BM25 RRF retrieval. \
         Returns ranked chunks with auditable source citations (doc_id, source_uri, section, line range)."
    }
    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "query": { "type": "string", "description": "Natural language query or technical terms." },
                "collection": { "type": "string", "description": "Optional explicit Qdrant collection." },
                "scope": { "type": "string", "enum": ["project", "global"] },
                "limit": { "type": "integer", "minimum": 1, "maximum": 50 },
                "source_type": { "type": "string", "enum": ["web", "pdf", "markdown", "code", "artifact"] },
                "doc_id": { "type": "string", "description": "Optional UUID filter for a single document." },
                "ingested_by": { "type": "string", "description": "Optional agent name filter." }
            },
            "required": ["query"]
        })
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> ToolOutput {
        let query = args
            .get("query")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "missing 'query'".to_string())?;
        let collection = resolve_collection(&args, ctx);
        let limit = args
            .get("limit")
            .and_then(|v| v.as_u64())
            .unwrap_or(8)
            .clamp(1, 50) as usize;
        let source_type = parse_optional_source_type(&args)?;
        let doc_id = match args.get("doc_id").and_then(|v| v.as_str()) {
            Some(s) if !s.trim().is_empty() => {
                Some(Uuid::parse_str(s).map_err(|e| format!("bad doc_id: {e}"))?)
            }
            _ => None,
        };
        let ingested_by = args
            .get("ingested_by")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        let hits = self
            .service
            .search(
                &collection,
                query,
                SearchFilter {
                    source_type,
                    doc_id,
                    ingested_by,
                },
                limit,
            )
            .await
            .map_err(|e| format!("kb_search: {e}"))?;

        Ok(json!({
            "collection": collection,
            "query": query,
            "count": hits.len(),
            "hits": hits,
        }))
    }
}

// ---------------- kb_get_document ----------------

/// Retrieve sequential chunks from an indexed document for full context verification.
pub struct KbGetDocumentTool {
    pub service: Arc<KnowledgeService>,
}

#[async_trait]
impl Tool for KbGetDocumentTool {
    fn name(&self) -> &str {
        "kb_get_document"
    }
    fn description(&self) -> &str {
        "Fetch ordered chunks [chunk_start..=chunk_end] for a cited `doc_id` from the knowledge base."
    }
    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "doc_id": { "type": "string", "description": "UUID of the indexed document." },
                "collection": { "type": "string" },
                "scope": { "type": "string", "enum": ["project", "global"] },
                "chunk_start": { "type": "integer", "minimum": 0 },
                "chunk_end": { "type": "integer", "minimum": 0 }
            },
            "required": ["doc_id"]
        })
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> ToolOutput {
        let doc_id = args
            .get("doc_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "missing 'doc_id'".to_string())
            .and_then(|s| Uuid::parse_str(s).map_err(|e| format!("bad doc_id: {e}")))?;
        let collection = resolve_collection(&args, ctx);
        let chunk_start = args
            .get("chunk_start")
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as u32;
        let chunk_end = args.get("chunk_end").and_then(|v| v.as_u64()).unwrap_or(50) as u32;

        let chunks = self
            .service
            .get_document_chunks(&collection, doc_id, chunk_start, chunk_end)
            .await
            .map_err(|e| format!("kb_get_document: {e}"))?;

        Ok(json!({
            "collection": collection,
            "doc_id": doc_id,
            "count": chunks.len(),
            "chunks": chunks,
        }))
    }
}

// ---------------- kb_list_sources ----------------

/// List sources currently indexed in the active collection.
pub struct KbListSourcesTool {
    pub service: Arc<KnowledgeService>,
}

#[async_trait]
impl Tool for KbListSourcesTool {
    fn name(&self) -> &str {
        "kb_list_sources"
    }
    fn description(&self) -> &str {
        "List documents indexed in the shared knowledge base, optionally filtered by source_type."
    }
    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "collection": { "type": "string" },
                "scope": { "type": "string", "enum": ["project", "global"] },
                "source_type": { "type": "string", "enum": ["web", "pdf", "markdown", "code", "artifact"] },
                "limit": { "type": "integer", "minimum": 1, "maximum": 500 }
            }
        })
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> ToolOutput {
        let collection = resolve_collection(&args, ctx);
        let source_type = parse_optional_source_type(&args)?;
        let limit = args
            .get("limit")
            .and_then(|v| v.as_u64())
            .unwrap_or(50)
            .clamp(1, 500) as usize;

        let sources = self
            .service
            .list_sources(&collection, source_type, limit)
            .await
            .map_err(|e| format!("kb_list_sources: {e}"))?;

        Ok(json!({
            "collection": collection,
            "count": sources.len(),
            "sources": sources,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use council_knowledge::{LocalHashEmbedder, QdrantBackend};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn test_ctx(project_id: Option<Uuid>) -> ToolContext {
        ToolContext {
            session_id: Uuid::new_v4(),
            agent_name: "researcher".into(),
            project_id,
            run_id: None,
            workspace_root: None,
        }
    }

    #[test]
    fn resolve_collection_respects_precedence() {
        let pid = Uuid::new_v4();
        let ctx_proj = test_ctx(Some(pid));
        assert_eq!(
            resolve_collection(
                &json!({ "collection": "explicit_col", "scope": "global" }),
                &ctx_proj
            ),
            "explicit_col"
        );
        assert_eq!(
            resolve_collection(&json!({ "scope": "global" }), &ctx_proj),
            "company_kb"
        );
        assert_eq!(
            resolve_collection(&json!({}), &ctx_proj),
            format!("project_{pid}")
        );
        let ctx_sess = test_ctx(None);
        assert_eq!(
            resolve_collection(&json!({}), &ctx_sess),
            format!("session_{}", ctx_sess.session_id)
        );
    }

    #[tokio::test]
    async fn kb_ingest_and_search_tools_roundtrip_via_qdrant_mock() {
        let server = MockServer::start().await;
        let ctx = test_ctx(Some(Uuid::new_v4()));
        let expected_col = format!("project_{}", ctx.project_id.unwrap());

        Mock::given(method("GET"))
            .and(path(format!("/collections/{expected_col}")))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;

        Mock::given(method("PUT"))
            .and(path(format!("/collections/{expected_col}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "result": true })))
            .mount(&server)
            .await;

        Mock::given(method("PUT"))
            .and(path(format!("/collections/{expected_col}/index")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "result": true })))
            .mount(&server)
            .await;

        Mock::given(method("POST"))
            .and(path(format!("/collections/{expected_col}/points/delete")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "result": {} })))
            .mount(&server)
            .await;

        Mock::given(method("PUT"))
            .and(path(format!("/collections/{expected_col}/points")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "result": {} })))
            .expect(1)
            .mount(&server)
            .await;

        let doc_id = Uuid::new_v5(
            &Uuid::NAMESPACE_URL,
            format!("{expected_col}:https://acme.example/pricing").as_bytes(),
        );
        Mock::given(method("POST"))
            .and(path(format!("/collections/{expected_col}/points/query")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "result": {
                    "points": [{
                        "id": Uuid::new_v4(),
                        "score": 0.91,
                        "payload": {
                            "doc_id": doc_id,
                            "source_type": "web",
                            "source_uri": "https://acme.example/pricing",
                            "title": "Acme Pricing",
                            "chunk_index": 0,
                            "line_start": 1,
                            "line_end": 3,
                            "section": "# Pricing",
                            "text": "Pro plan costs $29/mo.",
                            "metadata": {},
                            "ingested_by": "researcher",
                            "ingested_at": Utc::now()
                        }
                    }]
                }
            })))
            .expect(1)
            .mount(&server)
            .await;

        let service = Arc::new(KnowledgeService::new(
            Arc::new(QdrantBackend::new(server.uri(), None)),
            Arc::new(LocalHashEmbedder::default()),
            None,
        ));

        let ingest = KbIngestTool {
            service: service.clone(),
        };
        let ingest_out = ingest
            .execute(
                json!({
                    "title": "Acme Pricing",
                    "content": "# Pricing\nPro plan costs $29/mo.",
                    "source_uri": "https://acme.example/pricing",
                    "source_type": "web"
                }),
                &ctx,
            )
            .await
            .expect("kb_ingest");
        assert_eq!(ingest_out["chunk_count"], json!(1));
        assert_eq!(ingest_out["collection"], json!(expected_col));

        let search = KbSearchTool { service };
        let search_out = search
            .execute(json!({ "query": "Acme Pro plan price", "limit": 5 }), &ctx)
            .await
            .expect("kb_search");
        assert_eq!(search_out["count"], json!(1));
        assert_eq!(
            search_out["hits"][0]["citation"]["source_uri"],
            json!("https://acme.example/pricing")
        );
    }
}
