use serde_json::{Map, Value};

use crate::ToolCall;

// ---------------------------------------------------------------------------
// Text-channel tool-call fallback (2026-12-05)
//
// Some models (notably Qwen-family locals served without template tool
// parsing) emit Hermes-style tool calls as plain text instead of structured
// `tool_calls`:
//
//   <tool_call>
//   <function=terminal>
//   <parameter=command>
//   ls -la
//   </parameter>
//   </function>
//   </tool_call>
//
// or the JSON form:
//
//   <tool_call>{"name": "terminal", "arguments": {"command": "ls"}}</tool_call>
//
// Without this fallback the raw markup is stored as an ordinary assistant
// message and the tool never runs. `extract_text_tool_calls` converts every
// well-formed block into a real `ToolCall` and returns the remaining prose.
// Malformed or unterminated blocks are left untouched as text.

/// Parse one `<tool_call>...</tool_call>` body into a `ToolCall`.
fn parse_tool_call_body(body: &str) -> Option<ToolCall> {
    let body = body.trim();
    if body.is_empty() {
        return None;
    }
    if body.starts_with('{') {
        let v: Value = serde_json::from_str(body).ok()?;
        let name = v.get("name")?.as_str()?.trim().to_string();
        if name.is_empty() {
            return None;
        }
        let arguments = match v.get("arguments") {
            Some(Value::String(s)) => s.clone(),
            Some(other) => other.to_string(),
            None => "{}".to_string(),
        };
        return Some(ToolCall {
            id: String::new(),
            name,
            arguments,
            extra_content: None,
        });
    }
    // Hermes XML form.
    let fn_start = body.find("<function=")?;
    let after = &body[fn_start + "<function=".len()..];
    let name_end = after.find('>')?;
    let name = after[..name_end].trim().to_string();
    if name.is_empty() {
        return None;
    }
    let fn_body = &after[name_end + 1..];
    let fn_body = match fn_body.find("</function>") {
        Some(e) => &fn_body[..e],
        None => fn_body,
    };
    let mut args = Map::new();
    let mut rest = fn_body;
    while let Some(p) = rest.find("<parameter=") {
        let pafter = &rest[p + "<parameter=".len()..];
        let Some(kend) = pafter.find('>') else { break };
        let key = pafter[..kend].trim().to_string();
        let vstart = &pafter[kend + 1..];
        let Some(vend) = vstart.find("</parameter>") else {
            break;
        };
        let raw = &vstart[..vend];
        if !key.is_empty() {
            let val = hermes_param_value(&key, raw);
            args.insert(key, val);
        }
        rest = &vstart[vend + "</parameter>".len()..];
    }
    Some(ToolCall {
        id: String::new(),
        name,
        arguments: Value::Object(args).to_string(),
        extra_content: None,
    })
}

/// Strip at most one leading and one trailing newline wrapper (`\r\n` or `\n`) so
/// intentional blank lines inside `edit_file` / `write_file` parameters are preserved.
fn strip_single_newline_wrapper(raw: &str) -> &str {
    let s = raw
        .strip_prefix("\r\n")
        .or_else(|| raw.strip_prefix('\n'))
        .unwrap_or(raw);
    s.strip_suffix("\r\n")
        .or_else(|| s.strip_suffix('\n'))
        .unwrap_or(s)
}

/// Parameters that are ALWAYS raw strings (never JSON-coerced into objects/booleans/numbers)
/// so writing JSON files or replacing `true`/`false` via Hermes XML never becomes empty strings.
fn is_strict_string_param(key: &str) -> bool {
    matches!(
        key,
        "content"
            | "contents"
            | "old_str"
            | "new_str"
            | "old_string"
            | "new_string"
            | "old_text"
            | "new_text"
            | "replace"
            | "replacement"
            | "diff"
            | "command"
            | "cmd"
            | "shell_command"
            | "text"
            | "message"
            | "prompt"
            | "path"
            | "file_path"
            | "filepath"
            | "filename"
            | "repo_dir"
            | "cwd"
            | "workdir"
            | "query"
            | "pattern"
            | "summary"
            | "title"
            | "reason"
            | "body"
            | "note"
            | "input"
            | "url"
    )
}

