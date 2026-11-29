//! Error types for `council-knowledge`.

/// Errors returned by chunking, embedding, Qdrant retrieval, or metadata sync.
#[derive(Debug, thiserror::Error)]
pub enum KnowledgeError {
    /// HTTP transport failure talking to Qdrant or an embedding endpoint.
    #[error("HTTP error: {0}")]
    Http(#[from] reqwest::Error),

    /// JSON serialization/deserialization error.
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    /// PostgreSQL metadata store failure.
    #[error("store error: {0}")]
    Store(#[from] council_store::StoreError),

    /// Error response returned by Qdrant.
    #[error("qdrant error: {0}")]
    Qdrant(String),

    /// Error returned by an embedding provider.
    #[error("embedder error: {0}")]
    Embedder(String),

    /// Existing Qdrant collection has a different dense vector dimension.
    #[error(
        "collection '{collection}' vector dimension mismatch: expected {expected}, found {actual}"
    )]
    DimensionMismatch {
        collection: String,
        expected: usize,
        actual: usize,
    },

    /// Caller provided empty or invalid input.
    #[error("invalid input: {0}")]
    InvalidInput(String),
}
