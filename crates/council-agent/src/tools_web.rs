//! Web search, web scrape, and persistent memory tools.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use async_trait::async_trait;
use council_core::{Tool, ToolContext, ToolOutput};
use council_knowledge::{html_to_markdown, IngestRequest, KnowledgeService, SourceType};
use rusqlite::{params, Connection};
use scraper::{Html, Selector};
use serde_json::{json, Value};
use tracing::info;

use crate::tools_kb::resolve_collection;

const DEFAULT_TAVILY_URL: &str = "https://api.tavily.com";
const DEFAULT_EXA_URL: &str = "https://api.exa.ai";
const DEFAULT_FIRECRAWL_URL: &str = "https://api.firecrawl.dev";
const DEFAULT_DUCKDUCKGO_URL: &str = "https://html.duckduckgo.com/html/";
const MAX_SCRAPE_BODY_BYTES: usize = 2 * 1024 * 1024;
const DEFAULT_SCRAPE_MAX_CHARS: usize = 24_000;

// ---------------- web_search ----------------

pub struct WebSearchTool {
    http: reqwest::Client,
    tavily_base_url: String,
    exa_base_url: String,
    firecrawl_base_url: String,
    duckduckgo_url: String,
}

impl Default for WebSearchTool {
    fn default() -> Self {
        Self::new()
    }
}

impl WebSearchTool {
    pub fn new() -> Self {
        Self {
            http: build_http_client(),
            tavily_base_url: DEFAULT_TAVILY_URL.into(),
            exa_base_url: DEFAULT_EXA_URL.into(),
            firecrawl_base_url: DEFAULT_FIRECRAWL_URL.into(),
            duckduckgo_url: DEFAULT_DUCKDUCKGO_URL.into(),
        }
    }

    #[cfg(test)]
    fn with_endpoints(
        tavily_base_url: String,
        exa_base_url: String,
        firecrawl_base_url: String,
        duckduckgo_url: String,
    ) -> Self {
        Self {
            http: build_http_client(),
            tavily_base_url,
            exa_base_url,
            firecrawl_base_url,
            duckduckgo_url,
        }
    }

