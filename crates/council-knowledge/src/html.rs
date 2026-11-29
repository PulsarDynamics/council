//! Lightweight HTML-to-Markdown extractor shared by file ingestion and web scraping.

use scraper::node::Node;
use scraper::{ElementRef, Html, Selector};

/// Extract an optional `<title>` and clean Markdown body from raw HTML.
///
/// Strips boilerplate containers (`script`, `style`, `noscript`, `svg`,
/// `nav`, `footer`, `header`) and preserves headings, lists, code blocks,
/// and simple tables.
pub fn html_to_markdown(html: &str) -> (Option<String>, String) {
    let doc = Html::parse_document(html);

    let title = Selector::parse("title")
        .ok()
        .and_then(|sel| doc.select(&sel).next())
        .map(|el| normalize_inline(&el.text().collect::<String>()))
        .filter(|t| !t.is_empty());

    let root = Selector::parse("body")
        .ok()
        .and_then(|sel| doc.select(&sel).next())
        .unwrap_or_else(|| doc.root_element());

    let mut out = String::new();
    render_element(root, &mut out, false);

    (title, collapse_blank_lines(&out))
}

fn render_element(el: ElementRef<'_>, out: &mut String, in_pre: bool) {
    let tag = el.value().name();
    if is_ignored_tag(tag) {
        return;
    }

    match tag {
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
            let level = tag[1..].parse::<usize>().unwrap_or(1);
            ensure_block_break(out);
            out.push_str(&"#".repeat(level));
            out.push(' ');
            render_children(el, out, false);
            ensure_block_break(out);
        }
        "pre" => {
            ensure_block_break(out);
            out.push_str("```\n");
            let mut code_buf = String::new();
            render_children(el, &mut code_buf, true);
            out.push_str(code_buf.trim_matches('\n'));
            out.push_str("\n```\n\n");
        }
        "li" => {
            ensure_line_break(out);
            out.push_str("- ");
            render_children(el, out, false);
            ensure_line_break(out);
        }
        "tr" => {
            let mut cells = Vec::new();
            for child in el.children() {
                if let Some(cell_el) = ElementRef::wrap(child) {
                    if matches!(cell_el.value().name(), "th" | "td") {
                        let mut cell_buf = String::new();
                        render_children(cell_el, &mut cell_buf, false);
                        cells.push(cell_buf.trim().replace('\n', " "));
                    }
                }
            }
            if !cells.is_empty() {
                ensure_line_break(out);
                out.push_str("| ");
                out.push_str(&cells.join(" | "));
                out.push_str(" |\n");
            }
        }
        "br" => out.push('\n'),
        "p" | "div" | "section" | "article" | "blockquote" | "ul" | "ol" | "table" => {
            ensure_block_break(out);
            render_children(el, out, in_pre);
            ensure_block_break(out);
        }
        _ => render_children(el, out, in_pre),
    }
}

fn render_children(el: ElementRef<'_>, out: &mut String, in_pre: bool) {
    for child in el.children() {
        match child.value() {
            Node::Text(t) => {
                if in_pre {
                    out.push_str(&t.text);
                } else {
                    let norm = normalize_inline(&t.text);
                    if !norm.is_empty() {
                        if needs_space(out) {
                            out.push(' ');
                        }
                        out.push_str(&norm);
                    }
                }
            }
            Node::Element(_) => {
                if let Some(child_el) = ElementRef::wrap(child) {
                    render_element(child_el, out, in_pre);
                }
            }
            _ => {}
        }
    }
}

fn is_ignored_tag(tag: &str) -> bool {
    matches!(
        tag,
        "script" | "style" | "noscript" | "svg" | "nav" | "footer" | "header"
    )
}

fn normalize_inline(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn needs_space(out: &str) -> bool {
    out.chars()
        .last()
        .is_some_and(|c| !c.is_whitespace() && c != '(' && c != '[')
}

fn ensure_line_break(out: &mut String) {
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
}

fn ensure_block_break(out: &mut String) {
    if out.is_empty() || out.ends_with("\n\n") {
        return;
    }
    if out.ends_with('\n') {
        out.push('\n');
    } else {
        out.push_str("\n\n");
    }
}

fn collapse_blank_lines(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut blank_run = 0usize;
    for line in s.lines() {
        let trimmed = line.trim_end();
        if trimmed.is_empty() {
            blank_run += 1;
            if blank_run <= 1 && !out.is_empty() {
                out.push('\n');
            }
        } else {
            blank_run = 0;
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(trimmed);
        }
    }
    out.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn html_to_markdown_extracts_title_headings_lists_and_strips_noise() {
        let html = r#"
        <html>
          <head><title>  Acme Pricing  </title><style>body { color: red; }</style></head>
          <body>
            <nav><a href="/">Home</a></nav>
            <main>
              <h1>Plans</h1>
              <p>Choose a tier below.</p>
              <ul>
                <li>Starter: $19/mo</li>
                <li>Pro: $49/mo</li>
              </ul>
              <table>
                <tr><th>Tier</th><th>Quota</th></tr>
                <tr><td>Pro</td><td>100k chunks</td></tr>
              </table>
              <pre>curl https://api.acme.dev/health</pre>
            </main>
            <footer>Copyright 2026</footer>
            <script>console.log("ignore me")</script>
          </body>
        </html>
        "#;

        let (title, md) = html_to_markdown(html);
        assert_eq!(title.as_deref(), Some("Acme Pricing"));
        assert!(md.contains("# Plans"), "got:\n{md}");
        assert!(md.contains("Choose a tier below."), "got:\n{md}");
        assert!(md.contains("- Starter: $19/mo"), "got:\n{md}");
        assert!(md.contains("| Tier | Quota |"), "got:\n{md}");
        assert!(md.contains("| Pro | 100k chunks |"), "got:\n{md}");
        assert!(
            md.contains("```\ncurl https://api.acme.dev/health\n```"),
            "got:\n{md}"
        );
        assert!(!md.contains("Home"));
        assert!(!md.contains("Copyright 2026"));
        assert!(!md.contains("ignore me"));
        assert!(!md.contains("color: red"));
    }
}
