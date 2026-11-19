//! Text, Markdown, Code, and Page chunkers preserving citation coordinates.

use serde::{Deserialize, Serialize};

use crate::types::{DocumentChunk, SourceType};

/// Alias for an indexed chunk produced by the chunker.
pub type Chunk = DocumentChunk;

/// Pre-extracted page input (used for structured PDFs / Docling output).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PageInput {
    pub page: u32,
    pub text: String,
    #[serde(default)]
    pub bbox: Option<[f32; 4]>,
}

const CODE_MAX_LINES: usize = 80;
const CODE_OVERLAP_LINES: usize = 15;
const CODE_MAX_CHARS: usize = 4_000;

const TEXT_TARGET_CHARS: usize = 1_200;
const TEXT_OVERLAP_CHARS: usize = 150;
const HEADING_SPLIT_MIN_CHARS: usize = 200;

/// Split `content` into overlapping chunks tailored to `source_type`, preserving
/// exact 1-based line ranges and Markdown heading breadcrumbs.
pub fn chunk_text(content: &str, source_type: SourceType) -> Vec<Chunk> {
    if content.trim().is_empty() {
        return Vec::new();
    }
    match source_type {
        SourceType::Code => chunk_code(content),
        SourceType::Markdown | SourceType::Web | SourceType::Artifact | SourceType::Pdf => {
            chunk_markdown_or_prose(content, None, None)
        }
    }
}

/// Chunk pre-split pages (preserving `page` and optional `bbox` on every chunk).
pub fn chunk_pages(pages: &[PageInput]) -> Vec<Chunk> {
    let mut out = Vec::new();
    for p in pages {
        if p.text.trim().is_empty() {
            continue;
        }
        let mut page_chunks = chunk_markdown_or_prose(&p.text, Some(p.page), p.bbox);
        out.append(&mut page_chunks);
    }
    for (i, chunk) in out.iter_mut().enumerate() {
        chunk.chunk_index = i as u32;
    }
    out
}

fn chunk_code(content: &str) -> Vec<Chunk> {
    let lines: Vec<&str> = content.lines().collect();
    if lines.is_empty() {
        return Vec::new();
    }

    let mut chunks = Vec::new();
    let mut start = 0usize;

    while start < lines.len() {
        let mut end = start;
        let mut char_len = 0usize;
        while end < lines.len() && (end - start) < CODE_MAX_LINES {
            let line_len = lines[end].len() + 1;
            if end > start && char_len + line_len > CODE_MAX_CHARS {
                break;
            }
            char_len += line_len;
            end += 1;
        }

        let slice_text = lines[start..end].join("\n");
        if !slice_text.trim().is_empty() {
            chunks.push(Chunk {
                chunk_index: chunks.len() as u32,
                text: slice_text,
                page: None,
                line_start: Some((start + 1) as u32),
                line_end: Some(end as u32),
                section: None,
                bbox: None,
            });
        }

        if end >= lines.len() {
            break;
        }
        let step = (end - start).saturating_sub(CODE_OVERLAP_LINES).max(1);
        start += step;
    }

    chunks
}

fn chunk_markdown_or_prose(
    content: &str,
    page: Option<u32>,
    bbox: Option<[f32; 4]>,
) -> Vec<Chunk> {
    let lines: Vec<&str> = content.lines().collect();
    if lines.is_empty() {
        return Vec::new();
    }

    let mut chunks = Vec::new();
    let mut heading_stack: Vec<(usize, String)> = Vec::new();
    let mut in_fence = false;

    let mut buf: Vec<(usize, &str)> = Vec::new();
    let mut buf_chars = 0usize;
    let mut active_section: Option<String> = None;

    for (idx, &line) in lines.iter().enumerate() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
        }

        if !in_fence {
            if let Some((level, heading_text)) = parse_atx_heading(trimmed) {
                if !buf.is_empty() && buf_chars >= HEADING_SPLIT_MIN_CHARS {
                    flush_prose_chunk(&buf, page, bbox, active_section.clone(), &mut chunks);
                    buf.clear();
                    buf_chars = 0;
                }
                while heading_stack.last().is_some_and(|(l, _)| *l >= level) {
                    heading_stack.pop();
                }
                heading_stack.push((level, format!("{} {}", "#".repeat(level), heading_text)));
                active_section = Some(
                    heading_stack
                        .iter()
                        .map(|(_, h)| h.as_str())
                        .collect::<Vec<_>>()
                        .join(" > "),
                );
            }
        }

        let added = line.len() + 1;
        if !buf.is_empty() && buf_chars + added > TEXT_TARGET_CHARS {
            flush_prose_chunk(&buf, page, bbox, active_section.clone(), &mut chunks);
            buf = take_overlap_lines(&buf, TEXT_OVERLAP_CHARS);
            buf_chars = buf.iter().map(|(_, s)| s.len() + 1).sum();
        }

        buf.push((idx + 1, line));
        buf_chars += added;
    }

    if !buf.is_empty() {
        flush_prose_chunk(&buf, page, bbox, active_section, &mut chunks);
    }

    chunks
}