    async fn search_tavily(
        &self,
        api_key: &str,
        query: &str,
        max: usize,
    ) -> std::result::Result<Vec<Value>, String> {
        let url = format!("{}/search", self.tavily_base_url.trim_end_matches('/'));
        let resp = self
            .http
            .post(&url)
            .json(&json!({
                "api_key": api_key,
                "query": query,
                "max_results": max,
                "search_depth": "basic",
            }))
            .send()
            .await
            .map_err(|e| format!("tavily http: {e}"))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(format!("tavily {status}: {text}"));
        }
        let body: Value = resp.json().await.map_err(|e| format!("tavily json: {e}"))?;
        let items = body
            .get("results")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        Ok(items
            .into_iter()
            .take(max)
            .map(|r| {
                json!({
                    "title": r.get("title").and_then(|v| v.as_str()).unwrap_or(""),
                    "url": r.get("url").and_then(|v| v.as_str()).unwrap_or(""),
                    "snippet": r.get("content").and_then(|v| v.as_str()).unwrap_or(""),
                })
            })
            .collect())
    }

    async fn search_exa(
        &self,
        api_key: &str,
        query: &str,
        max: usize,
    ) -> std::result::Result<Vec<Value>, String> {
        let url = format!("{}/search", self.exa_base_url.trim_end_matches('/'));
        let resp = self
            .http
            .post(&url)
            .header("x-api-key", api_key)
            .json(&json!({
                "query": query,
                "numResults": max,
                "contents": { "highlights": true },
            }))
            .send()
            .await
            .map_err(|e| format!("exa http: {e}"))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(format!("exa {status}: {text}"));
        }
        let body: Value = resp.json().await.map_err(|e| format!("exa json: {e}"))?;
        let items = body
            .get("results")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        Ok(items
            .into_iter()
            .take(max)
            .map(|r| {
                let snippet = r
                    .get("highlights")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|s| s.as_str())
                            .collect::<Vec<_>>()
                            .join(" … ")
                    })
                    .filter(|s| !s.is_empty())
                    .or_else(|| r.get("text").and_then(|v| v.as_str()).map(str::to_string))
                    .unwrap_or_default();
                json!({
                    "title": r.get("title").and_then(|v| v.as_str()).unwrap_or(""),
                    "url": r.get("url").and_then(|v| v.as_str()).unwrap_or(""),
                    "snippet": snippet,
                })
            })
            .collect())
    }

    async fn search_firecrawl(
        &self,
        api_key: &str,
        query: &str,
        max: usize,
    ) -> std::result::Result<Vec<Value>, String> {
        let url = format!(
            "{}/v1/search",
            self.firecrawl_base_url.trim_end_matches('/')
        );
        let resp = self
            .http
            .post(&url)
            .bearer_auth(api_key)
            .json(&json!({
                "query": query,
                "limit": max,
            }))
            .send()
            .await
            .map_err(|e| format!("firecrawl http: {e}"))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(format!("firecrawl {status}: {text}"));
        }
        let body: Value = resp
            .json()
            .await
            .map_err(|e| format!("firecrawl json: {e}"))?;
        let items = body
            .get("data")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        Ok(items
            .into_iter()
            .take(max)
            .map(|r| {
                let snippet = r
                    .get("description")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .or_else(|| r.get("markdown").and_then(|v| v.as_str()))
                    .unwrap_or("");
                json!({
                    "title": r.get("title").and_then(|v| v.as_str()).unwrap_or(""),
                    "url": r.get("url").and_then(|v| v.as_str()).unwrap_or(""),
                    "snippet": snippet,
                })
            })
            .collect())
    }

    async fn search_duckduckgo(
        &self,
        query: &str,
        max: usize,
    ) -> std::result::Result<Vec<Value>, String> {
        let form = [("q", query), ("kl", "us-en")];
        let body = self
            .http
            .post(&self.duckduckgo_url)
            .form(&form)
            .send()
            .await
            .map_err(|e| format!("web_search http: {e}"))?;
        let html = body
            .text()
            .await
            .map_err(|e| format!("web_search body: {e}"))?;

        let doc = Html::parse_document(&html);
        let result_sel = Selector::parse(".result").unwrap();
        let title_sel = Selector::parse(".result__a").unwrap();
        let snippet_sel = Selector::parse(".result__snippet").unwrap();
        let url_sel = Selector::parse(".result__url").unwrap();

        let mut out: Vec<Value> = Vec::new();
        for r in doc.select(&result_sel).take(max) {
            let title = r
                .select(&title_sel)
                .next()
                .map(|e| e.text().collect::<String>().trim().to_string())
                .unwrap_or_default();
            let snippet = r
                .select(&snippet_sel)
                .next()
                .map(|e| e.text().collect::<String>().trim().to_string())
                .unwrap_or_default();
            let url_text = r
                .select(&url_sel)
                .next()
                .map(|e| e.text().collect::<String>().trim().to_string())
                .unwrap_or_default();
            if title.is_empty() && snippet.is_empty() {
                continue;
            }
            let normalized_url = if url_text.starts_with("http") {
                url_text.clone()
            } else if url_text.is_empty() {
                String::new()
            } else {
                format!("https://{url_text}")
            };
            out.push(json!({
                "title": title,
                "url": normalized_url,
                "snippet": snippet,
            }));
        }
        Ok(out)
    }
}

#[async_trait]
impl Tool for WebSearchTool {
    fn name(&self) -> &str {
        "web_search"
    }
    fn description(&self) -> &str {
        "Search the live web (supports Tavily, Exa, Firecrawl when API keys are set, \
         with DuckDuckGo HTML as a zero-key fallback). Returns {title, url, snippet}."
    }
    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "query": { "type": "string" },
                "max_results": { "type": "integer", "minimum": 1, "maximum": 20 },
                "provider": {
                    "type": "string",
                    "enum": ["auto", "duckduckgo", "tavily", "exa", "firecrawl"]
                }
            },
            "required": ["query"]
        })
    }
    async fn execute(&self, args: Value, _ctx: &ToolContext) -> ToolOutput {
        let query = args
            .get("query")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "missing 'query'".to_string())?;
        let max = args
            .get("max_results")
            .and_then(|v| v.as_u64())
            .unwrap_or(8)
            .clamp(1, 20) as usize;

        let provider = resolve_web_search_provider(args.get("provider").and_then(|v| v.as_str()));
        let results = match provider.as_str() {
            "tavily" => {
                let key = env_non_empty("TAVILY_API_KEY")
                    .ok_or_else(|| "tavily search requires TAVILY_API_KEY".to_string())?;
                self.search_tavily(&key, query, max).await?
            }
            "exa" => {
                let key = env_non_empty("EXA_API_KEY")
                    .ok_or_else(|| "exa search requires EXA_API_KEY".to_string())?;
                self.search_exa(&key, query, max).await?
            }
            "firecrawl" => {
                let key = env_non_empty("FIRECRAWL_API_KEY")
                    .ok_or_else(|| "firecrawl search requires FIRECRAWL_API_KEY".to_string())?;
                self.search_firecrawl(&key, query, max).await?
            }
            "duckduckgo" => self.search_duckduckgo(query, max).await?,
            other => {
                return Err(format!(
                    "unknown web_search provider {other:?}; expected auto|duckduckgo|tavily|exa|firecrawl"
                ))
            }
        };

        info!(query, provider = %provider, count = results.len(), "web_search done");
        Ok(json!({
            "query": query,
            "provider": provider,
            "results": results,
            "count": results.len(),
        }))
    }
}

