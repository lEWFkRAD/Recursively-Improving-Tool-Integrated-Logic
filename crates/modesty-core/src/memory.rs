use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::config::ModestyConfig;

// ---------------------------------------------------------------------------
// Hindsight Memory Client & SOUL/MEMORY/USER Files
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct HindsightStatus {
    pub url: String,
    pub bank: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shared_bank: Option<String>,
    pub auto_retain: bool,
    pub healthy: bool,
    pub database: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct MemorySnapshot {
    pub soul: String,
    pub memory: String,
    pub user: String,
    pub data_dir: String,
    pub hindsight: HindsightStatus,
}

#[derive(Clone)]
pub struct HindsightClient {
    http: reqwest::Client,
    pub base_url: String,
    pub bank: String,
    pub shared_bank: Option<String>,
    pub auto_retain: bool,
}

impl HindsightClient {
    pub fn new(config: &ModestyConfig) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(12))
            .tcp_nodelay(true)
            .pool_max_idle_per_host(2)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        let shared_bank = config
            .hindsight_shared_bank
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        Self {
            http,
            base_url: config.hindsight_url.trim_end_matches('/').to_string(),
            bank: config.hindsight_bank.clone(),
            shared_bank,
            auto_retain: config.hindsight_auto_retain,
        }
    }

    pub fn with_bank(&self, bank: &str) -> Self {
        let trimmed = bank.trim();
        let mut cloned = self.clone();
        if !trimmed.is_empty() {
            cloned.bank = trimmed.to_string();
        }
        cloned
    }

    pub async fn status(&self) -> HindsightStatus {
        let mut st = HindsightStatus {
            url: self.base_url.clone(),
            bank: self.bank.clone(),
            shared_bank: self.shared_bank.clone(),
            auto_retain: self.auto_retain,
            healthy: false,
            database: String::new(),
        };
        if self.base_url.is_empty() {
            return st;
        }
        let url = format!("{}/health", self.base_url);
        if let Ok(resp) = self
            .http
            .get(&url)
            .timeout(std::time::Duration::from_secs(2))
            .send()
            .await
        {
            if let Ok(v) = resp.json::<Value>().await {
                st.healthy = v.get("status").and_then(|x| x.as_str()) == Some("healthy");
                st.database = v
                    .get("database")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string();
            }
        }
        st
    }

    async fn recall_single_bank(
        &self,
        bank: &str,
        query: &str,
        budget: &str,
        max_tokens: u32,
    ) -> Result<Vec<String>> {
        let url = format!(
            "{}/v1/default/banks/{}/memories/recall",
            self.base_url, bank
        );
        let resp = self
            .http
            .post(&url)
            .json(&json!({
                "query": query,
                "budget": budget,
                "max_tokens": max_tokens,
            }))
            .send()
            .await
            .context("Hindsight recall request failed")?;
        if !resp.status().is_success() {
            let code = resp.status();
            let body = resp.text().await.unwrap_or_default();
            anyhow::bail!("Hindsight recall HTTP {code}: {body}");
        }
        let v: Value = resp.json().await?;
        let mut lines = Vec::new();
        if let Some(arr) = v.get("results").and_then(|x| x.as_array()) {
            for (i, item) in arr.iter().take(12).enumerate() {
                let text = item
                    .get("text")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .trim();
                if text.is_empty() {
                    continue;
                }
                let kind = item
                    .get("type")
                    .and_then(|x| x.as_str())
                    .unwrap_or("memory");
                lines.push(format!("{}. [{}] {}", i + 1, kind, text));
            }
        }
        Ok(lines)
    }

    pub async fn recall(&self, query: &str, budget: &str, max_tokens: u32) -> Result<String> {
        if self.base_url.is_empty() {
            return Ok("Hindsight memory is not configured on this workstation.".to_string());
        }
        let shared = self
            .shared_bank
            .as_deref()
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case(&self.bank));

        if let Some(shared_name) = shared {
            let half_tokens = (max_tokens / 2).max(256);
            let (priv_res, shared_res) = tokio::join!(
                self.recall_single_bank(&self.bank, query, budget, half_tokens),
                self.recall_single_bank(shared_name, query, budget, half_tokens),
            );
            let mut sections = Vec::new();
            if let Ok(lines) = &priv_res {
                if !lines.is_empty() {
                    sections.push(format!(
                        "[Private / Scope Bank: {}]\n{}",
                        self.bank,
                        lines.join("\n")
                    ));
                }
            }
            if let Ok(lines) = &shared_res {
                if !lines.is_empty() {
                    sections.push(format!(
                        "[Firm Shared Bank: {}]\n{}",
                        shared_name,
                        lines.join("\n")
                    ));
                }
            }
            if !sections.is_empty() {
                return Ok(sections.join("\n\n"));
            }
            if let (Err(e1), Err(_)) = (priv_res, shared_res) {
                return Err(e1);
            }
            return Ok("No matching Hindsight memories found.".to_string());
        }

        let lines = self
            .recall_single_bank(&self.bank, query, budget, max_tokens)
            .await?;
        if lines.is_empty() {
            Ok("No matching Hindsight memories found.".to_string())
        } else {
            Ok(lines.join("\n"))
        }
    }

    pub async fn retain(
        &self,
        content: &str,
        context: Option<&str>,
        document_id: Option<&str>,
    ) -> Result<String> {
        let url = format!("{}/v1/default/banks/{}/memories", self.base_url, self.bank);
        let mut item = json!({
            "content": content,
            "timestamp": Utc::now().to_rfc3339(),
            "tags": ["modesty"],
        });
        if let Some(ctx) = context {
            if !ctx.trim().is_empty() {
                item["context"] = json!(ctx.trim());
            }
        }
        if let Some(doc_id) = document_id {
            if !doc_id.trim().is_empty() {
                item["document_id"] = json!(doc_id.trim());
            }
        }
        let resp = self
            .http
            .post(&url)
            .json(&json!({
                "items": [item],
                "async": true,
            }))
            .send()
            .await
            .context("Hindsight retain request failed")?;
        if !resp.status().is_success() {
            let code = resp.status();
            let body = resp.text().await.unwrap_or_default();
            anyhow::bail!("Hindsight retain HTTP {code}: {body}");
        }
        Ok(format!("Retained to Hindsight bank '{}'.", self.bank))
    }

    pub async fn reflect(&self, query: &str, budget: &str) -> Result<String> {
        let url = format!("{}/v1/default/banks/{}/reflect", self.base_url, self.bank);
        let resp = self
            .http
            .post(&url)
            .json(&json!({
                "query": query,
                "budget": budget,
            }))
            .send()
            .await
            .context("Hindsight reflect request failed")?;
        if !resp.status().is_success() {
            let code = resp.status();
            let body = resp.text().await.unwrap_or_default();
            anyhow::bail!("Hindsight reflect HTTP {code}: {body}");
        }
        let v: Value = resp.json().await?;
        let text = v
            .get("text")
            .or_else(|| v.get("answer"))
            .and_then(|x| x.as_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| v.to_string());
        Ok(text)
    }
}