fn parse_atx_heading(trimmed: &str) -> Option<(usize, &str)> {
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if (1..=6).contains(&hashes) {
        let rest = &trimmed[hashes..];
        if rest.starts_with(' ') || rest.starts_with('\t') {
            let title = rest.trim().trim_end_matches('#').trim();
            if !title.is_empty() {
                return Some((hashes, title));
            }
        }
    }
    None
}

fn take_overlap_lines<'a>(buf: &[(usize, &'a str)], target_chars: usize) -> Vec<(usize, &'a str)> {
    let mut acc = 0usize;
    let mut overlap = Vec::new();
    for &(line_no, text) in buf.iter().rev() {
        let len = text.len() + 1;
        if !overlap.is_empty() && acc + len > target_chars {
            break;
        }
        overlap.push((line_no, text));
        acc += len;
        if acc >= target_chars {
            break;
        }
    }
    overlap.reverse();
    overlap
}

fn flush_prose_chunk(
    buf: &[(usize, &str)],
    page: Option<u32>,
    bbox: Option<[f32; 4]>,
    section: Option<String>,
    chunks: &mut Vec<Chunk>,
) {
    let text = buf
        .iter()
        .map(|(_, s)| *s)
        .collect::<Vec<_>>()
        .join("\n");
    if text.trim().is_empty() {
        return;
    }
    let line_start = buf.first().map(|(n, _)| *n as u32);
    let line_end = buf.last().map(|(n, _)| *n as u32);
    chunks.push(Chunk {
        chunk_index: chunks.len() as u32,
        text,
        page,
        line_start,
        line_end,
        section,
        bbox,
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_content_returns_no_chunks() {
        assert!(chunk_text("   \n\t ", SourceType::Markdown).is_empty());
        assert!(chunk_text("", SourceType::Code).is_empty());
    }

    #[test]
    fn markdown_preserves_heading_breadcrumbs_and_lines() {
        let mut md = String::from("# Market Research\n\n");
        md.push_str(&"Competitor analysis detail sentence. ".repeat(15));
        md.push_str("\n\n## Pricing Tiers\n\nStarter is $19/mo.\nEnterprise is custom.\n");

        let chunks = chunk_text(&md, SourceType::Markdown);
        assert!(chunks.len() >= 2, "expected heading split, got {}", chunks.len());
        assert_eq!(chunks[0].section.as_deref(), Some("# Market Research"));
        assert_eq!(chunks[0].line_start, Some(1));
        assert_eq!(
            chunks[1].section.as_deref(),
            Some("# Market Research > ## Pricing Tiers")
        );
        assert!(chunks[1].text.contains("Starter is $19/mo."));
    }

    #[test]
    fn code_chunker_tracks_line_ranges_and_overlap() {
        let code: String = (1..=100)
            .map(|i| format!("pub fn f_{i}() -> usize {{ {i} }}"))
            .collect::<Vec<_>>()
            .join("\n");

        let chunks = chunk_text(&code, SourceType::Code);
        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks[0].line_start, Some(1));
        assert_eq!(chunks[0].line_end, Some(80));
        // Second chunk overlaps by 15 lines: starts at 80 - 15 + 1 = 66.
        assert_eq!(chunks[1].line_start, Some(66));
        assert_eq!(chunks[1].line_end, Some(100));
    }

    #[test]
    fn chunk_pages_sets_page_and_sequential_indices() {
        let pages = vec![
            PageInput {
                page: 1,
                text: "Page one text".into(),
                bbox: Some([10.0, 20.0, 300.0, 400.0]),
            },
            PageInput {
                page: 2,
                text: "Page two text".into(),
                bbox: None,
            },
        ];
        let chunks = chunk_pages(&pages);
        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks[0].chunk_index, 0);
        assert_eq!(chunks[0].page, Some(1));
        assert_eq!(chunks[0].bbox, Some([10.0, 20.0, 300.0, 400.0]));
        assert_eq!(chunks[1].chunk_index, 1);
        assert_eq!(chunks[1].page, Some(2));
    }
}