fn resolve_web_search_provider(arg_provider: Option<&str>) -> String {
    let explicit = arg_provider
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("auto"))
        .map(str::to_ascii_lowercase)
        .or_else(|| {
            env_non_empty("COUNCIL_WEB_SEARCH_PROVIDER")
                .filter(|s| !s.eq_ignore_ascii_case("auto"))
                .map(|s| s.to_ascii_lowercase())
        });
    if let Some(p) = explicit {
        return p;
    }
    if env_non_empty("TAVILY_API_KEY").is_some() {
        return "tavily".to_string();
    }
    if env_non_empty("EXA_API_KEY").is_some() {
        return "exa".to_string();
    }
    if env_non_empty("FIRECRAWL_API_KEY").is_some() {
        return "firecrawl".to_string();
    }
    "duckduckgo".to_string()
}

// ---------------- web_scrape ----------------

/// Fetch a public web page, convert it to clean Markdown, and optionally index
/// it into the shared Qdrant knowledge base with URL citations.
pub struct WebScrapeTool {
    http: reqwest::Client,
    knowledge: Arc<KnowledgeService>,
    firecrawl_base_url: String,
}

impl WebScrapeTool {
    pub fn new(knowledge: Arc<KnowledgeService>) -> Self {
        Self {
            http: build_http_client(),
            knowledge,
            firecrawl_base_url: DEFAULT_FIRECRAWL_URL.into(),
        }
    }

    #[cfg(test)]
    fn with_firecrawl_base_url(
        knowledge: Arc<KnowledgeService>,
        firecrawl_base_url: String,
    ) -> Self {
        Self {
            http: build_http_client(),
            knowledge,
            firecrawl_base_url,
        }
    }

    async fn scrape_firecrawl(
        &self,
        api_key: &str,
        url: &str,
    ) -> std::result::Result<(Option<String>, String), String> {
        let endpoint = format!(
            "{}/v1/scrape",
            self.firecrawl_base_url.trim_end_matches('/')
        );
        let resp = self
            .http
            .post(&endpoint)
            .bearer_auth(api_key)
            .json(&json!({
                "url": url,
                "formats": ["markdown"],
            }))
            .send()
            .await
            .map_err(|e| format!("firecrawl scrape http: {e}"))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(format!("firecrawl scrape {status}: {text}"));
        }
        let body: Value = resp
            .json()
            .await
            .map_err(|e| format!("firecrawl scrape json: {e}"))?;
        let markdown = body
            .pointer("/data/markdown")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let title = body
            .pointer("/data/metadata/title")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        Ok((title, markdown))
    }

    async fn scrape_local(
        &self,
        url: &str,
    ) -> std::result::Result<(Option<String>, String), String> {
        let resp = self
            .http
            .get(url)
            .send()
            .await
            .map_err(|e| format!("web_scrape http: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("web_scrape HTTP {}", resp.status()));
        }
        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("text/html")
            .to_ascii_lowercase();
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| format!("web_scrape body: {e}"))?;
        if bytes.len() > MAX_SCRAPE_BODY_BYTES {
            return Err(format!(
                "web_scrape response too large ({} bytes > {} cap)",
                bytes.len(),
                MAX_SCRAPE_BODY_BYTES
            ));
        }
        let text = String::from_utf8_lossy(&bytes).into_owned();
        if content_type.starts_with("text/plain") || content_type.starts_with("text/markdown") {
            Ok((None, text))
        } else {
            Ok(html_to_markdown(&text))
        }
    }
}