// ---------------------------------------------------------------------------
// Module 4: Per-Repo Rules & Progressive Skills
// ---------------------------------------------------------------------------

const MAX_REPO_RULES_BYTES: usize = 16 * 1024;

/// Walk upward from `cwd` to git root (stopping at `$HOME`), loading the first
/// `MODESTY.md`, `AGENTS.md`, or `.modesty/rules.md` found (capped at 16 KB).
/// Purely deterministic per `cwd` so Basalt's KV prefix cache remains intact.
pub fn load_repo_rules(cwd: &Path) -> Option<(PathBuf, String)> {
    let home = dirs::home_dir().map(|h| std::fs::canonicalize(&h).unwrap_or(h));
    let start = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let mut cur: Option<&Path> = Some(start.as_path());
    while let Some(dir) = cur {
        let candidates = [
            dir.join("MODESTY.md"),
            dir.join("AGENTS.md"),
            dir.join(".modesty").join("rules.md"),
        ];
        for cand in candidates {
            if cand.is_file() {
                if let Ok(raw) = std::fs::read_to_string(&cand) {
                    let trimmed = raw.trim();
                    if !trimmed.is_empty() {
                        let content = if trimmed.len() > MAX_REPO_RULES_BYTES {
                            let end = trimmed.floor_char_boundary(MAX_REPO_RULES_BYTES);
                            format!("{}\n[... truncated at 16 KB ...]", &trimmed[..end])
                        } else {
                            trimmed.to_string()
                        };
                        return Some((cand, content));
                    }
                }
            }
        }
        if dir.join(".git").exists() {
            break;
        }
        if let Some(ref h) = home {
            if dir == h.as_path() {
                break;
            }
        }
        cur = dir.parent();
    }
    None
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillEntry {
    pub name: String,
    pub description: String,
    pub path: PathBuf,
    pub dir: PathBuf,
    pub body: String,
    pub helper_files: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct SkillRegistry {
    skills: BTreeMap<String, SkillEntry>,
}

fn strip_yaml_quotes(s: &str) -> String {
    let t = s.trim();
    if t.len() >= 2
        && ((t.starts_with('"') && t.ends_with('"')) || (t.starts_with('\'') && t.ends_with('\'')))
    {
        t[1..t.len() - 1].to_string()
    } else {
        t.to_string()
    }
}

pub fn parse_skill_frontmatter(raw: &str, fallback_name: &str) -> (String, String, String) {
    let normalized = raw.replace("\r\n", "\n");
    let mut name: Option<String> = None;
    let mut description: Option<String> = None;
    let mut body = normalized.as_str();

    if let Some(after_open) = normalized.strip_prefix("---\n") {
        if let Some(close_pos) = after_open.find("\n---") {
            let fm = &after_open[..close_pos];
            let rest = &after_open[close_pos + 4..];
            body = rest.strip_prefix('\n').unwrap_or(rest);
            for line in fm.lines() {
                let l = line.trim();
                if l.is_empty() || l.starts_with('#') {
                    continue;
                }
                if let Some((k, v)) = l.split_once(':') {
                    let key = k.trim().to_ascii_lowercase();
                    let val = strip_yaml_quotes(v);
                    if !val.is_empty() {
                        match key.as_str() {
                            "name" => name = Some(val),
                            "description" => description = Some(val),
                            _ => {}
                        }
                    }
                }
            }
        }
    }

    let final_name = name.unwrap_or_else(|| fallback_name.to_string());
    let final_desc = description.unwrap_or_else(|| {
        body.lines()
            .map(str::trim)
            .find(|l| !l.is_empty() && !l.starts_with('#'))
            .map(|l| l.chars().take(140).collect::<String>())
            .unwrap_or_else(|| format!("Skill {final_name}"))
    });
    (final_name, final_desc, body.trim().to_string())
}

/// Render a relative path with `/` separators on every platform. Used for
/// paths shown to the model or compared as text, where Windows would otherwise
/// produce `scripts\lint.sh`. Built from components, so a Unix filename that
/// contains a backslash is left alone.
pub(crate) fn slash_path(rel: &Path) -> String {
    use std::path::Component;
    let mut out = String::new();
    for c in rel.components() {
        match c {
            Component::Prefix(p) => out.push_str(&p.as_os_str().to_string_lossy()),
            Component::RootDir => out.push('/'),
            other => {
                if !out.is_empty() && !out.ends_with('/') {
                    out.push('/');
                }
                out.push_str(&other.as_os_str().to_string_lossy());
            }
        }
    }
    out
}

fn collect_skill_helper_files(skill_dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    fn walk(base: &Path, cur: &Path, depth: usize, out: &mut Vec<String>) {
        if depth > 2 {
            return;
        }
        let Ok(entries) = std::fs::read_dir(cur) else {
            return;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                walk(base, &p, depth + 1, out);
            } else if p.is_file() {
                if let Ok(rel) = p.strip_prefix(base) {
                    let rel_s = slash_path(rel);
                    if rel_s != "SKILL.md" {
                        out.push(rel_s);
                    }
                }
            }
        }
    }
    walk(skill_dir, skill_dir, 0, &mut out);
    out.sort();
    out
}

impl SkillRegistry {
    /// Scan `<data_dir>/skills/*/SKILL.md` and `<cwd>/.modesty/skills/*/SKILL.md`.
    /// Repo-local skills override global skills of the same name.
    pub fn scan(data_dir: &Path, cwd: &Path) -> Self {
        let mut reg = Self::default();
        reg.scan_dir(&data_dir.join("skills"));
        reg.scan_dir(&cwd.join(".modesty").join("skills"));
        reg
    }

    fn scan_dir(&mut self, root: &Path) {
        let Ok(entries) = std::fs::read_dir(root) else {
            return;
        };
        let mut dirs: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        dirs.sort();
        for dir in dirs {
            let skill_md = dir.join("SKILL.md");
            if !skill_md.is_file() {
                continue;
            }
            let Ok(raw) = std::fs::read_to_string(&skill_md) else {
                continue;
            };
            let fallback_name = dir
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "skill".to_string());
            let (name, description, body) = parse_skill_frontmatter(&raw, &fallback_name);
            let key = name.trim().to_ascii_lowercase();
            let helper_files = collect_skill_helper_files(&dir);
            self.skills.insert(
                key,
                SkillEntry {
                    name,
                    description,
                    path: skill_md,
                    dir,
                    body,
                    helper_files,
                },
            );
        }
    }

    /// Deterministic sorted 1-line catalog (`- <name>: <description>`).
    pub fn render_catalog(&self) -> String {
        let mut lines = Vec::with_capacity(self.skills.len());
        for entry in self.skills.values() {
            let desc = entry.description.replace('\n', " ");
            lines.push(format!("- {}: {}", entry.name, desc.trim()));
        }
        lines.join("\n")
    }

    pub fn get(&self, name: &str) -> Option<&SkillEntry> {
        let key = name.trim().to_ascii_lowercase();
        self.skills.get(&key)
    }

    pub fn list(&self) -> Vec<&SkillEntry> {
        self.skills.values().collect()
    }

    pub fn is_empty(&self) -> bool {
        self.skills.is_empty()
    }
}

