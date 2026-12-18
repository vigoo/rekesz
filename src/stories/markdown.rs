//! XSS-hardened pure-Rust Markdown-to-HTML renderer for story prose blocks.
//!
//! Raw HTML is always escaped; inline links only permit safe schemes (`http://`,
//! `https://`, `mailto:`, or root/relative paths without protocol injection).

/// Escapes HTML text and attribute values strictly.
pub fn escape_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Escapes XML 1.0 text/attribute content (for Atom/RSS `feed.xml`), stripping
/// illegal XML 1.0 C0 control characters.
pub fn escape_xml(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        let code = ch as u32;
        if (code < 0x20 && !matches!(ch, '\t' | '\n' | '\r'))
            || ch == '\u{FFFE}'
            || ch == '\u{FFFF}'
        {
            continue;
        }
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Renders story prose Markdown to safe semantic HTML.
pub fn render_markdown_to_html(input: &str) -> String {
    let mut out = String::new();
    let normalized = input.replace("\r\n", "\n");
    render_markdown_lines(&normalized, &mut out);
    out
}

fn render_markdown_lines(normalized: &str, out: &mut String) {
    let lines: Vec<&str> = normalized.split('\n').collect();
    let mut i = 0usize;

    while i < lines.len() {
        let trimmed = lines[i].trim();
        if trimmed.is_empty() {
            i += 1;
            continue;
        }

        // Sub-headings inside text blocks (### or ####).
        if let Some(rest) = trimmed.strip_prefix("### ") {
            out.push_str("<h3>");
            render_inline(rest.trim(), out);
            out.push_str("</h3>\n");
            i += 1;
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("#### ") {
            out.push_str("<h4>");
            render_inline(rest.trim(), out);
            out.push_str("</h4>\n");
            i += 1;
            continue;
        }

        // Blockquotes.
        if trimmed.starts_with("> ") || trimmed == ">" {
            let mut quote_lines = Vec::new();
            while i < lines.len() {
                let t = lines[i].trim();
                if let Some(rest) = t.strip_prefix("> ") {
                    quote_lines.push(rest);
                } else if t == ">" {
                    quote_lines.push("");
                } else {
                    break;
                }
                i += 1;
            }
            out.push_str("<blockquote>\n");
            render_markdown_lines(&quote_lines.join("\n"), out);
            out.push_str("</blockquote>\n");
            continue;
        }

        // Unordered list.
        if trimmed.starts_with("- ") || trimmed.starts_with("* ") {
            out.push_str("<ul>\n");
            while i < lines.len() {
                let t = lines[i].trim();
                if let Some(rest) = t.strip_prefix("- ").or_else(|| t.strip_prefix("* ")) {
                    out.push_str("<li>");
                    render_inline(rest.trim(), out);
                    out.push_str("</li>\n");
                    i += 1;
                } else {
                    break;
                }
            }
            out.push_str("</ul>\n");
            continue;
        }

        // Ordered list (`1. `).
        if strip_ordered_marker(trimmed).is_some() {
            out.push_str("<ol>\n");
            while i < lines.len() {
                let t = lines[i].trim();
                if let Some(rest) = strip_ordered_marker(t) {
                    out.push_str("<li>");
                    render_inline(rest.trim(), out);
                    out.push_str("</li>\n");
                    i += 1;
                } else {
                    break;
                }
            }
            out.push_str("</ol>\n");
            continue;
        }

        // Regular paragraph (stops on blank line or next block construct).
        let mut para = Vec::new();
        while i < lines.len() {
            let t = lines[i].trim();
            if t.is_empty()
                || t.starts_with("### ")
                || t.starts_with("#### ")
                || t.starts_with("> ")
                || t == ">"
                || t.starts_with("- ")
                || t.starts_with("* ")
                || strip_ordered_marker(t).is_some()
            {
                break;
            }
            para.push(t);
            i += 1;
        }
        if !para.is_empty() {
            out.push_str("<p>");
            for (idx, line) in para.iter().enumerate() {
                if idx > 0 {
                    out.push_str("<br>");
                }
                render_inline(line, out);
            }
            out.push_str("</p>\n");
        }
    }
}

fn strip_ordered_marker(line: &str) -> Option<&str> {
    let bytes = line.as_bytes();
    let mut digits = 0usize;
    while digits < bytes.len() && bytes[digits].is_ascii_digit() {
        digits += 1;
    }
    if digits > 0
        && digits <= 4
        && bytes.get(digits) == Some(&b'.')
        && bytes.get(digits + 1) == Some(&b' ')
    {
        Some(&line[digits + 2..])
    } else {
        None
    }
}

/// Returns true if `href` uses a safe URL scheme and cannot inject protocol-
/// relative backslash redirects or control characters.
pub fn is_safe_href(href: &str) -> bool {
    if href.is_empty()
        || href != href.trim()
        || href.contains('\\')
        || href
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>'))
    {
        return false;
    }
    let lower = href.to_ascii_lowercase();
    if lower.starts_with("https://")
        || lower.starts_with("http://")
        || lower.starts_with("mailto:")
        || href.starts_with('#')
    {
        return true;
    }
    if href.starts_with('/') && !href.starts_with("//") {
        return true;
    }
    !href.contains(':') && !href.starts_with("//")
}

fn render_inline(text: &str, out: &mut String) {
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        // Backslash escape for Markdown punctuation.
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            let next = text[i + 1..].chars().next().unwrap();
            if matches!(
                next,
                '\\' | '*' | '_' | '[' | ']' | '(' | ')' | '`' | '#' | '>'
            ) {
                out.push_str(&escape_html(&next.to_string()));
                i += 1 + next.len_utf8();
                continue;
            }
        }

        // Inline code: `code`
        if bytes[i] == b'`'
            && let Some(end_rel) = text[i + 1..].find('`')
            && end_rel > 0
        {
            out.push_str("<code>");
            out.push_str(&escape_html(&text[i + 1..i + 1 + end_rel]));
            out.push_str("</code>");
            i += end_rel + 2;
            continue;
        }

        // Inline link: [label](url)
        if bytes[i] == b'['
            && let Some((label, raw_url, consumed)) = parse_link(&text[i..])
        {
            let url = raw_url.trim();
            if is_safe_href(url) {
                let lower = url.to_ascii_lowercase();
                let external = lower.starts_with("http://") || lower.starts_with("https://");
                out.push_str("<a href=\"");
                out.push_str(&escape_html(url));
                if external {
                    out.push_str("\" target=\"_blank\" rel=\"noopener noreferrer\">");
                } else {
                    out.push_str("\">");
                }
                render_inline(label, out);
                out.push_str("</a>");
            } else {
                render_inline(label, out);
            }
            i += consumed;
            continue;
        }

        // Bold: **text**
        if text[i..].starts_with("**")
            && let Some(end_rel) = find_unescaped_double_star(&text[i + 2..])
            && end_rel > 0
        {
            out.push_str("<strong>");
            render_inline(&text[i + 2..i + 2 + end_rel], out);
            out.push_str("</strong>");
            i += end_rel + 4;
            continue;
        }

        // Italic: *text* (respecting \* escapes and nested **bold** spans)
        if bytes[i] == b'*'
            && !text[i..].starts_with("**")
            && let Some(end_rel) = find_unescaped_single_star(&text[i + 1..])
            && end_rel > 0
        {
            out.push_str("<em>");
            render_inline(&text[i + 1..i + 1 + end_rel], out);
            out.push_str("</em>");
            i += end_rel + 2;
            continue;
        }

        let ch = text[i..].chars().next().unwrap();
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
        i += ch.len_utf8();
    }
}

