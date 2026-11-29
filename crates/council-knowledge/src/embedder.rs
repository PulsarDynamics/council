//! Dense vector embedding providers.
//!
//! Ships a zero-cost deterministic [`LocalHashEmbedder`] by default and an
//! OpenAI-compatible [`HttpEmbedder`] supporting free local Ollama, TEI,
//! OpenAI, and OpenRouter endpoints.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use reqwest::Client;
use serde::Deserialize;
use serde_json::json;

use crate::error::KnowledgeError;
use crate::sparse::{extract_tokens, fnv1a_32};

const USER_AGENT: &str = concat!("council-knowledge/", env!("CARGO_PKG_VERSION"));
const DEFAULT_LOCAL_DIM: usize = 384;

/// Produces fixed-dimension dense vector embeddings for text chunks and queries.
#[async_trait]
pub trait Embedder: Send + Sync {
    /// Human-readable provider/model identifier.
    fn name(&self) -> &str;

    /// Output vector dimensionality.
    fn dimensions(&self) -> usize;

    /// Embed a batch of texts in order.
    async fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, KnowledgeError>;
}

/// Zero-cost local feature-hashing embedder (word unigrams + bigrams + char trigrams).
#[derive(Debug, Clone)]
pub struct LocalHashEmbedder {
    dim: usize,
}

impl Default for LocalHashEmbedder {
    fn default() -> Self {
        Self::new(DEFAULT_LOCAL_DIM)
    }
}

impl LocalHashEmbedder {
    /// Create a local feature-hashing embedder with `dim` dimensions.
    pub fn new(dim: usize) -> Self {
        Self { dim: dim.max(32) }
    }

    fn embed_one(&self, text: &str) -> Vec<f32> {
        let mut vec = vec![0.0_f32; self.dim];
        let tokens = extract_tokens(text);

        // Word unigrams
        for tok in &tokens {
            if tok.len() < 2 {
                continue;
            }
            add_hashed_feature(&mut vec, &format!("u:{tok}"), 1.5);

            // Character trigrams capture morphological / typo overlap.
            let padded = format!("^{tok}$");
            let chars: Vec<char> = padded.chars().collect();
            for win in chars.windows(3) {
                let trigram: String = win.iter().collect();
                add_hashed_feature(&mut vec, &format!("c:{trigram}"), 0.5);
            }
        }

        // Word bigrams
        for pair in tokens.windows(2) {
            add_hashed_feature(&mut vec, &format!("b:{}_{}", pair[0], pair[1]), 1.0);
        }

        l2_normalize(&mut vec);
        vec
    }
}

fn add_hashed_feature(vec: &mut [f32], feature: &str, weight: f32) {
    let h1 = fnv1a_32(feature);
    let h2 = fnv1a_32(&format!("{feature}#sign"));
    let idx = (h1 as usize) % vec.len();
    let sign = if (h2 & 1) == 0 { 1.0 } else { -1.0 };
    vec[idx] += sign * weight;
}

fn l2_normalize(vec: &mut [f32]) {
    let norm = vec.iter().map(|v| v * v).sum::<f32>().sqrt();
    if norm > 0.0 {
        for v in vec.iter_mut() {
            *v /= norm;
        }
    } else if let Some(first) = vec.first_mut() {
        // Ensure cosine distance queries never receive an all-zero vector.
        *first = 1.0;
    }
}

#[async_trait]
impl Embedder for LocalHashEmbedder {
    fn name(&self) -> &str {
        "local-hash"
    }

    fn dimensions(&self) -> usize {
        self.dim
    }

    async fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, KnowledgeError> {
        Ok(texts.iter().map(|t| self.embed_one(t)).collect())
    }
}

/// OpenAI-compatible `/v1/embeddings` HTTP client (works with Ollama, TEI, OpenAI, OpenRouter).
#[derive(Debug, Clone)]
pub struct HttpEmbedder {
    base_url: String,
    model: String,
    api_key: String,
    dim: usize,
    http: Client,
}

impl HttpEmbedder {
    /// Construct an HTTP embedder targeting `{base_url}/embeddings`.
    pub fn new(
        base_url: impl Into<String>,
        model: impl Into<String>,
        api_key: impl Into<String>,
        dim: usize,
    ) -> Self {
        let base_url = base_url.into().trim_end_matches('/').to_string();
        let http = Client::builder()
            .user_agent(USER_AGENT)
            .timeout(Duration::from_secs(60))
            .build()
            .expect("reqwest client");
        Self {
            base_url,
            model: model.into(),
            api_key: api_key.into(),
            dim,
            http,
        }
    }
}

#[derive(Debug, Deserialize)]
struct EmbeddingsResponse {
    data: Vec<EmbeddingItem>,
}

#[derive(Debug, Deserialize)]
struct EmbeddingItem {
    index: usize,
    embedding: Vec<f32>,
}

#[async_trait]
impl Embedder for HttpEmbedder {
    fn name(&self) -> &str {
        &self.model
    }

    fn dimensions(&self) -> usize {
        self.dim
    }