#[async_trait]
impl Tool for WebScrapeTool {
    fn name(&self) -> &str {
        "web_scrape"
    }
    fn description(&self) -> &str {
        "Fetch a web page by URL, extract clean Markdown, and optionally index it directly \
         into the shared Qdrant knowledge base (`auto_ingest: true`) for cited RAG."
    }
    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "url": { "type": "string", "description": "http:// or https:// URL to fetch." },
                "title": { "type": "string", "description": "Optional override for document title." },
                "auto_ingest": { "type": "boolean", "description": "If true, ingest extracted Markdown into Qdrant." },
                "collection": { "type": "string", "description": "Optional target Qdrant collection." },
                "scope": { "type": "string", "enum": ["project", "global"] },
                "max_chars": { "type": "integer", "minimum": 1000, "maximum": 100000 },
                "scraper": { "type": "string", "enum": ["auto", "local", "firecrawl"] }
            },
            "required": ["url"]
        })
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> ToolOutput {
        let url = args
            .get("url")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .ok_or_else(|| "missing 'url'".to_string())?;
        if !url.starts_with("http://") && !url.starts_with("https://") {
            return Err("url must start with http:// or https://".to_string());
        }

        let max_chars = args
            .get("max_chars")
            .and_then(|v| v.as_u64())
            .unwrap_or(DEFAULT_SCRAPE_MAX_CHARS as u64)
            .clamp(1_000, 100_000) as usize;
        let auto_ingest = args
            .get("auto_ingest")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let scraper_pref = args
            .get("scraper")
            .and_then(|v| v.as_str())
            .unwrap_or("auto");

        let firecrawl_key = env_non_empty("FIRECRAWL_API_KEY");
        let use_firecrawl = match scraper_pref {
            "local" => false,
            "firecrawl" => true,
            _ => firecrawl_key.is_some(),
        };

        let (scraper_name, (parsed_title, markdown)) = if use_firecrawl {
            let key = firecrawl_key
                .ok_or_else(|| "firecrawl scraper requires FIRECRAWL_API_KEY".to_string())?;
            ("firecrawl", self.scrape_firecrawl(&key, url).await?)
        } else {
            ("local", self.scrape_local(url).await?)
        };

        let resolved_title = args
            .get("title")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or(parsed_title)
            .unwrap_or_else(|| url.to_string());

        let ingested = if auto_ingest && !markdown.trim().is_empty() {
            let collection = resolve_collection(&args, ctx);
            let res = self
                .knowledge
                .ingest(IngestRequest {
                    collection,
                    project_id: ctx.project_id,
                    session_id: Some(ctx.session_id),
                    source_type: SourceType::Web,
                    source_uri: url.to_string(),
                    title: resolved_title.clone(),
                    content: markdown.clone(),
                    metadata: json!({ "scraper": scraper_name }),
                    ingested_by: ctx.agent_name.clone(),
                })
                .await
                .map_err(|e| format!("web_scrape auto_ingest: {e}"))?;
            Some(serde_json::to_value(res).map_err(|e| format!("serialize: {e}"))?)
        } else {
            None
        };

        let total_chars = markdown.chars().count();
        let (preview, truncated) = if total_chars > max_chars {
            let cut: String = markdown.chars().take(max_chars).collect();
            (cut, true)
        } else {
            (markdown, false)
        };

        info!(
            url,
            scraper = scraper_name,
            chars = total_chars,
            auto_ingest,
            "web_scrape done"
        );
        Ok(json!({
            "url": url,
            "title": resolved_title,
            "scraper": scraper_name,
            "chars": total_chars,
            "truncated": truncated,
            "content": preview,
            "ingested": ingested,
        }))
    }
}

fn build_http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent("Mozilla/5.0 (Council-orchestrator)")
        .timeout(std::time::Duration::from_secs(25))
        .build()
        .expect("reqwest client")
}

fn env_non_empty(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty())
}

// ---------------- memory ----------------

/// Persistent per-agent key/value store. SQLite at
/// `~/.config/council/memory.sqlite`. Each key is namespaced by the
/// agent name so two agents don't collide.
pub struct MemoryStore {
    conn: Arc<std::sync::Mutex<Connection>>,
}

