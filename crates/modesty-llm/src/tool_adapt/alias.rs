use serde_json::{json, Map, Value};

use crate::ToolCall;

pub fn normalize_tool_call(tc: &ToolCall) -> ToolCall {
    let raw_name = tc.name.trim();
    let lower_name = raw_name.to_ascii_lowercase();
    let trimmed_args = tc.arguments.trim();
    let args = if trimmed_args.is_empty() {
        json!({})
    } else {
        match serde_json::from_str::<Value>(trimmed_args) {
            Ok(v) if v.is_object() => v,
            _ => return tc.clone(),
        }
    };

    let (canonical_name, normalized_args) = match lower_name.as_str() {
        // Basalt TIR `fs_inspect` fallback -> `list_dir` / `search_files` / `read_file`
        "fs_inspect" => {
            let op = args
                .get("op")
                .or_else(|| args.get("action"))
                .and_then(|v| v.as_str())
                .unwrap_or("read")
                .trim()
                .to_ascii_lowercase();
            if matches!(op.as_str(), "ls" | "list" | "dir" | "tree") {
                let mut m = Map::new();
                if let Some(p) = first_str(&args, &["path", "dir", "directory", "target"]) {
                    m.insert("path".into(), Value::String(p));
                }
                if let Some(d) = first_u64(&args, &["max_depth", "depth"]) {
                    m.insert("max_depth".into(), json!(d));
                }
                if let Some(h) = args.get("show_hidden").and_then(|v| v.as_bool()) {
                    m.insert("show_hidden".into(), Value::Bool(h));
                }
                ("list_dir".to_string(), Value::Object(m))
            } else if matches!(op.as_str(), "rg" | "grep" | "search" | "glob" | "find") {
                let mut m = Map::new();
                if let Some(pat) = first_str(&args, &["pattern", "query", "regex", "text"]) {
                    m.insert("pattern".into(), Value::String(pat));
                }
                if let Some(p) = first_str(&args, &["path", "dir", "directory"]) {
                    m.insert("path".into(), Value::String(p));
                }
                if let Some(g) = first_str(&args, &["glob", "file_glob"]) {
                    m.insert("glob".into(), Value::String(g));
                }
                if matches!(op.as_str(), "glob" | "find") {
                    m.insert("target".into(), Value::String("files".into()));
                }
                ("search_files".to_string(), Value::Object(m))
            } else {
                let mut m = Map::new();
                if let Some(p) = first_str(&args, &["path", "file", "file_path"]) {
                    m.insert("path".into(), Value::String(p));
                }
                if let Some(off) = first_u64(&args, &["offset", "start_line", "line", "from"]) {
                    m.insert("offset".into(), json!(off));
                }
                if let Some(lim) = first_u64(&args, &["limit", "max_lines", "lines", "count"]) {
                    m.insert("limit".into(), json!(lim));
                } else if let (Some(start), Some(end)) = (
                    first_u64(&args, &["offset", "start_line", "from"]),
                    first_u64(&args, &["end_line", "to"]),
                ) {
                    if end >= start {
                        m.insert("limit".into(), json!((end - start + 1).clamp(1, 500)));
                    }
                }
                ("read_file".to_string(), Value::Object(m))
            }
        }
        // Basalt TIR `kb_recall` fallback -> `hindsight_recall`
        "kb_recall" => {
            let mut m = args.as_object().cloned().unwrap_or_default();
            if !m.contains_key("query") {
                if let Some(q) = first_str(&args, &["q", "text", "prompt"]) {
                    m.insert("query".into(), Value::String(q));
                }
            }
            ("hindsight_recall".to_string(), Value::Object(m))
        }
        // Shell aliases (including TIR `sandbox_shell`/`sandbox_test`) -> `terminal`
        "terminal" | "exec" | "bash" | "shell" | "sh" | "run_command" | "execute_command"
        | "sandbox_shell" | "sandbox_test" => {
            let mut m = args.as_object().cloned().unwrap_or_default();
            if !m.contains_key("command") {
                if let Some(cmd) = first_str(&args, &["cmd", "script", "shell_command"]) {
                    m.insert("command".into(), Value::String(cmd));
                }
            }
            ("terminal".to_string(), Value::Object(m))
        }
        // Edit aliases -> `edit_file`
        "edit_file" | "str_replace" | "str_replace_editor" | "replace_in_file" | "patch_file" => {
            let mut m = args.as_object().cloned().unwrap_or_default();
            if !m.contains_key("path") {
                if let Some(p) = first_str(&args, &["file_path", "file", "filename"]) {
                    m.insert("path".into(), Value::String(p));
                }
            }
            if !m.contains_key("old_str") {
                if let Some(old) = first_str(&args, &["old_string", "old_text", "search", "target"])
                {
                    m.insert("old_str".into(), Value::String(old));
                }
            }
            if !m.contains_key("new_str") {
                if let Some(new) =
                    first_str(&args, &["new_string", "new_text", "replace", "replacement"])
                {
                    m.insert("new_str".into(), Value::String(new));
                }
            }
            ("edit_file".to_string(), Value::Object(m))
        }
        // Write aliases -> `write_file`
        "write_file" | "create_file" | "save_file" => {
            let mut m = args.as_object().cloned().unwrap_or_default();
            if !m.contains_key("path") {
                if let Some(p) = first_str(&args, &["file_path", "file", "filename"]) {
                    m.insert("path".into(), Value::String(p));
                }
            }
            if !m.contains_key("content") {
                if let Some(c) = first_str(&args, &["text", "contents", "body"]) {
                    m.insert("content".into(), Value::String(c));
                }
            }
            ("write_file".to_string(), Value::Object(m))
        }
        // Read aliases -> `read_file`
        "read_file" | "view_file" | "open_file" | "cat_file" => {
            let mut m = args.as_object().cloned().unwrap_or_default();
            if !m.contains_key("path") {
                if let Some(p) = first_str(&args, &["file_path", "file", "filename"]) {
                    m.insert("path".into(), Value::String(p));
                }
            }
            if !m.contains_key("offset") {
                if let Some(off) = first_u64(&args, &["start_line", "line", "from_line"]) {
                    m.insert("offset".into(), json!(off));
                }
            }
            if !m.contains_key("limit") {
                if let Some(lim) = first_u64(&args, &["max_lines", "num_lines", "count"]) {
                    m.insert("limit".into(), json!(lim));
                } else if let (Some(start), Some(end)) = (
                    first_u64(&args, &["offset", "start_line", "from_line"]),
                    first_u64(&args, &["end_line", "to_line"]),
                ) {
                    if end >= start {
                        m.insert("limit".into(), json!((end - start + 1).clamp(1, 500)));
                    }
                }
            }
            ("read_file".to_string(), Value::Object(m))
        }
        // Search aliases -> `search_files`
        "search_files" | "grep" | "ripgrep" | "rg" | "find_files" | "glob_files" => {
            let mut m = args.as_object().cloned().unwrap_or_default();
            if !m.contains_key("pattern") {
                if let Some(pat) = first_str(&args, &["query", "regex", "search"]) {
                    m.insert("pattern".into(), Value::String(pat));
                }
            }
            if !m.contains_key("path") {
                if let Some(p) = first_str(&args, &["dir", "directory", "root"]) {
                    m.insert("path".into(), Value::String(p));
                }
            }
            if matches!(lower_name.as_str(), "find_files" | "glob_files")
                && !m.contains_key("target")
            {
                m.insert("target".into(), Value::String("files".into()));
            }
            ("search_files".to_string(), Value::Object(m))
        }
        // Directory listing aliases -> `list_dir`
        "list_dir" | "ls" | "list_files" | "list_directory" => {
            let mut m = args.as_object().cloned().unwrap_or_default();
            if !m.contains_key("path") {
                if let Some(p) = first_str(&args, &["dir", "directory", "root"]) {
                    m.insert("path".into(), Value::String(p));
                }
            }
            ("list_dir".to_string(), Value::Object(m))
        }
        _ => return tc.clone(),
    };

    ToolCall {
        id: tc.id.clone(),
        name: canonical_name,
        arguments: normalized_args.to_string(),
        extra_content: tc.extra_content.clone(),
    }
}

