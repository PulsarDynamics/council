//! Pure Rust sparse BM25 term-frequency tokenizer for Qdrant sparse vectors.
//!
//! Produces deterministic, sorted, unique `(index, tf_weight)` pairs that pair
//! with Qdrant's server-side `modifier = "idf"` weighting.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Qdrant sparse vector representation (strictly ascending unique `indices`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SparseVector {
    pub indices: Vec<u32>,
    pub values: Vec<f32>,
}

/// Tokenize `text` into a sublinear BM25-TF sparse vector.
pub fn tokenize_sparse(text: &str) -> SparseVector {
    let mut tf_counts: BTreeMap<u32, u32> = BTreeMap::new();

    for token in extract_tokens(text) {
        if token.len() < 2 || is_stopword(&token) {
            continue;
        }
        let idx = fnv1a_32(&token);
        *tf_counts.entry(idx).or_insert(0) += 1;
    }

    let mut indices = Vec::with_capacity(tf_counts.len());
    let mut values = Vec::with_capacity(tf_counts.len());
    for (idx, count) in tf_counts {
        indices.push(idx);
        // Sublinear TF: 1 + ln(tf), paired with Qdrant server-side IDF.
        values.push(1.0 + (count as f32).ln());
    }

    SparseVector { indices, values }
}

/// Split text into lowercased alphanumeric tokens, also breaking `snake_case`
/// and `camelCase` identifiers into sub-tokens while preserving the full token.
pub(crate) fn extract_tokens(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();

    for ch in text.chars() {
        if ch.is_alphanumeric() {
            current.push(ch);
        } else if !current.is_empty() {
            push_identifier_parts(&current, &mut out);
            current.clear();
        }
    }
    if !current.is_empty() {
        push_identifier_parts(&current, &mut out);
    }

    out
}

fn push_identifier_parts(raw: &str, out: &mut Vec<String>) {
    let lower = raw.to_ascii_lowercase();
    out.push(lower.clone());

    // Split camelCase boundaries (e.g., `KnowledgeBackend` -> `knowledge`, `backend`).
    let mut sub = String::new();
    let mut prev_lower = false;
    for ch in raw.chars() {
        if ch.is_uppercase() && prev_lower && !sub.is_empty() {
            let part = sub.to_ascii_lowercase();
            if part != lower {
                out.push(part);
            }
            sub.clear();
        }
        prev_lower = ch.is_lowercase() || ch.is_ascii_digit();
        sub.push(ch);
    }
    if !sub.is_empty() {
        let part = sub.to_ascii_lowercase();
        if part != lower {
            out.push(part);
        }
    }
}

pub(crate) fn fnv1a_32(s: &str) -> u32 {
    const OFFSET: u32 = 2_166_136_261;
    const PRIME: u32 = 16_777_619;
    let mut hash = OFFSET;
    for b in s.as_bytes() {
        hash ^= u32::from(*b);
        hash = hash.wrapping_mul(PRIME);
    }
    hash
}

fn is_stopword(token: &str) -> bool {
    matches!(
        token,
        "a" | "an"
            | "and"
            | "are"
            | "as"
            | "at"
            | "be"
            | "by"
            | "for"
            | "from"
            | "has"
            | "he"
            | "in"
            | "is"
            | "it"
            | "its"
            | "of"
            | "on"
            | "or"
            | "that"
            | "the"
            | "to"
            | "was"
            | "were"
            | "will"
            | "with"
            | "this"
            | "they"
            | "their"
            | "but"
            | "not"
            | "have"
            | "had"
            | "you"
            | "we"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sparse_filters_stopwords_and_is_sorted_unique() {
        let sv = tokenize_sparse("The QdrantBackend handles QdrantBackend hybrid search and RRF!");
        assert!(!sv.indices.is_empty());
        assert_eq!(sv.indices.len(), sv.values.len());
        // Strictly ascending unique indices.
        for pair in sv.indices.windows(2) {
            assert!(pair[0] < pair[1], "indices must be strictly ascending");
        }
        // Stopword "the" / "and" omitted, repeated "qdrantbackend" has tf > 1.
        let single = tokenize_sparse("qdrantbackend");
        let repeated = tokenize_sparse("qdrantbackend qdrantbackend");
        assert_eq!(single.indices, repeated.indices);
        let idx = fnv1a_32("qdrantbackend");
        let pos_single = single.indices.iter().position(|&i| i == idx).unwrap();
        let pos_rep = repeated.indices.iter().position(|&i| i == idx).unwrap();
        assert!(repeated.values[pos_rep] > single.values[pos_single]);
        assert!(tokenize_sparse("the and of in").indices.is_empty());
    }
}