/// A Hermes parameter value: single-newline-unwrapped text, typed as JSON when it
/// plainly is a JSON scalar or structure (unless the key is strictly string-typed).
fn hermes_param_value(key: &str, raw: &str) -> Value {
    let v = strip_single_newline_wrapper(raw);
    if is_strict_string_param(key) {
        return Value::String(v.to_string());
    }
    let t = v.trim();
    if t.starts_with('{')
        || t.starts_with('[')
        || t.starts_with('"')
        || t == "true"
        || t == "false"
        || t == "null"
        || t.parse::<f64>().is_ok()
    {
        if let Ok(parsed) = serde_json::from_str::<Value>(t) {
            return parsed;
        }
    }
    Value::String(v.to_string())
}

/// Compute byte ranges of Markdown fenced code blocks (```` ``` ```` or `~~~`) so quoted
/// `<tool_call>` examples inside code fences are never executed as live tool calls.
fn fenced_code_ranges(content: &str) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    let mut in_fence: Option<(usize, char, usize)> = None;
    let mut offset = 0usize;
    for line in content.split_inclusive('\n') {
        let trimmed = line.trim_start();
        let fence_char = trimmed.chars().next().filter(|&c| c == '`' || c == '~');
        if let Some(ch) = fence_char {
            let run_len = trimmed.chars().take_while(|&c| c == ch).count();
            if run_len >= 3 {
                match in_fence {
                    Some((start, open_ch, open_len))
                        if ch == open_ch
                            && run_len >= open_len
                            && trimmed[run_len..].trim().is_empty() =>
                    {
                        ranges.push((start, offset + line.len()));
                        in_fence = None;
                    }
                    None => {
                        in_fence = Some((offset, ch, run_len));
                    }
                    _ => {}
                }
            }
        }
        offset += line.len();
    }
    if let Some((start, _, _)) = in_fence {
        ranges.push((start, content.len()));
    }
    ranges
}

fn think_block_ranges(content: &str) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    let mut off = 0usize;
    while let Some(rel_open) = content[off..].find("<think>") {
        let start = off + rel_open;
        let after = start + "<think>".len();
        if let Some(rel_close) = content[after..].find("</think>") {
            let end = after + rel_close + "</think>".len();
            ranges.push((start, end));
            off = end;
        } else {
            ranges.push((start, content.len()));
            break;
        }
    }
    ranges
}

/// Extract every well-formed `<tool_call>` block outside fenced code blocks and `<think>` blocks
/// from `content`. Returns the cleaned prose plus the calls, or `None` when no complete
/// block parses (content is then left exactly as it was).
pub fn extract_text_tool_calls(content: &str) -> Option<(String, Vec<ToolCall>)> {
    if !content.contains("<tool_call>") {
        return None;
    }
    let fences = fenced_code_ranges(content);
    let thinks = think_block_ranges(content);
    let in_excluded = |pos: usize| {
        fences.iter().any(|&(s, e)| pos >= s && pos < e)
            || thinks.iter().any(|&(s, e)| pos >= s && pos < e)
    };

    let mut calls: Vec<ToolCall> = Vec::new();
    let mut cleaned = String::with_capacity(content.len());
    let mut base_offset = 0usize;
    let mut rest = content;
    loop {
        let Some(start) = rest.find("<tool_call>") else {
            cleaned.push_str(rest);
            break;
        };
        let abs_start = base_offset + start;
        if in_excluded(abs_start) {
            let skip = start + "<tool_call>".len();
            cleaned.push_str(&rest[..skip]);
            base_offset += skip;
            rest = &rest[skip..];
            continue;
        }
        let after_open = &rest[start + "<tool_call>".len()..];
        let Some(end) = after_open.find("</tool_call>") else {
            // Unterminated block: leave the remainder as prose.
            cleaned.push_str(rest);
            break;
        };
        let body = &after_open[..end];
        let block_total = start + "<tool_call>".len() + end + "</tool_call>".len();
        match parse_tool_call_body(body) {
            Some(tc) => {
                cleaned.push_str(&rest[..start]);
                calls.push(tc);
                base_offset += block_total;
                rest = &rest[block_total..];
            }
            None => {
                // Not a parseable call; keep the block as prose and move on.
                cleaned.push_str(&rest[..block_total]);
                base_offset += block_total;
                rest = &rest[block_total..];
            }
        }
    }
    if calls.is_empty() {
        return None;
    }
    if cleaned.trim().is_empty() {
        cleaned.clear();
    }
    Some((cleaned, calls))
}