impl MemoryStore {
    /// Open or create the memory DB. The path is shared across all
    /// agents on this machine.
    pub fn open(path: &PathBuf) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).ok();
        }
        let conn = Connection::open(path)?;
        conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS memory (
                agent TEXT NOT NULL,
                key   TEXT NOT NULL,
                value TEXT NOT NULL,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL,
                PRIMARY KEY (agent, key)
            );
            CREATE INDEX IF NOT EXISTS memory_agent_idx ON memory(agent);
            "#,
        )?;
        Ok(Self {
            conn: Arc::new(std::sync::Mutex::new(conn)),
        })
    }

    pub fn set(&self, agent: &str, key: &str, value: &str) -> Result<()> {
        let now = chrono::Utc::now().timestamp();
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO memory (agent, key, value, created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?4) \
             ON CONFLICT(agent, key) DO UPDATE SET value=excluded.value, updated_at=excluded.updated_at",
            params![agent, key, value, now],
        )?;
        Ok(())
    }

    pub fn get(&self, agent: &str, key: &str) -> Result<Option<String>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT value FROM memory WHERE agent=?1 AND key=?2")?;
        let v: Option<String> = stmt.query_row(params![agent, key], |r| r.get(0)).ok();
        Ok(v)
    }

    pub fn delete(&self, agent: &str, key: &str) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        let n = conn.execute(
            "DELETE FROM memory WHERE agent=?1 AND key=?2",
            params![agent, key],
        )?;
        Ok(n > 0)
    }

    pub fn list(&self, agent: &str, prefix: &str) -> Result<Vec<(String, String)>> {
        let conn = self.conn.lock().unwrap();
        let pattern = format!("{prefix}%");
        let mut stmt = conn
            .prepare("SELECT key, value FROM memory WHERE agent=?1 AND key LIKE ?2 ORDER BY key")?;
        let rows = stmt
            .query_map(params![agent, pattern], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn search(&self, agent: &str, needle: &str) -> Result<Vec<(String, String)>> {
        // Lightweight case-insensitive LIKE search over both key and value.
        let conn = self.conn.lock().unwrap();
        let pattern = format!("%{}%", needle.to_lowercase());
        let mut stmt = conn.prepare(
            "SELECT key, value FROM memory \
             WHERE agent=?1 AND (LOWER(key) LIKE ?2 OR LOWER(value) LIKE ?2) \
             ORDER BY updated_at DESC LIMIT 50",
        )?;
        let rows = stmt
            .query_map(params![agent, pattern], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }
}

fn memory_path() -> PathBuf {
    if let Ok(p) = std::env::var("COUNCIL_MEMORY_FILE") {
        if !p.is_empty() {
            return PathBuf::from(p);
        }
    }
    if let Some(home) = std::env::var_os("HOME") {
        return PathBuf::from(home).join(".config/council/memory.sqlite");
    }
    PathBuf::from("./memory.sqlite")
}

/// Lazily-open the memory store. Cheap; re-opens per process.
pub fn open_memory() -> Result<Arc<MemoryStore>> {
    let path = memory_path();
    Ok(Arc::new(MemoryStore::open(&path)?))
}

pub struct MemorySetTool(pub Arc<MemoryStore>);
pub struct MemoryGetTool(pub Arc<MemoryStore>);
pub struct MemoryDeleteTool(pub Arc<MemoryStore>);
pub struct MemoryListTool(pub Arc<MemoryStore>);
pub struct MemorySearchTool(pub Arc<MemoryStore>);

#[async_trait]
impl Tool for MemorySetTool {
    fn name(&self) -> &str {
        "memory_set"
    }
    fn description(&self) -> &str {
        "Store a string under a key in the agent's persistent memory. \
         The key is namespaced by agent name, so two agents can use the \
         same key without colliding. Memory survives across sessions."
    }
    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "key": { "type": "string" },
                "value": { "type": "string" }
            },
            "required": ["key", "value"]
        })
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> ToolOutput {
        let key = args
            .get("key")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "missing 'key'".to_string())?;
        let value = args
            .get("value")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "missing 'value'".to_string())?;
        self.0
            .set(&ctx.agent_name, key, value)
            .map_err(|e| format!("memory_set: {e}"))?;
        Ok(json!({ "ok": true, "key": key }))
    }
}