// ---------------------------------------------------------------------------
// Module 8: Smart Output Offloading (> 6 KB or > 120 lines; higher caps for
// distilled subagent reports and explicit read_file chunks)
// ---------------------------------------------------------------------------

const OFFLOAD_MAX_BYTES: usize = 6144;
const OFFLOAD_MAX_LINES: usize = 120;
const OFFLOAD_SUBAGENT_MAX_BYTES: usize = 65536;
const OFFLOAD_SUBAGENT_MAX_LINES: usize = 1600;
const OFFLOAD_READ_FILE_MAX_BYTES: usize = 24576;
const OFFLOAD_READ_FILE_MAX_LINES: usize = 500;
const OFFLOAD_HEAD_LINES: usize = 45;
const OFFLOAD_TAIL_LINES: usize = 20;
const SCRATCH_RETENTION_SECS: u64 = 7 * 24 * 60 * 60;

fn offload_thresholds_for_tool(tool_name: &str) -> (usize, usize) {
    match tool_name {
        // Subagent wait/spawn/inspect outputs are already distilled specialist reports;
        // offloading them at 6 KB forces the parent to waste extra rounds paging scratch files.
        "subagent" => (OFFLOAD_SUBAGENT_MAX_BYTES, OFFLOAD_SUBAGENT_MAX_LINES),
        // read_file already takes an explicit bounded line slice (limit <= 500);
        // keep typical bounded reads inline so reading a file or scratch chunk never re-offloads.
        "read_file" => (OFFLOAD_READ_FILE_MAX_BYTES, OFFLOAD_READ_FILE_MAX_LINES),
        _ => (OFFLOAD_MAX_BYTES, OFFLOAD_MAX_LINES),
    }
}