fn find_unescaped_double_star(slice: &str) -> Option<usize> {
    let bytes = slice.as_bytes();
    let mut i = 0usize;
    while i + 1 < bytes.len() {
        if bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if bytes[i] == b'*' && bytes[i + 1] == b'*' {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn find_unescaped_single_star(slice: &str) -> Option<usize> {
    let bytes = slice.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if bytes[i] == b'*' {
            if bytes.get(i + 1) == Some(&b'*') {
                i += 2;
                continue;
            }
            return Some(i);
        }
        i += 1;
    }
    None
}

fn parse_link(slice: &str) -> Option<(&str, &str, usize)> {
    let bytes = slice.as_bytes();
    if bytes.first() != Some(&b'[') {
        return None;
    }
    let mut i = 1usize;
    let mut bracket_depth = 1usize;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        match bytes[i] {
            b'[' => bracket_depth += 1,
            b']' => {
                bracket_depth -= 1;
                if bracket_depth == 0 {
                    break;
                }
            }
            _ => {}
        }
        i += 1;
    }
    if bracket_depth != 0 {
        return None;
    }
    let close_bracket = i;
    if bytes.get(close_bracket + 1) != Some(&b'(') {
        return None;
    }
    let url_start = close_bracket + 2;
    let mut j = url_start;
    let mut paren_depth = 1usize;
    while j < bytes.len() {
        if bytes[j] == b'\\' {
            j += 2;
            continue;
        }
        match bytes[j] {
            b'(' => paren_depth += 1,
            b')' => {
                paren_depth -= 1;
                if paren_depth == 0 {
                    break;
                }
            }
            _ => {}
        }
        j += 1;
    }
    if paren_depth != 0 {
        return None;
    }
    let label = &slice[1..close_bracket];
    let url = &slice[url_start..j];
    Some((label, url, j + 1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use test_r::test;

    #[test]
    fn renders_paragraphs_links_emphasis_and_escapes_html_xss() {
        let md = "Első **fontos** nap [Hallstatt](https://en.wikipedia.org/wiki/Hallstatt) és *köd*.\n\n<script>alert(1)</script> [bad](javascript:alert(1))";
        let html = render_markdown_to_html(md);
        assert!(html.contains("<strong>fontos</strong>"));
        assert!(html.contains("<em>köd</em>"));
        assert!(html.contains(
            "<a href=\"https://en.wikipedia.org/wiki/Hallstatt\" target=\"_blank\" rel=\"noopener noreferrer\">Hallstatt</a>"
        ));
        assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
        assert!(!html.contains("javascript:"));
    }

    #[test]
    fn renders_lists_and_blockquotes() {
        let md = "> Quote line\n\n- Alpha\n- Beta\n\n1. One\n2. Two";
        let html = render_markdown_to_html(md);
        assert!(html.contains("<blockquote>"));
        assert!(html.contains("<ul>\n<li>Alpha</li>\n<li>Beta</li>\n</ul>"));
        assert!(html.contains("<ol>\n<li>One</li>\n<li>Two</li>\n</ol>"));
    }

    #[test]
    fn links_handle_balanced_parens_and_reject_backslash_redirects() {
        let md = "[Hallstatt](https://en.wikipedia.org/wiki/Hallstatt_(Austria)) and [bad](/\\evil.com) and *italic with **bold** inside*";
        let html = render_markdown_to_html(md);
        assert!(html.contains("href=\"https://en.wikipedia.org/wiki/Hallstatt_(Austria)\""));
        assert!(!html.contains("evil.com"));
        assert!(html.contains("<em>italic with <strong>bold</strong> inside</em>"));
    }
}