#[async_trait]
impl Tool for MemoryGetTool {
    fn name(&self) -> &str {
        "memory_get"
    }
    fn description(&self) -> &str {
        "Read a value from the agent's persistent memory by key. \
         Returns null if the key is not set."
    }
    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": { "key": { "type": "string" } },
            "required": ["key"]
        })
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> ToolOutput {
        let key = args
            .get("key")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "missing 'key'".to_string())?;
        let v = self
            .0
            .get(&ctx.agent_name, key)
            .map_err(|e| format!("memory_get: {e}"))?;
        Ok(json!({ "key": key, "value": v }))
    }
}

#[async_trait]
impl Tool for MemoryDeleteTool {
    fn name(&self) -> &str {
        "memory_delete"
    }
    fn description(&self) -> &str {
        "Delete a key from the agent's persistent memory."
    }
    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": { "key": { "type": "string" } },
            "required": ["key"]
        })
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> ToolOutput {
        let key = args
            .get("key")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "missing 'key'".to_string())?;
        let removed = self
            .0
            .delete(&ctx.agent_name, key)
            .map_err(|e| format!("memory_delete: {e}"))?;
        Ok(json!({ "ok": removed, "key": key }))
    }
}

#[async_trait]
impl Tool for MemoryListTool {
    fn name(&self) -> &str {
        "memory_list"
    }
    fn description(&self) -> &str {
        "List all keys in the agent's memory, optionally filtered by a key prefix."
    }
    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": { "prefix": { "type": "string" } }
        })
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> ToolOutput {
        let prefix = args.get("prefix").and_then(|v| v.as_str()).unwrap_or("");
        let rows = self
            .0
            .list(&ctx.agent_name, prefix)
            .map_err(|e| format!("memory_list: {e}"))?;
        Ok(json!({
            "prefix": prefix,
            "count": rows.len(),
            "items": rows.iter().map(|(k, v)| json!({"key": k, "value": v})).collect::<Vec<_>>()
        }))
    }
}