/// Mixed-turn merge (regression 2026-12-09): a model can emit a structured
/// `tool_calls` entry AND further Hermes-style text calls in the content
/// channel in the same completion (e.g. a structured `session_stats` call
/// alongside three text `sys_probe` blocks). Extract the text calls from
/// `content` regardless of whether structured calls already exist, strip
/// them from the returned prose, and append them to `existing`, skipping
/// exact (name, arguments) duplicates of calls already present.
pub fn merge_extracted_text_tool_calls(
    content: &str,
    existing: Vec<ToolCall>,
) -> (String, Vec<ToolCall>) {
    match extract_text_tool_calls(content) {
        None => (content.to_string(), existing),
        Some((cleaned, extracted)) => {
            let mut merged = existing;
            for tc in extracted {
                if merged
                    .iter()
                    .any(|e| e.name == tc.name && e.arguments == tc.arguments)
                {
                    continue;
                }
                merged.push(tc);
            }
            (cleaned, merged)
        }
    }
}

#[cfg(test)]
mod text_tool_call_tests {
    use super::*;

    #[test]
    fn hermes_xml_single_call_like_the_wild_leak() {
        let content = "<tool_call>\n<function=terminal>\n<parameter=command>\necho \"=== uploads dir ===\"; ls -la /home/jeffrey-watts/.modesty/uploads/\n</parameter>\n</function>\n</tool_call>";
        let (cleaned, calls) = extract_text_tool_calls(content).expect("should parse");
        assert_eq!(cleaned, "");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "terminal");
        let args: Value = serde_json::from_str(&calls[0].arguments).unwrap();
        assert_eq!(
            args["command"],
            "echo \"=== uploads dir ===\"; ls -la /home/jeffrey-watts/.modesty/uploads/"
        );
    }

    #[test]
    fn prose_around_a_call_is_preserved() {
        let content = "Let me check that.\n<tool_call>\n<function=terminal>\n<parameter=command>pwd</parameter>\n</function>\n</tool_call>\nDone.";
        let (cleaned, calls) = extract_text_tool_calls(content).expect("should parse");
        assert_eq!(calls.len(), 1);
        assert!(cleaned.contains("Let me check that."));
        assert!(cleaned.contains("Done."));
        assert!(!cleaned.contains("<tool_call>"));
    }

    #[test]
    fn json_form_parses() {
        let content =
            "<tool_call>{\"name\": \"terminal\", \"arguments\": {\"command\": \"ls\"}}</tool_call>";
        let (cleaned, calls) = extract_text_tool_calls(content).expect("should parse");
        assert_eq!(cleaned, "");
        assert_eq!(calls[0].name, "terminal");
        let args: Value = serde_json::from_str(&calls[0].arguments).unwrap();
        assert_eq!(args["command"], "ls");
    }

    #[test]
    fn multiple_blocks_and_typed_params() {
        let content = "<tool_call><function=read_file><parameter=path>/tmp/a.txt</parameter><parameter=lines>25</parameter></function></tool_call> and <tool_call><function=terminal><parameter=command>ls</parameter></function></tool_call>";
        let (_cleaned, calls) = extract_text_tool_calls(content).expect("should parse");
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].name, "read_file");
        let a0: Value = serde_json::from_str(&calls[0].arguments).unwrap();
        assert_eq!(a0["path"], "/tmp/a.txt");
        assert_eq!(a0["lines"], 25);
        assert_eq!(calls[1].name, "terminal");
    }

    #[test]
    fn unterminated_block_is_left_alone() {
        let content = "<tool_call>\n<function=terminal>\n<parameter=command>ls";
        assert!(extract_text_tool_calls(content).is_none());
    }

    #[test]
    fn plain_text_is_untouched() {
        assert!(extract_text_tool_calls("just a normal reply").is_none());
    }

    #[test]
    fn merge_handles_mixed_turn_like_the_2026_12_09_leak() {
        // Structured session_stats call already present; content carries
        // three text sys_probe blocks (the exact screenshot shape).
        let existing = vec![ToolCall {
            id: "call_struct".to_string(),
            name: "session_stats".to_string(),
            arguments: "{\"include_hops\":false,\"limit\":10,\"scope\":\"recent\"}".to_string(),
            extra_content: None,
        }];
        let content = "<tool_call>\n<function=sys_probe>\n<parameter=probe>\nsystemctl_status\n</parameter>\n<parameter=unit>\nmodesty.service\n</parameter>\n</function>\n</tool_call><tool_call>\n<function=sys_probe>\n<parameter=probe>\njournalctl_tail\n</parameter>\n<parameter=unit>\nmodesty.service\n</parameter>\n<parameter=lines>\n60\n</parameter>\n</function>\n</tool_call><tool_call>\n<function=sys_probe>\n<parameter=probe>\nss_listen\n</parameter>\n</function>\n</tool_call>";
        let (cleaned, merged) = merge_extracted_text_tool_calls(content, existing);
        assert_eq!(cleaned, "");
        assert_eq!(merged.len(), 4);
        assert_eq!(merged[0].name, "session_stats");
        assert_eq!(merged[1].name, "sys_probe");
        let a1: Value = serde_json::from_str(&merged[1].arguments).unwrap();
        assert_eq!(a1["probe"], "systemctl_status");
        assert_eq!(a1["unit"], "modesty.service");
        let a2: Value = serde_json::from_str(&merged[2].arguments).unwrap();
        assert_eq!(a2["probe"], "journalctl_tail");
        assert_eq!(a2["lines"], 60);
        let a3: Value = serde_json::from_str(&merged[3].arguments).unwrap();
        assert_eq!(a3["probe"], "ss_listen");
    }

    #[test]
    fn merge_dedupes_and_keeps_prose() {
        let existing = vec![ToolCall {
            id: "call_struct".to_string(),
            name: "terminal".to_string(),
            arguments: "{\"command\":\"ls\"}".to_string(),
            extra_content: None,
        }];
        let content = "Checking.\n<tool_call>{\"name\": \"terminal\", \"arguments\": {\"command\": \"ls\"}}</tool_call>";
        let (cleaned, merged) = merge_extracted_text_tool_calls(content, existing);
        assert_eq!(merged.len(), 1);
        assert!(cleaned.contains("Checking."));
        assert!(!cleaned.contains("<tool_call>"));
    }

    #[test]
    fn merge_without_text_calls_is_identity() {
        let existing = vec![ToolCall {
            id: "call_struct".to_string(),
            name: "terminal".to_string(),
            arguments: "{\"command\":\"ls\"}".to_string(),
            extra_content: None,
        }];
        let (cleaned, merged) = merge_extracted_text_tool_calls("plain reply", existing);
        assert_eq!(cleaned, "plain reply");
        assert_eq!(merged.len(), 1);
    }
}
