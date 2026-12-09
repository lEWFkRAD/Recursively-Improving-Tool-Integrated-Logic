//! Streaming repetition detection, title sanitization, and live partial-JSON HTML draft extraction.

/// Detect degenerate consecutive text repetition inside a live SSE stream (`content` or `reasoning`).
/// Returns `Some(trim_to_byte_len)` keeping at most 1 copy of the repeating unit when a block of
/// 16..=400 bytes (with >= 12 non-whitespace bytes) repeats >= 4 consecutive times, OR when a short
/// unit (1..=15 bytes) repeats consecutively across >= 64 bytes.
pub fn detect_stream_repetition_loop(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let n = bytes.len();
    if n < 128 {
        return None;
    }
    let window_start = n.saturating_sub(2400);
    let tail = &bytes[window_start..];
    let tn = tail.len();

    // 1. Short-unit repetition (1..=15 bytes) spanning >= 64 bytes (e.g. "aaaa...", "the the the...")
    // Skip pure whitespace/ASCII divider punctuation (`---`, `===`, `***`, `|---|`, `###`) so
    // legitimate Markdown horizontal rules, code banners, and wide ASCII tables never trip the guard.
    for p in 1..=15usize {
        let reps = 64usize.div_ceil(p).max(8);
        let span = p * reps;
        if tn < span {
            continue;
        }
        let unit = &tail[tn - p..];
        if unit.iter().all(|b| b.is_ascii_whitespace()) {
            continue;
        }
        if unit.iter().all(|b| {
            b.is_ascii_whitespace()
                || matches!(
                    *b,
                    b'-' | b'=' | b'*' | b'_' | b'#' | b'|' | b'+' | b':' | b'.' | b'~' | b'/'
                )
        }) {
            continue;
        }
        if (1..reps).all(|k| &tail[tn - (k + 1) * p..tn - k * p] == unit) {
            let mut keep = n - span + p;
            while keep < n && !text.is_char_boundary(keep) {
                keep += 1;
            }
            return Some(keep);
        }
    }

    // 2. Sentence/paragraph repetition (16..=400 bytes) repeated 4 consecutive times
    let max_p = 400usize.min(tn / 4);
    for p in 16..=max_p {
        let span = p * 4;
        let unit = &tail[tn - p..];
        let non_ws = unit.iter().filter(|b| !b.is_ascii_whitespace()).count();
        if non_ws < 12 {
            continue;
        }
        if &tail[tn - 2 * p..tn - p] == unit
            && &tail[tn - 3 * p..tn - 2 * p] == unit
            && &tail[tn - 4 * p..tn - 3 * p] == unit
        {
            let mut keep = n - span + p;
            while keep < n && !text.is_char_boundary(keep) {
                keep += 1;
            }
            return Some(keep);
        }
    }
    None
}

/// Sanitize a raw LLM-generated session title: strip any leaked `<think>` block, keep only the
/// first non-empty line, drop common prefixes (`Title:`), quotes/markdown, and trailing punctuation,
/// and bound length cleanly on a word boundary.
pub fn clean_generated_session_title(raw: &str) -> Option<String> {
    let mut text = raw.trim();
    if let Some(end_think) = text.rfind("</think>") {
        text = text[end_think + "</think>".len()..].trim();
    }
    let first_line = text.lines().map(str::trim).find(|l| !l.is_empty())?;
    let mut s = first_line.trim_matches(|c: char| matches!(c, '"' | '\'' | '`' | '*' | '_' | '#'));
    s = s.trim();
    for prefix in [
        "Title:", "title:", "Session:", "Thread:", "Subject:", "- ", "• ",
    ] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.trim();
        }
    }
    s = s.trim_matches(|c: char| matches!(c, '"' | '\'' | '`' | '*' | '_'));
    s = s.trim_end_matches(['.', ':', ';', '!', ',']);
    let collapsed = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() < 2 {
        return None;
    }
    const MAX_CHARS: usize = 56;
    if collapsed.chars().count() <= MAX_CHARS {
        return Some(collapsed);
    }
    let mut clipped = String::with_capacity(MAX_CHARS);
    for word in collapsed.split_whitespace() {
        let add = if clipped.is_empty() {
            word.chars().count()
        } else {
            word.chars().count() + 1
        };
        if clipped.chars().count() + add > MAX_CHARS {
            break;
        }
        if !clipped.is_empty() {
            clipped.push(' ');
        }
        clipped.push_str(word);
    }
    if clipped.chars().count() < 2 {
        Some(collapsed.chars().take(MAX_CHARS).collect())
    } else {
        Some(clipped)
    }
}