#[async_trait]
impl Tool for MemorySearchTool {
    fn name(&self) -> &str {
        "memory_search"
    }
    fn description(&self) -> &str {
        "Case-insensitive substring search across both keys and values in the \
         agent's memory. Returns up to 50 matches, most-recently-updated first."
    }
    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": { "query": { "type": "string" } },
            "required": ["query"]
        })
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> ToolOutput {
        let q = args
            .get("query")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "missing 'query'".to_string())?;
        let rows = self
            .0
            .search(&ctx.agent_name, q)
            .map_err(|e| format!("memory_search: {e}"))?;
        Ok(json!({
            "query": q,
            "count": rows.len(),
            "items": rows.iter().map(|(k, v)| json!({"key": k, "value": v})).collect::<Vec<_>>()
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use council_knowledge::{LocalHashEmbedder, QdrantBackend};
    use std::sync::OnceLock;
    use uuid::Uuid;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn env_lock() -> &'static tokio::sync::Mutex<()> {
        static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
    }

    struct EnvReset(Vec<(&'static str, Option<String>)>);

    impl EnvReset {
        fn set(pairs: &[(&'static str, Option<&str>)]) -> Self {
            let mut prev = Vec::with_capacity(pairs.len());
            for (k, v) in pairs {
                prev.push((*k, std::env::var(k).ok()));
                match v {
                    Some(val) => std::env::set_var(k, val),
                    None => std::env::remove_var(k),
                }
            }
            Self(prev)
        }
    }

    impl Drop for EnvReset {
        fn drop(&mut self) {
            for (k, v) in &self.0 {
                match v {
                    Some(val) => std::env::set_var(k, val),
                    None => std::env::remove_var(k),
                }
            }
        }
    }

    fn test_ctx() -> ToolContext {
        ToolContext {
            session_id: Uuid::new_v4(),
            agent_name: "market_researcher".into(),
            project_id: Some(Uuid::new_v4()),
            run_id: None,
            workspace_root: None,
        }
    }

    #[tokio::test]
    async fn web_search_supports_tavily_exa_firecrawl_and_duckduckgo() {
        let _guard = env_lock().lock().await;
        let _env = EnvReset::set(&[
            ("TAVILY_API_KEY", Some("tvly-test")),
            ("EXA_API_KEY", Some("exa-test")),
            ("FIRECRAWL_API_KEY", Some("fc-test")),
            ("COUNCIL_WEB_SEARCH_PROVIDER", None),
        ]);

        let tavily = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/search"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "results": [{ "title": "Tavily Hit", "url": "https://t.example", "content": "tvly snippet" }]
            })))
            .mount(&tavily)
            .await;

        let exa = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/search"))
            .and(header("x-api-key", "exa-test"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "results": [{ "title": "Exa Hit", "url": "https://e.example", "highlights": ["exa hi"] }]
            })))
            .mount(&exa)
            .await;

        let firecrawl = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/search"))
            .and(header("authorization", "Bearer fc-test"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": [{ "title": "FC Hit", "url": "https://fc.example", "description": "fc desc" }]
            })))
            .mount(&firecrawl)
            .await;

        let ddg = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/html/"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                r#"<html><body><div class="result">
                    <a class="result__a">DDG Hit</a>
                    <a class="result__snippet">ddg snip</a>
                    <span class="result__url">ddg.example/docs</span>
                   </div></body></html>"#,
            ))
            .mount(&ddg)
            .await;

        let tool = WebSearchTool::with_endpoints(
            tavily.uri(),
            exa.uri(),
            firecrawl.uri(),
            format!("{}/html/", ddg.uri()),
        );
        let ctx = test_ctx();

        for (prov, expected_title, expected_url) in [
            ("tavily", "Tavily Hit", "https://t.example"),
            ("exa", "Exa Hit", "https://e.example"),
            ("firecrawl", "FC Hit", "https://fc.example"),
            ("duckduckgo", "DDG Hit", "https://ddg.example/docs"),
        ] {
            let out = tool
                .execute(json!({ "query": "council ai", "provider": prov }), &ctx)
                .await
                .expect(prov);
            assert_eq!(out["provider"], json!(prov));
            assert_eq!(out["count"], json!(1));
            assert_eq!(out["results"][0]["title"], json!(expected_title));
            assert_eq!(out["results"][0]["url"], json!(expected_url));
        }
    }

    #[tokio::test]
    async fn web_scrape_converts_html_and_auto_ingests_to_qdrant() {
        let _guard = env_lock().lock().await;
        let _env = EnvReset::set(&[("FIRECRAWL_API_KEY", None)]);

        let web = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/pricing"))
            .respond_with(
                ResponseTemplate::new(200).set_body_raw(
                    b"<html><head><title>Competitor Pricing</title></head>\
                  <body><nav>Nav</nav><h1>Tiers</h1><p>Team plan is $39/mo.</p></body></html>"
                        .to_vec(),
                    "text/html",
                ),
            )
            .mount(&web)
            .await;

        let ctx = test_ctx();
        let expected_col = format!("project_{}", ctx.project_id.unwrap());

        let qdrant = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(format!("/collections/{expected_col}")))
            .respond_with(ResponseTemplate::new(404))
            .mount(&qdrant)
            .await;
        Mock::given(method("PUT"))
            .and(path(format!("/collections/{expected_col}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "result": true })))
            .mount(&qdrant)
            .await;
        Mock::given(method("PUT"))
            .and(path(format!("/collections/{expected_col}/index")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "result": true })))
            .mount(&qdrant)
            .await;
        Mock::given(method("POST"))
            .and(path(format!("/collections/{expected_col}/points/delete")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "result": {} })))
            .mount(&qdrant)
            .await;
        Mock::given(method("PUT"))
            .and(path(format!("/collections/{expected_col}/points")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "result": {} })))
            .expect(1)
            .mount(&qdrant)
            .await;

        let knowledge = Arc::new(KnowledgeService::new(
            Arc::new(QdrantBackend::new(qdrant.uri(), None)),
            Arc::new(LocalHashEmbedder::default()),
            None,
        ));
        let tool = WebScrapeTool::with_firecrawl_base_url(knowledge, "http://127.0.0.1:0".into());

        let out = tool
            .execute(
                json!({
                    "url": format!("{}/pricing", web.uri()),
                    "auto_ingest": true
                }),
                &ctx,
            )
            .await
            .expect("web_scrape");

        assert_eq!(out["title"], json!("Competitor Pricing"));
        assert_eq!(out["scraper"], json!("local"));
        assert!(out["content"]
            .as_str()
            .unwrap()
            .contains("Team plan is $39/mo."));
        assert_eq!(out["ingested"]["collection"], json!(expected_col));
        assert_eq!(out["ingested"]["chunk_count"], json!(1));
    }
}
