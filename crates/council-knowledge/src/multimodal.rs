//! Client for the optional Python Docling + ColBERT multimodal sidecar.

use std::time::Duration;

use reqwest::{multipart, Client};
use serde::{Deserialize, Serialize};

use crate::chunker::PageInput;
use crate::error::KnowledgeError;

const USER_AGENT: &str = concat!("council-knowledge/", env!("CARGO_PKG_VERSION"));
const DEFAULT_MULTIVECTOR_DIM: usize = 128;

/// Structured document returned by the sidecar's `/parse` endpoint.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ParsedDocument {
    pub title: String,
    pub pages: Vec<PageInput>,
    pub markdown: String,
}

/// HTTP client talking to `services/ingest` (`COUNCIL_INGEST_URL`).
#[derive(Debug, Clone)]
pub struct IngestSidecarClient {
    base_url: String,
    multivector_dim: usize,
    http: Client,
}

impl IngestSidecarClient {
    /// Construct a client targeting `base_url` with expected token embedding `multivector_dim`.
    pub fn new(base_url: impl Into<String>, multivector_dim: usize) -> Self {
        let base_url = base_url.into().trim_end_matches('/').to_string();
        let http = Client::builder()
            .user_agent(USER_AGENT)
            .timeout(Duration::from_secs(120))
            .build()
            .expect("reqwest client");
        Self {
            base_url,
            multivector_dim: multivector_dim.max(1),
            http,
        }
    }

    /// Build a client from `COUNCIL_INGEST_URL` and `COUNCIL_MULTIVECTOR_DIM`.
    /// Returns `None` when `COUNCIL_INGEST_URL` is unset or empty.
    pub fn from_env() -> Option<Self> {
        let url = std::env::var("COUNCIL_INGEST_URL")
            .ok()
            .filter(|u| !u.trim().is_empty())?;
        let dim = std::env::var("COUNCIL_MULTIVECTOR_DIM")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .unwrap_or(DEFAULT_MULTIVECTOR_DIM);
        Some(Self::new(url, dim))
    }

    /// Expected token vector dimensionality for Qdrant's `"colbert"` named vector.
    pub fn multivector_dim(&self) -> usize {
        self.multivector_dim
    }

    /// Check whether the sidecar `/health` endpoint responds with 2xx.
    pub async fn health(&self) -> bool {
        let url = format!("{}/health", self.base_url);
        match self.http.get(&url).send().await {
            Ok(resp) => resp.status().is_success(),
            Err(_) => false,
        }
    }

    /// Upload a binary/rich document (`bytes`) to `POST /parse` for Docling OCR & layout parsing.
    pub async fn parse_document(
        &self,
        filename: &str,
        content_type: &str,
        bytes: Vec<u8>,
    ) -> Result<ParsedDocument, KnowledgeError> {
        let url = format!("{}/parse", self.base_url);
        let mime = safe_mime(content_type);
        let part = multipart::Part::bytes(bytes)
            .file_name(filename.to_string())
            .mime_str(mime)?;
        let form = multipart::Form::new().part("file", part);

        let resp = self.http.post(&url).multipart(form).send().await?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(KnowledgeError::Embedder(format!(
                "sidecar POST {url} failed with {status}: {text}"
            )));
        }

        let parsed: ParsedDocument = resp.json().await?;
        Ok(parsed)
    }

    /// Encode `texts` into per-token multi-vector matrices via `POST /encode/multivector`.
    pub async fn encode_multivector(
        &self,
        texts: &[String],
    ) -> Result<Vec<Vec<Vec<f32>>>, KnowledgeError> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        let url = format!("{}/encode/multivector", self.base_url);
        let resp = self
            .http
            .post(&url)
            .json(&serde_json::json!({ "texts": texts }))
            .send()
            .await?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(KnowledgeError::Embedder(format!(
                "sidecar POST {url} failed with {status}: {text}"
            )));
        }

        let parsed: EncodeMultiVectorResponse = resp.json().await?;
        if parsed.vectors.len() != texts.len() {
            return Err(KnowledgeError::Embedder(format!(
                "sidecar returned {} multi-vectors for {} inputs",
                parsed.vectors.len(),
                texts.len()
            )));
        }
        Ok(parsed.vectors)
    }
}

fn safe_mime(content_type: &str) -> &str {
    let trimmed = content_type.trim();
    if let Some((kind, sub)) = trimmed.split_once('/') {
        if !kind.is_empty()
            && !sub.is_empty()
            && !trimmed.contains(char::is_whitespace)
            && !trimmed.contains(';')
        {
            return trimmed;
        }
    }
    "application/octet-stream"
}

#[derive(Debug, Deserialize)]
struct EncodeMultiVectorResponse {
    vectors: Vec<Vec<Vec<f32>>>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn parse_document_posts_multipart_and_decodes_pages() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/parse"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "title": "Pitch Deck",
                "markdown": "# Slide 1\nRevenue $1M",
                "pages": [
                    { "page": 1, "text": "# Slide 1\nRevenue $1M", "bbox": [0.0, 0.0, 612.0, 792.0] }
                ]
            })))
            .expect(1)
            .mount(&server)
            .await;

        let client = IngestSidecarClient::new(server.uri(), 128);
        let parsed = client
            .parse_document("deck.pdf", "application/pdf", b"%PDF-1.4".to_vec())
            .await
            .expect("parse_document");
        assert_eq!(parsed.title, "Pitch Deck");
        assert_eq!(parsed.pages.len(), 1);
        assert_eq!(parsed.pages[0].page, 1);
    }

    #[tokio::test]
    async fn encode_multivector_parses_vectors_and_handles_http_errors() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/encode/multivector"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "vectors": [
                    [[1.0, 0.0], [0.0, 1.0]]
                ]
            })))
            .up_to_n_times(1)
            .mount(&server)
            .await;

        let client = IngestSidecarClient::new(server.uri(), 2);
        let out = client
            .encode_multivector(&["hello world".into()])
            .await
            .expect("encode_multivector");
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].len(), 2);

        Mock::given(method("POST"))
            .and(path("/encode/multivector"))
            .respond_with(ResponseTemplate::new(503).set_body_string("model loading"))
            .mount(&server)
            .await;

        let err = client
            .encode_multivector(&["retry".into()])
            .await
            .unwrap_err();
        assert!(matches!(err, KnowledgeError::Embedder(msg) if msg.contains("503")));
    }
}
