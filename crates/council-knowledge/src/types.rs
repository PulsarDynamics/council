//! Shared domain types for document ingestion, search, and auditable citations.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Classification of an indexed knowledge source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceType {
    Web,
    Pdf,
    Markdown,
    Code,
    Artifact,
}

impl SourceType {
    /// Canonical lowercase string stored in Postgres and Qdrant payloads.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Web => "web",
            Self::Pdf => "pdf",
            Self::Markdown => "markdown",
            Self::Code => "code",
            Self::Artifact => "artifact",
        }
    }

    /// Parse a case-insensitive source type string.
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "web" => Some(Self::Web),
            "pdf" => Some(Self::Pdf),
            "markdown" | "md" => Some(Self::Markdown),
            "code" => Some(Self::Code),
            "artifact" => Some(Self::Artifact),
            _ => None,
        }
    }
}

/// Auditable source trace attached to every retrieved chunk.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Citation {
    pub doc_id: Uuid,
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
}

/// A ranked search hit returned by [`crate::KnowledgeService::search`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchHit {
    pub score: f32,
    pub text: String,
    pub citation: Citation,
    pub ingested_by: String,
    pub ingested_at: DateTime<Utc>,
}

/// Optional payload filter applied to hybrid search queries.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SearchFilter {
    #[serde(default)]
    pub source_type: Option<SourceType>,
    #[serde(default)]
    pub doc_id: Option<Uuid>,
    #[serde(default)]
    pub ingested_by: Option<String>,
}

/// Request to chunk, embed, and index a document into a collection.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IngestRequest {
    pub collection: String,
    #[serde(default)]
    pub project_id: Option<Uuid>,
    #[serde(default)]
    pub session_id: Option<Uuid>,
    pub source_type: SourceType,
    pub source_uri: String,
    pub title: String,
    pub content: String,
    #[serde(default)]
    pub metadata: serde_json::Value,
    pub ingested_by: String,
}

/// Outcome of an ingestion call.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IngestResult {
    pub doc_id: Uuid,
    pub collection: String,
    pub source_uri: String,
    pub chunk_count: usize,
    pub skipped_unchanged: bool,
}

/// One indexed slice of a document with positional citation metadata.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DocumentChunk {
    pub chunk_index: u32,
    pub text: String,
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
}

/// High-level catalog entry for a document indexed in a collection.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceSummary {
    pub doc_id: Uuid,
    pub title: String,
    pub source_uri: String,
    pub source_type: SourceType,
    pub chunk_count: usize,
    pub ingested_by: String,
    pub ingested_at: DateTime<Utc>,
}