    async fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, KnowledgeError> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }

        let url = format!("{}/embeddings", self.base_url);
        let body = json!({
            "model": self.model,
            "input": texts,
        });

        let mut req = self.http.post(&url).json(&body);
        if !self.api_key.is_empty() {
            req = req.bearer_auth(&self.api_key);
        }

        let resp = req.send().await?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(KnowledgeError::Embedder(format!(
                "POST {url} failed with {status}: {text}"
            )));
        }

        let mut parsed: EmbeddingsResponse = resp.json().await?;
        parsed.data.sort_by_key(|item| item.index);
        if parsed.data.len() != texts.len() {
            return Err(KnowledgeError::Embedder(format!(
                "expected {} embeddings, got {}",
                texts.len(),
                parsed.data.len()
            )));
        }

        let mut out = Vec::with_capacity(parsed.data.len());
        for item in parsed.data {
            if item.embedding.len() != self.dim {
                return Err(KnowledgeError::Embedder(format!(
                    "expected embedding dimension {}, got {}",
                    self.dim,
                    item.embedding.len()
                )));
            }
            out.push(item.embedding);
        }

        Ok(out)
    }
}

/// Build the default [`Embedder`] from `COUNCIL_EMBEDDING_*` environment variables.
pub fn embedder_from_env() -> Arc<dyn Embedder> {
    let provider = std::env::var("COUNCIL_EMBEDDING_PROVIDER")
        .unwrap_or_else(|_| "local".to_string())
        .trim()
        .to_ascii_lowercase();

    match provider.as_str() {
        "ollama" => {
            let url = env_non_empty("COUNCIL_EMBEDDING_URL")
                .unwrap_or_else(|| "http://127.0.0.1:11434/v1".to_string());
            let model = env_non_empty("COUNCIL_EMBEDDING_MODEL")
                .unwrap_or_else(|| "nomic-embed-text".to_string());
            let dim = env_usize("COUNCIL_EMBEDDING_DIM").unwrap_or(768);
            let key = env_non_empty("COUNCIL_EMBEDDING_API_KEY").unwrap_or_default();
            Arc::new(HttpEmbedder::new(url, model, key, dim))
        }
        "openai" => {
            let url = env_non_empty("COUNCIL_EMBEDDING_URL")
                .unwrap_or_else(|| "https://api.openai.com/v1".to_string());
            let model = env_non_empty("COUNCIL_EMBEDDING_MODEL")
                .unwrap_or_else(|| "text-embedding-3-small".to_string());
            let dim = env_usize("COUNCIL_EMBEDDING_DIM").unwrap_or(1536);
            let key = env_non_empty("COUNCIL_EMBEDDING_API_KEY")
                .or_else(|| env_non_empty("OPENAI_API_KEY"))
                .unwrap_or_default();
            Arc::new(HttpEmbedder::new(url, model, key, dim))
        }
        "custom" => {
            let url = env_non_empty("COUNCIL_EMBEDDING_URL")
                .unwrap_or_else(|| "http://127.0.0.1:11434/v1".to_string());
            let model = env_non_empty("COUNCIL_EMBEDDING_MODEL")
                .unwrap_or_else(|| "nomic-embed-text".to_string());
            let dim = env_usize("COUNCIL_EMBEDDING_DIM").unwrap_or(768);
            let key = env_non_empty("COUNCIL_EMBEDDING_API_KEY").unwrap_or_default();
            Arc::new(HttpEmbedder::new(url, model, key, dim))
        }
        _ => {
            let dim = env_usize("COUNCIL_EMBEDDING_DIM").unwrap_or(DEFAULT_LOCAL_DIM);
            Arc::new(LocalHashEmbedder::new(dim))
        }
    }
}

fn env_non_empty(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty())
}

fn env_usize(name: &str) -> Option<usize> {
    std::env::var(name).ok().and_then(|v| v.trim().parse().ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn cosine(a: &[f32], b: &[f32]) -> f32 {
        a.iter().zip(b.iter()).map(|(x, y)| x * y).sum()
    }

    #[tokio::test]
    async fn local_hash_embedder_is_deterministic_unit_norm_and_semantic() {
        let emb = LocalHashEmbedder::default();
        assert_eq!(emb.dimensions(), 384);

        let inputs = vec![
            "Qdrant hybrid vector search with BM25".to_string(),
            "Qdrant vector search using BM25 sparse".to_string(),
            "Chocolate cake baking recipe with flour".to_string(),
        ];
        let out1 = emb.embed_batch(&inputs).await.unwrap();
        let out2 = emb.embed_batch(&inputs).await.unwrap();
        assert_eq!(out1, out2);

        for v in &out1 {
            let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
            assert!((norm - 1.0).abs() < 1e-4, "expected unit norm, got {norm}");
        }

        let sim_related = cosine(&out1[0], &out1[1]);
        let sim_unrelated = cosine(&out1[0], &out1[2]);
        assert!(
            sim_related > sim_unrelated,
            "expected related similarity ({sim_related}) > unrelated ({sim_unrelated})"
        );
    }

    #[tokio::test]
    async fn http_embedder_parses_openai_compatible_response() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/embeddings"))
            .and(header("authorization", "Bearer sk-test"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": [
                    { "index": 1, "embedding": [0.0, 1.0, 0.0, 0.0] },
                    { "index": 0, "embedding": [1.0, 0.0, 0.0, 0.0] }
                ]
            })))
            .mount(&server)
            .await;

        let emb = HttpEmbedder::new(server.uri(), "test-model", "sk-test", 4);
        let out = emb
            .embed_batch(&["first".into(), "second".into()])
            .await
            .expect("embed_batch");
        assert_eq!(
            out,
            vec![vec![1.0, 0.0, 0.0, 0.0], vec![0.0, 1.0, 0.0, 0.0]]
        );
    }
}