/// Decode a JSON string literal starting just after its opening `"`, stopping cleanly even if the
/// buffer is truncated mid-string or mid-escape (for streaming tool-call argument previews).
pub fn decode_partial_json_string(raw: &str, start_after_quote: usize) -> (String, usize, bool) {
    let bytes = raw.as_bytes();
    let mut out = String::new();
    let mut i = start_after_quote;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'"' {
            return (out, i + 1, true);
        }
        if b == b'\\' {
            if i + 1 >= bytes.len() {
                return (out, i, false);
            }
            let esc = bytes[i + 1];
            match esc {
                b'"' => {
                    out.push('"');
                    i += 2;
                }
                b'\\' => {
                    out.push('\\');
                    i += 2;
                }
                b'/' => {
                    out.push('/');
                    i += 2;
                }
                b'n' => {
                    out.push('\n');
                    i += 2;
                }
                b'r' => {
                    out.push('\r');
                    i += 2;
                }
                b't' => {
                    out.push('\t');
                    i += 2;
                }
                b'b' => {
                    out.push('\u{0008}');
                    i += 2;
                }
                b'f' => {
                    out.push('\u{000C}');
                    i += 2;
                }
                b'u' => {
                    if i + 6 > bytes.len() {
                        return (out, i, false);
                    }
                    let hex = std::str::from_utf8(&bytes[i + 2..i + 6]).ok();
                    let code = hex.and_then(|h| u16::from_str_radix(h, 16).ok());
                    if let Some(u1) = code {
                        if (0xD800..=0xDBFF).contains(&u1) {
                            if i + 12 > bytes.len() {
                                return (out, i, false);
                            }
                            if bytes[i + 6] == b'\\' && bytes[i + 7] == b'u' {
                                if let Some(u2) = std::str::from_utf8(&bytes[i + 8..i + 12])
                                    .ok()
                                    .and_then(|h| u16::from_str_radix(h, 16).ok())
                                {
                                    if (0xDC00..=0xDFFF).contains(&u2) {
                                        let cp = 0x10000
                                            + (((u1 as u32 - 0xD800) << 10) | (u2 as u32 - 0xDC00));
                                        if let Some(ch) = char::from_u32(cp) {
                                            out.push(ch);
                                        }
                                        i += 12;
                                        continue;
                                    }
                                }
                            }
                            i += 6;
                        } else {
                            if let Some(ch) = char::from_u32(u1 as u32) {
                                out.push(ch);
                            }
                            i += 6;
                        }
                    } else {
                        i += 2;
                    }
                }
                other => {
                    // Advance across full UTF-8 char after backslash so `raw[i..]` never lands mid-codepoint.
                    if let Some(ch) = raw[i + 1..].chars().next() {
                        out.push(ch);
                        i += 1 + ch.len_utf8();
                    } else {
                        out.push(other as char);
                        i += 2;
                    }
                }
            }
            continue;
        }
        if let Some(ch) = raw[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    (out, i, false)
}

/// Scan top-level string fields of a partial JSON object (`{"path":"...","content":"...`)
/// without falsely matching keys nested inside string values.
fn extract_top_level_partial_json_strings(raw: &str) -> Vec<(String, String, bool)> {
    let bytes = raw.as_bytes();
    let mut fields = Vec::new();
    let mut i = 0;
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if i >= bytes.len() || bytes[i] != b'{' {
        return fields;
    }
    i += 1;
    while i < bytes.len() {
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b',') {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] == b'}' {
            break;
        }
        if bytes[i] != b'"' {
            break;
        }
        let (key, next_i, closed) = decode_partial_json_string(raw, i + 1);
        i = next_i;
        if !closed {
            break;
        }
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b':' {
            break;
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        if bytes[i] == b'"' {
            let (val, val_next, val_closed) = decode_partial_json_string(raw, i + 1);
            fields.push((key, val, val_closed));
            i = val_next;
            if !val_closed {
                break;
            }
        } else {
            // Skip primitive / nested value cleanly until next top-level comma or closing brace.
            let mut depth = 0i32;
            let mut in_str = false;
            let mut esc = false;
            while i < bytes.len() {
                let b = bytes[i];
                if in_str {
                    if esc {
                        esc = false;
                    } else if b == b'\\' {
                        esc = true;
                    } else if b == b'"' {
                        in_str = false;
                    }
                } else {
                    match b {
                        b'"' => in_str = true,
                        b'{' | b'[' => depth += 1,
                        b'}' | b']' => {
                            if depth == 0 {
                                break;
                            }
                            depth -= 1;
                        }
                        b',' if depth == 0 => break,
                        _ => {}
                    }
                }
                i += 1;
            }
        }
    }
    fields
}

/// Extract an incremental HTML/SVG preview while a file-writing tool call is still streaming.
pub fn extract_live_html_draft(tool: &str, raw_args: &str) -> Option<(Option<String>, String)> {
    const MAX_PREVIEW_BYTES: usize = 256 * 1024;
    if !matches!(tool, "write_file" | "create_file" | "write") {
        return None;
    }
    let fields = extract_top_level_partial_json_strings(raw_args);
    let mut path: Option<String> = None;
    let mut content: Option<String> = None;
    for (k, v, closed) in fields {
        if path.is_none()
            && closed
            && matches!(k.as_str(), "path" | "file_path" | "filename" | "file")
        {
            let t = v.trim();
            if !t.is_empty() {
                path = Some(t.to_string());
            }
        } else if content.is_none() && matches!(k.as_str(), "content" | "html" | "text") {
            content = Some(v);
        }
    }
    let html = content?;
    if html.len() < 48 || html.len() > MAX_PREVIEW_BYTES {
        return None;
    }
    let path_is_html = path
        .as_deref()
        .map(|p| {
            let low = p.to_ascii_lowercase();
            low.ends_with(".html") || low.ends_with(".htm") || low.ends_with(".svg")
        })
        .unwrap_or(false);
    let trimmed = html.trim_start();
    let head = trimmed[..trimmed.floor_char_boundary(trimmed.len().min(32))].to_ascii_lowercase();
    let content_is_html = head.starts_with("<!doctype html")
        || head.starts_with("<html")
        || head.starts_with("<svg")
        || head.starts_with("<head")
        || head.starts_with("<style")
        || head.starts_with("<body");
    if !path_is_html && !content_is_html {
        return None;
    }
    Some((path, html))
}

#[cfg(test)]
mod live_html_draft_tests {
    use super::extract_live_html_draft;

    #[test]
    fn extracts_partial_streaming_write_file_html() {
        let partial = r#"{"path":"/home/jeffrey-watts/Documents/tamales.html","content":"<!DOCTYPE html>\n<html><head><style>body{background:#111;color:#fff;}</style></head><body><h1>How Tamales"#;
        let (path, html) =
            extract_live_html_draft("write_file", partial).expect("should extract draft");
        assert_eq!(
            path.as_deref(),
            Some("/home/jeffrey-watts/Documents/tamales.html")
        );
        assert!(html.starts_with("<!DOCTYPE html>\n<html>"));
        assert!(html.ends_with("<h1>How Tamales"));
    }

    #[test]
    fn ignores_non_html_write_file() {
        let partial = r#"{"path":"/tmp/app.rs","content":"fn main() { println!(\"hello world from rust code\"); }"}"#;
        assert!(extract_live_html_draft("write_file", partial).is_none());
    }

    #[test]
    fn handles_content_before_path_and_incomplete_escape() {
        let partial = r#"{"content":"<!doctype html>\n<html><body><h1>Live Build \u0026 Preview</h1><p>Streaming\"#;
        let (path, html) =
            extract_live_html_draft("write_file", partial).expect("should extract html");
        assert_eq!(path, None);
        assert!(html.contains("Live Build & Preview"));
        assert!(html.ends_with("<p>Streaming"));
    }
}