fn first_str(args: &Value, keys: &[&str]) -> Option<String> {
    for k in keys {
        if let Some(s) = args.get(*k).and_then(|v| v.as_str()) {
            return Some(s.to_string());
        }
    }
    None
}

fn first_u64(args: &Value, keys: &[&str]) -> Option<u64> {
    for k in keys {
        if let Some(n) = args.get(*k).and_then(|v| v.as_u64()) {
            return Some(n);
        }
    }
    None
}

/// Safe, bounded read-only directory listing used by `list_dir` in both main runtime and subagents.
pub fn render_list_dir(
    root: &std::path::Path,
    max_depth: usize,
    show_hidden: bool,
) -> Result<String, String> {
    if !root.exists() {
        return Err(format!(
            "list_dir error: path '{}' does not exist",
            root.display()
        ));
    }
    if !root.is_dir() {
        return Err(format!(
            "list_dir error: '{}' is not a directory",
            root.display()
        ));
    }
    const MAX_ENTRIES: usize = 250;
    let depth_cap = max_depth.clamp(1, 4);
    let mut lines: Vec<String> = Vec::new();
    let mut truncated = false;

    fn walk(
        base: &std::path::Path,
        cur: &std::path::Path,
        depth: usize,
        depth_cap: usize,
        show_hidden: bool,
        lines: &mut Vec<String>,
        truncated: &mut bool,
    ) {
        if *truncated {
            return;
        }
        let Ok(rd) = std::fs::read_dir(cur) else {
            return;
        };
        let mut entries: Vec<_> = rd.filter_map(|e| e.ok()).collect();
        entries.sort_by_key(|e| e.file_name());

        for entry in entries {
            let name_os = entry.file_name();
            let name = name_os.to_string_lossy();
            if !show_hidden && name.starts_with('.') {
                continue;
            }
            if matches!(name.as_ref(), "target" | "node_modules" | ".git") {
                let path = entry.path();
                let rel = slash_path(path.strip_prefix(base).unwrap_or(&path));
                lines.push(format!("{rel}/ (skipped)"));
                if lines.len() >= MAX_ENTRIES {
                    *truncated = true;
                    return;
                }
                continue;
            }
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            let rel = slash_path(path.strip_prefix(base).unwrap_or(&path));
            if ft.is_dir() {
                lines.push(format!("{rel}/"));
                if lines.len() >= MAX_ENTRIES {
                    *truncated = true;
                    return;
                }
                if depth < depth_cap {
                    walk(
                        base,
                        &path,
                        depth + 1,
                        depth_cap,
                        show_hidden,
                        lines,
                        truncated,
                    );
                }
            } else {
                let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
                lines.push(format!("{rel} ({size} B)"));
                if lines.len() >= MAX_ENTRIES {
                    *truncated = true;
                    return;
                }
            }
        }
    }

    walk(
        root,
        root,
        1,
        depth_cap,
        show_hidden,
        &mut lines,
        &mut truncated,
    );
    if lines.is_empty() {
        return Ok("(empty directory)".to_string());
    }
    let mut out = lines.join("\n");
    if truncated {
        out.push_str("\n[... truncated at 250 entries; narrow path or lower max_depth ...]");
    }
    Ok(out)
}

fn slash_path(rel: &std::path::Path) -> String {
    let mut parts = Vec::new();
    for comp in rel.components() {
        if let std::path::Component::Normal(seg) = comp {
            parts.push(seg.to_string_lossy().into_owned());
        }
    }
    parts.join("/")
}