fn sanitize_filename_token(raw: &str, max_len: usize) -> String {
    let mut out = String::with_capacity(raw.len().min(max_len));
    for c in raw.chars() {
        if out.len() >= max_len {
            break;
        }
        if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
            out.push(c);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() {
        "x".to_string()
    } else {
        out
    }
}

pub(crate) fn set_mode_0600(#[allow(unused_variables)] path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
}

/// Offload oversized tool output (> 6144 bytes or > 120 lines) to `<data_dir>/scratch/` (`0o600`),
/// pruning scratch files older than 7 days, and returning a compact head+tail preview pointing to disk.
pub fn offload_large_tool_output(
    data_dir: &Path,
    session_id: &str,
    tool_name: &str,
    scrubbed_output: &str,
) -> String {
    let total_bytes = scrubbed_output.len();
    let lines: Vec<&str> = scrubbed_output.lines().collect();
    let total_lines = lines.len();
    let (max_bytes, max_lines) = offload_thresholds_for_tool(tool_name);
    if total_bytes <= max_bytes && total_lines <= max_lines {
        return scrubbed_output.to_string();
    }

    let scratch_dir = data_dir.join("scratch");
    let _ = std::fs::create_dir_all(&scratch_dir);

    // Best-effort prune of scratch files older than 7 days
    let now = SystemTime::now();
    if let Ok(entries) = std::fs::read_dir(&scratch_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if !p.is_file() {
                continue;
            }
            if let Ok(meta) = entry.metadata() {
                if let Ok(mtime) = meta.modified() {
                    if let Ok(age) = now.duration_since(mtime) {
                        if age.as_secs() > SCRATCH_RETENTION_SECS {
                            let _ = std::fs::remove_file(&p);
                        }
                    }
                }
            }
        }
    }

    let sess8 = sanitize_filename_token(session_id, 8);
    let tool_tok = sanitize_filename_token(tool_name, 24);
    let short_uuid = &Uuid::new_v4().to_string()[..8];
    let file_path = scratch_dir.join(format!("{sess8}_{tool_tok}_{short_uuid}.txt"));
    if std::fs::write(&file_path, scrubbed_output).is_ok() {
        set_mode_0600(&file_path);
    }

    let kb = total_bytes as f64 / 1024.0;
    if total_lines > OFFLOAD_HEAD_LINES + OFFLOAD_TAIL_LINES {
        let omitted = total_lines - OFFLOAD_HEAD_LINES - OFFLOAD_TAIL_LINES;
        let head = lines[..OFFLOAD_HEAD_LINES]
            .iter()
            .map(|l| {
                if l.len() > 400 {
                    let e = l.floor_char_boundary(400);
                    format!("{}...", &l[..e])
                } else {
                    (*l).to_string()
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        let tail = lines[total_lines - OFFLOAD_TAIL_LINES..]
            .iter()
            .map(|l| {
                if l.len() > 400 {
                    let e = l.floor_char_boundary(400);
                    format!("{}...", &l[..e])
                } else {
                    (*l).to_string()
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        format!(
            "{head}\n[... {omitted} lines / {kb:.1} KB offloaded to {} — use read_file or search_files to inspect specific lines ...]\n{tail}",
            file_path.display()
        )
    } else {
        // Few very long lines (e.g. minified JSON > 6 KB)
        let head_end = scrubbed_output.floor_char_boundary(2800.min(total_bytes));
        let tail_start = scrubbed_output.ceil_char_boundary(total_bytes.saturating_sub(1000));
        let head = &scrubbed_output[..head_end];
        let tail = &scrubbed_output[tail_start..];
        format!(
            "{head}\n[... {total_lines} lines / {kb:.1} KB offloaded to {} — use read_file or search_files to inspect specific lines ...]\n{tail}",
            file_path.display()
        )
    }
}

pub(crate) fn format_loaded_skill(reg: &SkillRegistry, name: &str) -> (bool, String) {
    if let Some(entry) = reg.get(name) {
        let mut out = format!(
            "# Skill: {}\nPath: {}\n\n{}",
            entry.name,
            entry.path.display(),
            entry.body
        );
        if !entry.helper_files.is_empty() {
            out.push_str("\n\n## Helper Files\n");
            for rel in &entry.helper_files {
                let full = entry.dir.join(rel);
                out.push_str(&format!("- {} ({})\n", rel, full.display()));
            }
        }
        (true, out)
    } else {
        let available: Vec<&str> = reg.list().into_iter().map(|s| s.name.as_str()).collect();
        if available.is_empty() {
            (
                false,
                format!("Skill '{name}' not found (no skills installed)."),
            )
        } else {
            (
                false,
                format!(
                    "Skill '{name}' not found. Available skills: {}",
                    available.join(", ")
                ),
            )
        }
    }
}
