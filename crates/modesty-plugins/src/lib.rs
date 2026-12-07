//! MCP client support (stdio + Streamable HTTP) and plugin registry
//! with scoped `secret://` injection.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout};
use tokio::sync::Mutex as AsyncMutex;

use modesty_secrets::SecretVault;

const MCP_STDIO_RPC_TIMEOUT: Duration = Duration::from_secs(30);
const MCP_HTTP_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const MCP_HTTP_REQUEST_TIMEOUT: Duration = Duration::from_secs(45);
const MAX_MCP_MESSAGE_BYTES: usize = 4 * 1024 * 1024;

// ---------------------------------------------------------------------------
// Manifest types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum PluginTransport {
    #[default]
    Stdio,
    Http,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PluginOAuthConfig {
    pub token_endpoint: String,
    pub client_id: String,
    #[serde(default)]
    pub token_endpoint_auth_method: String,
    #[serde(default)]
    pub resource: Option<String>,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub expires_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginManifest {
    pub name: String,
    #[serde(default)]
    pub transport: PluginTransport,
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub secret_scopes: Vec<String>,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// When `true`, this plugin's tool schemas are eagerly included in every turn's `tools`
    /// array rather than deferred to the compact catalog + `mcp_plugin` tool.
    #[serde(default)]
    pub eager: bool,
    /// Optional working directory for stdio MCP processes (supports `~` expansion).
    #[serde(default)]
    pub cwd: Option<String>,
    /// Optional closed allowlist of MCP tool names to expose from this plugin.
    /// When non-empty, only listed tools are registered and callable.
    #[serde(default)]
    pub tools_include: Vec<String>,
    /// Optional list of tool names explicitly classified as read-only (in addition to
    /// MCP `annotations.readOnlyHint == true`). Unknown tools fail closed as mutating.
    #[serde(default)]
    pub read_only_tools: Vec<String>,
    /// Optional built-in connector template ID (e.g. "mail", "cloudflare", "stripe", "custom_http").
    #[serde(default)]
    pub connector_id: Option<String>,
    /// Optional OAuth 2.1 metadata (for remote MCP connectors authenticated via browser sign-in).
    /// Tokens themselves are NEVER stored here — they live in `vault.enc` as `secret://<scope>/oauth_*`.
    #[serde(default)]
    pub oauth: Option<PluginOAuthConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginToolDef {
    pub plugin: String,
    pub name: String,
    pub qualified_name: String,
    pub description: String,
    pub input_schema: Value,
    #[serde(default)]
    pub read_only: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginStatusInfo {
    pub manifest: PluginManifest,
    pub connected: bool,
    pub tool_count: usize,
    pub read_only_count: usize,
    pub write_count: usize,
    pub last_error: Option<String>,
}

impl PluginToolDef {
    fn new(plugin: &str, tool: &Value) -> Self {
        let name = tool
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let description = tool
            .get("description")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let input_schema = tool
            .get("inputSchema")
            .cloned()
            .unwrap_or(json!({"type": "object"}));
        let read_only = tool
            .get("annotations")
            .and_then(|a| a.get("readOnlyHint"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let qualified_name = format!("mcp__{}__{}", plugin, name);
        PluginToolDef {
            plugin: plugin.to_string(),
            name,
            qualified_name,
            description,
            input_schema,
            read_only,
        }
    }
}

// ---------------------------------------------------------------------------
// Stdio client
// ---------------------------------------------------------------------------

async fn read_line_bounded<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    out: &mut Vec<u8>,
    max_bytes: usize,
) -> Result<usize> {
    out.clear();
    let mut exceeded = false;
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            if exceeded {
                return Err(anyhow!(
                    "MCP stdio response exceeded {} byte limit",
                    max_bytes
                ));
            }
            return Ok(out.len());
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            if exceeded || out.len() + take > max_bytes {
                // Consume through newline so subsequent RPC frames stay aligned.
                reader.consume(take);
                out.clear();
                return Err(anyhow!(
                    "MCP stdio response exceeded {} byte limit",
                    max_bytes
                ));
            }
            out.extend_from_slice(&available[..take]);
            reader.consume(take);
            return Ok(out.len());
        }
        let avail_len = available.len();
        if exceeded || out.len() + avail_len > max_bytes {
            exceeded = true;
            out.clear();
            reader.consume(avail_len);
            continue;
        }
        out.extend_from_slice(available);
        reader.consume(avail_len);
    }
}

pub struct McpStdioClient {
    plugin_name: String,
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

#[cfg(windows)]
fn kill_windows_process_tree(pid: u32) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    if pid == 0 {
        return;
    }
    let _ = std::process::Command::new("taskkill.exe")
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .creation_flags(CREATE_NO_WINDOW)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

impl Drop for McpStdioClient {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Some(pid) = self.child.id() {
            if pid > 0 && pid <= i32::MAX as u32 {
                unsafe {
                    libc::kill(-(pid as i32), libc::SIGKILL);
                }
            }
        }
        #[cfg(windows)]
        if let Some(pid) = self.child.id() {
            kill_windows_process_tree(pid);
        }
        let _ = self.child.start_kill();
    }
}

impl McpStdioClient {
    pub async fn spawn(
        manifest: &PluginManifest,
        resolved_env: &BTreeMap<String, String>,
    ) -> Result<Self> {
        let mut cmd = tokio::process::Command::new(&manifest.command);
        cmd.args(&manifest.args);
        if let Some(ref raw_cwd) = manifest.cwd {
            let trimmed = raw_cwd.trim();
            if !trimmed.is_empty() {
                let expanded = if let Some(rest) = trimmed
                    .strip_prefix("~/")
                    .or_else(|| trimmed.strip_prefix("~\\"))
                {
                    dirs::home_dir()
                        .map(|h| h.join(rest))
                        .unwrap_or_else(|| PathBuf::from(trimmed))
                } else {
                    PathBuf::from(trimmed)
                };
                cmd.current_dir(expanded);
            }
        }
        // Clear inherited host environment so secret_scopes isolation cannot be bypassed
        // by leaked parent API keys/tokens; forward only minimal OS runtime vars.
        cmd.env_clear();
        for safe_var in [
            "PATH",
            "HOME",
            "USER",
            "LOGNAME",
            "LANG",
            "LC_ALL",
            "TMPDIR",
            "TERM",
            "DISPLAY",
            "XAUTHORITY",
            "XDG_RUNTIME_DIR",
            "DBUS_SESSION_BUS_ADDRESS",
            "SSH_AUTH_SOCK",
            "MODESTY_REPO_DIR",
            "MODESTY_DATA_DIR",
            // Essential Windows OS runtime vars (Winsock, TLS, Python, AppData, Temp).
            "SYSTEMROOT",
            "WINDIR",
            "COMSPEC",
            "USERPROFILE",
            "USERNAME",
            "USERDOMAIN",
            "HOMEDRIVE",
            "HOMEPATH",
            "APPDATA",
            "LOCALAPPDATA",
            "PROGRAMDATA",
            "TEMP",
            "TMP",
            "PATHEXT",
            "PROCESSOR_ARCHITECTURE",
            "NUMBER_OF_PROCESSORS",
        ] {
            if let Ok(v) = std::env::var(safe_var) {
                cmd.env(safe_var, v);
            }
        }
        for (k, v) in resolved_env {
            cmd.env(k, v);
        }
        cmd.stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);
        #[cfg(unix)]
        cmd.process_group(0);
        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = cmd
            .spawn()
            .with_context(|| format!("failed to spawn plugin '{}'", manifest.name))?;

        let stdin = child.stdin.take().context("child stdin unavailable")?;
        let stdout = child.stdout.take().context("child stdout unavailable")?;

        Ok(Self {
            plugin_name: manifest.name.clone(),
            child,
            stdin,
            stdout: BufReader::new(stdout),
            next_id: 0,
        })
    }

    async fn rpc(&mut self, method: &str, params: Value) -> Result<Value> {
        self.next_id += 1;
        let id = self.next_id;
        let request = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        let mut line = serde_json::to_string(&request)?;
        line.push('\n');

        let plugin_name = self.plugin_name.clone();
        let stdin = &mut self.stdin;
        let stdout = &mut self.stdout;

        tokio::time::timeout(MCP_STDIO_RPC_TIMEOUT, async move {
            stdin.write_all(line.as_bytes()).await?;
            stdin.flush().await?;

            let mut raw = Vec::with_capacity(256);
            loop {
                let n = read_line_bounded(stdout, &mut raw, MAX_MCP_MESSAGE_BYTES).await?;
                if n == 0 {
                    return Err(anyhow!("plugin '{}' stdout closed", plugin_name));
                }
                let text = String::from_utf8_lossy(&raw);
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let msg: Value = match serde_json::from_str(trimmed) {
                    Ok(v) => v,
                    Err(_) => continue, // ignore non-JSON noise
                };
                // Per JSON-RPC 2.0, a response has matching `id` and NO `method` field.
                if msg.get("method").is_none() && msg.get("id").and_then(|v| v.as_u64()) == Some(id)
                {
                    if let Some(err) = msg.get("error").filter(|e| !e.is_null()) {
                        return Err(anyhow!("RPC error from '{}': {}", plugin_name, err));
                    }
                    return Ok(msg.get("result").cloned().unwrap_or(Value::Null));
                }
                // else: notification or server-initiated request, keep reading
            }
        })
        .await
        .map_err(|_| {
            anyhow!(
                "RPC '{}' to plugin '{}' timed out after {}s",
                method,
                self.plugin_name,
                MCP_STDIO_RPC_TIMEOUT.as_secs()
            )
        })?
    }

    async fn notify(&mut self, method: &str) -> Result<()> {
        let msg = json!({ "jsonrpc": "2.0", "method": method });
        let mut line = serde_json::to_string(&msg)?;
        line.push('\n');
        let stdin = &mut self.stdin;
        tokio::time::timeout(MCP_STDIO_RPC_TIMEOUT, async move {
            stdin.write_all(line.as_bytes()).await?;
            stdin.flush().await?;
            Ok::<(), anyhow::Error>(())
        })
        .await
        .map_err(|_| {
            anyhow!(
                "notify '{}' to plugin '{}' timed out after {}s",
                method,
                self.plugin_name,
                MCP_STDIO_RPC_TIMEOUT.as_secs()
            )
        })??;
        Ok(())
    }

    pub async fn initialize(&mut self) -> Result<Value> {
        let params = json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": { "name": "modesty", "version": "0.1.0" },
        });
        let result = self.rpc("initialize", params).await?;
        let _ = self.notify("notifications/initialized").await;
        Ok(result)
    }

    pub async fn list_tools(&mut self) -> Result<Vec<PluginToolDef>> {
        let mut all = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..20 {
            let params = match &cursor {
                Some(c) => json!({ "cursor": c }),
                None => json!({}),
            };
            let result = self.rpc("tools/list", params).await?;
            if let Some(tools) = result.get("tools").and_then(|t| t.as_array()) {
                for t in tools {
                    all.push(PluginToolDef::new(&self.plugin_name, t));
                }
            }
            cursor = result
                .get("nextCursor")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            if cursor.is_none() {
                break;
            }
        }
        Ok(all)
    }

    pub async fn call_tool(&mut self, name: &str, arguments: Value) -> Result<String> {
        let params = json!({ "name": name, "arguments": arguments });
        let result = self.rpc("tools/call", params).await?;
        format_tool_call_result(&self.plugin_name, name, &result)
    }

    pub async fn shutdown(&mut self) {
        #[cfg(unix)]
        if let Some(pid) = self.child.id() {
            if pid > 0 && pid <= i32::MAX as u32 {
                unsafe {
                    libc::kill(-(pid as i32), libc::SIGTERM);
                }
            }
        }
        #[cfg(windows)]
        if let Some(pid) = self.child.id() {
            kill_windows_process_tree(pid);
        }
        let _ = self.child.kill().await;
        let _ = tokio::time::timeout(Duration::from_secs(3), self.child.wait()).await;
    }
}

fn format_tool_call_result(plugin: &str, tool: &str, result: &Value) -> Result<String> {
    let mut text = String::new();
    if let Some(content) = result.get("content").and_then(|c| c.as_array()) {
        for item in content {
            if let Some(t) = item.get("text").and_then(|t| t.as_str()) {
                if !text.is_empty() {
                    text.push('\n');
                }
                text.push_str(t);
            }
        }
    }
    if text.is_empty() {
        text = result.to_string();
    }
    if result.get("isError").and_then(|v| v.as_bool()) == Some(true) {
        return Err(anyhow!("MCP tool '{}.{}' failed: {}", plugin, tool, text));
    }
    Ok(text)
}

// ---------------------------------------------------------------------------
// HTTP client (Streamable HTTP)
// ---------------------------------------------------------------------------

pub struct McpHttpClient {
    plugin: String,
    url: String,
    headers: BTreeMap<String, String>,
    client: reqwest::Client,
    session_id: Option<String>,
    next_id: u64,
}

enum HttpRpcError {
    SessionExpired(anyhow::Error),
    Other(anyhow::Error),
}

impl HttpRpcError {
    fn into_anyhow(self) -> anyhow::Error {
        match self {
            HttpRpcError::SessionExpired(e) | HttpRpcError::Other(e) => e,
        }
    }
}

impl McpHttpClient {
    pub fn new(plugin: String, url: String, headers: BTreeMap<String, String>) -> Self {
        let client = reqwest::Client::builder()
            .user_agent("Modesty/0.1")
            .connect_timeout(MCP_HTTP_CONNECT_TIMEOUT)
            .timeout(MCP_HTTP_REQUEST_TIMEOUT)
            // Disable redirects so secret headers (API keys, Mcp-Session-Id) cannot leak cross-origin.
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("build MCP HTTP client");
        Self {
            plugin,
            url,
            headers,
            client,
            session_id: None,
            next_id: 0,
        }
    }

    async fn notify(&self, method: &str) -> Result<()> {
        let body = json!({ "jsonrpc": "2.0", "method": method });
        let mut req = self.client.post(&self.url).json(&body);
        for (k, v) in &self.headers {
            req = req.header(k, v);
        }
        req = req.header("Accept", "application/json, text/event-stream");
        if let Some(sid) = &self.session_id {
            req = req.header("Mcp-Session-Id", sid);
        }
        let _ = req.send().await?;
        Ok(())
    }

    async fn rpc_once(
        &mut self,
        method: &str,
        params: &Value,
    ) -> std::result::Result<Value, HttpRpcError> {
        self.next_id += 1;
        let id = self.next_id;
        let body = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });

        let had_session = self.session_id.is_some();
        let mut req = self.client.post(&self.url).json(&body);
        for (k, v) in &self.headers {
            req = req.header(k, v);
        }
        req = req.header("Accept", "application/json, text/event-stream");
        if let Some(sid) = &self.session_id {
            req = req.header("Mcp-Session-Id", sid);
        }

        let mut resp = req
            .send()
            .await
            .with_context(|| format!("HTTP request to plugin '{}' failed", self.plugin))
            .map_err(HttpRpcError::Other)?;

        let status = resp.status();
        if let Some(sid) = resp
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
        {
            self.session_id = Some(sid.to_string());
        }

        let content_type = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();

        if let Some(cl) = resp.content_length() {
            if cl > MAX_MCP_MESSAGE_BYTES as u64 {
                return Err(HttpRpcError::Other(anyhow!(
                    "HTTP response from plugin '{}' exceeded {} byte limit (Content-Length={})",
                    self.plugin,
                    MAX_MCP_MESSAGE_BYTES,
                    cl
                )));
            }
        }

        if !status.is_success() {
            let mut err_body = Vec::new();
            while let Some(chunk) = resp.chunk().await.unwrap_or(None) {
                let take = chunk.len().min(4096usize.saturating_sub(err_body.len()));
                err_body.extend_from_slice(&chunk[..take]);
                if err_body.len() >= 4096 {
                    break;
                }
            }
            let err = anyhow!(
                "HTTP {} from plugin '{}': {}",
                status,
                self.plugin,
                String::from_utf8_lossy(&err_body).trim()
            );
            if status == reqwest::StatusCode::NOT_FOUND && had_session && method != "initialize" {
                return Err(HttpRpcError::SessionExpired(err));
            }
            return Err(HttpRpcError::Other(err));
        }

        let msg: Value = if content_type.contains("text/event-stream") {
            // Stream-parse SSE incrementally and return as soon as the matching JSON-RPC
            // response `id` arrives (avoids 45s hang on open keep-alive SSE streams).
            let mut line_buf: Vec<u8> = Vec::new();
            let mut data_lines: Vec<String> = Vec::new();
            let mut total_bytes: usize = 0;
            let mut matched: Option<Value> = None;

            let try_flush_event = |data_lines: &mut Vec<String>| -> Option<Value> {
                if data_lines.is_empty() {
                    return None;
                }
                let joined = data_lines.join("\n");
                data_lines.clear();
                let v = serde_json::from_str::<Value>(joined.trim()).ok()?;
                if v.get("method").is_none() && v.get("id").and_then(|x| x.as_u64()) == Some(id) {
                    Some(v)
                } else {
                    None
                }
            };

            while let Some(chunk) = resp
                .chunk()
                .await
                .with_context(|| format!("reading SSE chunk from plugin '{}'", self.plugin))
                .map_err(HttpRpcError::Other)?
            {
                total_bytes = total_bytes.saturating_add(chunk.len());
                if total_bytes > MAX_MCP_MESSAGE_BYTES {
                    return Err(HttpRpcError::Other(anyhow!(
                        "SSE response from plugin '{}' exceeded {} byte limit",
                        self.plugin,
                        MAX_MCP_MESSAGE_BYTES
                    )));
                }
                line_buf.extend_from_slice(&chunk);
                while let Some(nl) = line_buf.iter().position(|&b| b == b'\n') {
                    let raw_line: Vec<u8> = line_buf.drain(..=nl).collect();
                    let line = String::from_utf8_lossy(&raw_line);
                    let line = line.trim_end_matches(['\r', '\n']);
                    if line.is_empty() {
                        if let Some(v) = try_flush_event(&mut data_lines) {
                            matched = Some(v);
                            break;
                        }
                    } else if let Some(d) = line.strip_prefix("data:") {
                        data_lines.push(d.strip_prefix(' ').unwrap_or(d).to_string());
                    }
                }
                if matched.is_some() {
                    break;
                }
            }
            if matched.is_none() {
                if !line_buf.is_empty() {
                    let line = String::from_utf8_lossy(&line_buf);
                    let line = line.trim_end_matches(['\r', '\n']);
                    if let Some(d) = line.strip_prefix("data:") {
                        data_lines.push(d.strip_prefix(' ').unwrap_or(d).to_string());
                    }
                }
                matched = try_flush_event(&mut data_lines);
            }
            matched
                .ok_or_else(|| {
                    anyhow!(
                        "no matching JSON-RPC SSE response (id={id}) from '{}'",
                        self.plugin
                    )
                })
                .map_err(HttpRpcError::Other)?
        } else {
            let mut raw_body: Vec<u8> = Vec::new();
            while let Some(chunk) = resp
                .chunk()
                .await
                .with_context(|| format!("reading HTTP response from plugin '{}'", self.plugin))
                .map_err(HttpRpcError::Other)?
            {
                if raw_body.len().saturating_add(chunk.len()) > MAX_MCP_MESSAGE_BYTES {
                    return Err(HttpRpcError::Other(anyhow!(
                        "HTTP response from plugin '{}' exceeded {} byte limit",
                        self.plugin,
                        MAX_MCP_MESSAGE_BYTES
                    )));
                }
                raw_body.extend_from_slice(&chunk);
            }
            let text = String::from_utf8_lossy(&raw_body);
            serde_json::from_str(&text)
                .with_context(|| format!("invalid JSON response from '{}'", self.plugin))
                .map_err(HttpRpcError::Other)?
        };

        if let Some(err) = msg.get("error").filter(|e| !e.is_null()) {
            return Err(HttpRpcError::Other(anyhow!(
                "RPC error from '{}': {}",
                self.plugin,
                err
            )));
        }
        Ok(msg.get("result").cloned().unwrap_or(Value::Null))
    }

    async fn rpc(&mut self, method: &str, params: Value) -> Result<Value> {
        match self.rpc_once(method, &params).await {
            Ok(v) => Ok(v),
            Err(HttpRpcError::SessionExpired(first_err)) => {
                // Per Streamable HTTP MCP spec, HTTP 404 with an existing Mcp-Session-Id
                // indicates the remote server expired/restarted the session. Clear the stale
                // session ID, re-run initialize once, and retry the original RPC.
                tracing::warn!(
                    "HTTP MCP plugin '{}' session expired ({}); re-initializing and retrying '{}'",
                    self.plugin,
                    first_err,
                    method
                );
                self.session_id = None;
                let init_params = json!({
                    "protocolVersion": "2024-11-05",
                    "capabilities": {},
                    "clientInfo": { "name": "modesty", "version": "0.1.0" },
                });
                self.rpc_once("initialize", &init_params)
                    .await
                    .map_err(HttpRpcError::into_anyhow)
                    .with_context(|| {
                        format!(
                            "re-initializing expired MCP HTTP session for plugin '{}'",
                            self.plugin
                        )
                    })?;
                let _ = self.notify("notifications/initialized").await;
                self.rpc_once(method, &params)
                    .await
                    .map_err(HttpRpcError::into_anyhow)
            }
            Err(HttpRpcError::Other(err)) => Err(err),
        }
    }

    pub async fn initialize(&mut self) -> Result<Value> {
        let params = json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": { "name": "modesty", "version": "0.1.0" },
        });
        let res = self.rpc("initialize", params).await?;
        let _ = self.notify("notifications/initialized").await;
        Ok(res)
    }

    pub async fn list_tools(&mut self) -> Result<Vec<PluginToolDef>> {
        let mut all = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..20 {
            let params = match &cursor {
                Some(c) => json!({ "cursor": c }),
                None => json!({}),
            };
            let result = self.rpc("tools/list", params).await?;
            if let Some(tools) = result.get("tools").and_then(|t| t.as_array()) {
                for t in tools {
                    all.push(PluginToolDef::new(&self.plugin, t));
                }
            }
            cursor = result
                .get("nextCursor")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            if cursor.is_none() {
                break;
            }
        }
        Ok(all)
    }

    pub async fn call_tool(&mut self, name: &str, arguments: Value) -> Result<String> {
        let params = json!({ "name": name, "arguments": arguments });
        let result = self.rpc("tools/call", params).await?;
        format_tool_call_result(&self.plugin, name, &result)
    }
}

// ---------------------------------------------------------------------------
// Unified client
// ---------------------------------------------------------------------------

pub enum McpClient {
    Stdio(Box<McpStdioClient>),
    Http(McpHttpClient),
}

impl McpClient {
    pub async fn initialize(&mut self) -> Result<Value> {
        match self {
            McpClient::Stdio(c) => c.initialize().await,
            McpClient::Http(c) => c.initialize().await,
        }
    }

    pub async fn list_tools(&mut self) -> Result<Vec<PluginToolDef>> {
        match self {
            McpClient::Stdio(c) => c.list_tools().await,
            McpClient::Http(c) => c.list_tools().await,
        }
    }

    pub async fn call_tool(&mut self, name: &str, arguments: Value) -> Result<String> {
        match self {
            McpClient::Stdio(c) => c.call_tool(name, arguments).await,
            McpClient::Http(c) => c.call_tool(name, arguments).await,
        }
    }

    pub async fn shutdown(&mut self) {
        if let McpClient::Stdio(c) = self {
            c.shutdown().await;
        }
    }
}

// ---------------------------------------------------------------------------
// Registry
// ---------------------------------------------------------------------------

pub struct PluginRegistry {
    manifests: Vec<PluginManifest>,
    clients: HashMap<String, Arc<AsyncMutex<McpClient>>>,
    tools: Vec<PluginToolDef>,
    errors: HashMap<String, String>,
}

/// A prepared connection snapshot: manifest plus its resolved secrets, safe to
/// use after both `plugins.lock()` and `vault.read()` have been dropped.
pub type PreparedConnection = (PluginManifest, BTreeMap<String, String>);
/// Early-exit result for a manifest that never reached a handshake.
pub type EarlyConnectionResult = (String, Result<usize, String>);

impl Default for PluginRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl PluginRegistry {
    pub fn new() -> Self {
        Self {
            manifests: Vec::new(),
            clients: HashMap::new(),
            tools: Vec::new(),
            errors: HashMap::new(),
        }
    }

    pub fn load_manifests_from_dir(dir: impl AsRef<Path>) -> Result<Vec<PluginManifest>> {
        let dir = dir.as_ref();
        let mut manifests = Vec::new();
        if !dir.exists() {
            return Ok(manifests);
        }
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let path: PathBuf = entry.path();
            let manifest_path = if path.is_dir() {
                path.join("manifest.toml")
            } else {
                path.clone()
            };
            if !manifest_path.exists()
                || manifest_path
                    .extension()
                    .map(|e| e != "toml")
                    .unwrap_or(true)
            {
                continue;
            }
            let text = std::fs::read_to_string(&manifest_path)
                .with_context(|| format!("reading {}", manifest_path.display()))?;
            let manifest: PluginManifest = toml::from_str(&text)
                .with_context(|| format!("parsing {}", manifest_path.display()))?;
            manifests.push(manifest);
        }
        manifests.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(manifests)
    }

    pub fn register_manifest(&mut self, manifest: PluginManifest) {
        self.manifests.retain(|m| m.name != manifest.name);
        self.manifests.push(manifest);
        self.manifests.sort_by(|a, b| a.name.cmp(&b.name));
    }

    pub fn replace_manifests(&mut self, mut manifests: Vec<PluginManifest>) {
        manifests.sort_by(|a, b| a.name.cmp(&b.name));
        self.manifests = manifests;
    }

    pub fn record_error(&mut self, plugin: impl Into<String>, err: impl Into<String>) {
        self.errors.insert(plugin.into(), err.into());
    }

    pub fn clear_error(&mut self, plugin: &str) {
        self.errors.remove(plugin);
    }

    pub fn last_error(&self, plugin: &str) -> Option<&str> {
        self.errors.get(plugin).map(String::as_str)
    }

    pub fn is_connected(&self, plugin: &str) -> bool {
        self.clients.contains_key(plugin)
    }

    /// Disconnect a plugin client and drop its registered tools while keeping its manifest.
    /// Returns the detached client handle so callers can drop the registry lock before `shutdown().await`.
    pub fn disconnect_plugin(&mut self, name: &str) -> Option<Arc<AsyncMutex<McpClient>>> {
        self.tools.retain(|t| t.plugin != name);
        self.clients.remove(name)
    }

    /// Remove a plugin's manifest, tools, errors, and live client handle.
    /// Returns the detached client handle so callers can drop the registry lock before `shutdown().await`.
    pub fn remove_plugin(&mut self, name: &str) -> Option<Arc<AsyncMutex<McpClient>>> {
        self.manifests.retain(|m| m.name != name);
        self.tools.retain(|t| t.plugin != name);
        self.errors.remove(name);
        self.clients.remove(name)
    }

    /// Snapshot connection state for every registered manifest.
    pub fn plugin_statuses(&self) -> Vec<PluginStatusInfo> {
        self.manifests
            .iter()
            .map(|m| {
                let connected = self.clients.contains_key(&m.name);
                let mut tool_count = 0usize;
                let mut read_only_count = 0usize;
                let mut write_count = 0usize;
                for t in self.tools.iter().filter(|t| t.plugin == m.name) {
                    tool_count += 1;
                    if t.read_only {
                        read_only_count += 1;
                    } else {
                        write_count += 1;
                    }
                }
                PluginStatusInfo {
                    manifest: m.clone(),
                    connected,
                    tool_count,
                    read_only_count,
                    write_count,
                    last_error: self.errors.get(&m.name).cloned(),
                }
            })
            .collect()
    }

    /// Return `true` only when the plugin tool is explicitly marked read-only by
    /// MCP `annotations.readOnlyHint == true` or manifest `read_only_tools`.
    /// Unknown plugins/tools fail closed (`false`).
    pub fn is_tool_read_only(&self, plugin: &str, tool: &str) -> bool {
        if let Some(m) = self.manifests.iter().find(|m| m.name == plugin) {
            if m.read_only_tools.iter().any(|ro| ro == tool) {
                return true;
            }
        }
        self.tools
            .iter()
            .find(|t| t.plugin == plugin && t.name == tool)
            .map(|t| t.read_only)
            .unwrap_or(false)
    }

    /// Prepare connection credentials for a single registered manifest.
    pub fn prepare_single_connection(
        &self,
        name: &str,
        vault: &SecretVault,
    ) -> Result<(PluginManifest, BTreeMap<String, String>), String> {
        let manifest = self
            .manifests
            .iter()
            .find(|m| m.name == name)
            .ok_or_else(|| format!("plugin '{name}' is not registered"))?;
        if !manifest.enabled {
            return Err("disabled".to_string());
        }
        Self::prepare_manifest_env_or_headers(manifest, vault)
    }

    pub fn prepare_manifest_env_or_headers(
        manifest: &PluginManifest,
        vault: &SecretVault,
    ) -> Result<(PluginManifest, BTreeMap<String, String>), String> {
        match manifest.transport {
            PluginTransport::Stdio => {
                Self::resolve_manifest_kv(vault, &manifest.env, &manifest.secret_scopes)
                    .map(|env| (manifest.clone(), env))
            }
            PluginTransport::Http => {
                Self::resolve_manifest_kv(vault, &manifest.headers, &manifest.secret_scopes)
                    .map(|hdrs| (manifest.clone(), hdrs))
            }
        }
    }

    /// Test connecting to a manifest (handshake + `tools/list`), then cleanly shut down the probe client.
    pub async fn test_manifest_connection(
        manifest: &PluginManifest,
        resolved: &BTreeMap<String, String>,
    ) -> Result<Vec<PluginToolDef>, String> {
        let (mut client, tools) = Self::connect_one(manifest, resolved).await?;
        client.shutdown().await;
        Ok(tools)
    }

    fn resolve_manifest_kv(
        vault: &SecretVault,
        entries: &BTreeMap<String, String>,
        allowed_scopes: &[String],
    ) -> Result<BTreeMap<String, String>, String> {
        let mut out = BTreeMap::new();
        for (k, v) in entries {
            if v.starts_with("secret://") {
                let resolved = vault
                    .resolve_handle(v, allowed_scopes)
                    .map_err(|e| e.to_string())?;
                out.insert(k.clone(), resolved);
            } else if let Some(idx) = v.find("secret://") {
                // Support inline handles such as "Bearer secret://firm/token".
                let prefix = &v[..idx];
                let rest = &v[idx..];
                let end = rest.find(|c: char| c.is_whitespace()).unwrap_or(rest.len());
                let handle = &rest[..end];
                let suffix = &rest[end..];
                let resolved = vault
                    .resolve_handle(handle, allowed_scopes)
                    .map_err(|e| e.to_string())?;
                out.insert(k.clone(), format!("{prefix}{resolved}{suffix}"));
            } else {
                out.insert(k.clone(), v.clone());
            }
        }
        Ok(out)
    }

    /// Snapshot enabled manifests with resolved secrets so callers can drop both
    /// `plugins.lock()` and `vault.read()` before running slow MCP handshakes.
    pub fn prepare_enabled_connections(
        &self,
        vault: &SecretVault,
    ) -> (Vec<PreparedConnection>, Vec<EarlyConnectionResult>) {
        let mut ready = Vec::new();
        let mut early_results = Vec::new();
        for manifest in &self.manifests {
            if !manifest.enabled {
                early_results.push((manifest.name.clone(), Err("disabled".to_string())));
                continue;
            }
            let prep = match manifest.transport {
                PluginTransport::Stdio => {
                    Self::resolve_manifest_kv(vault, &manifest.env, &manifest.secret_scopes)
                        .map(|env| (manifest.clone(), env))
                }
                PluginTransport::Http => {
                    Self::resolve_manifest_kv(vault, &manifest.headers, &manifest.secret_scopes)
                        .map(|hdrs| (manifest.clone(), hdrs))
                }
            };
            match prep {
                Err(err) => early_results.push((manifest.name.clone(), Err(err))),
                Ok(pair) => ready.push(pair),
            }
        }
        (ready, early_results)
    }

    /// Connect a single prepared plugin without holding any `PluginRegistry` lock.
    pub async fn connect_prepared(
        manifest: PluginManifest,
        resolved: BTreeMap<String, String>,
    ) -> (String, Result<(McpClient, Vec<PluginToolDef>), String>) {
        let name = manifest.name.clone();
        let res = Self::connect_one(&manifest, &resolved).await;
        (name, res)
    }

    /// Register an already-connected plugin client and its discovered tools under a short lock.
    pub fn register_connected(
        &mut self,
        name: String,
        client: McpClient,
        tools: Vec<PluginToolDef>,
    ) -> usize {
        let count = tools.len();
        self.tools.retain(|t| t.plugin != name);
        self.tools.extend(tools);
        self.errors.remove(&name);
        self.clients.insert(name, Arc::new(AsyncMutex::new(client)));
        count
    }

    pub async fn start_all(&mut self, vault: &SecretVault) -> Vec<(String, Result<usize, String>)> {
        let (ready, mut results) = self.prepare_enabled_connections(vault);
        for (name, res) in &results {
            if let Err(err) = res {
                if err != "disabled" {
                    self.errors.insert(name.clone(), err.clone());
                } else {
                    self.errors.remove(name);
                }
            }
        }
        let mut join_set = tokio::task::JoinSet::new();
        for (m, resolved) in ready {
            join_set.spawn(Self::connect_prepared(m, resolved));
        }
        while let Some(joined) = join_set.join_next().await {
            if let Ok((name, res)) = joined {
                match res {
                    Ok((client, tools)) => {
                        let count = self.register_connected(name.clone(), client, tools);
                        results.push((name, Ok(count)));
                    }
                    Err(err) => {
                        self.errors.insert(name.clone(), err.clone());
                        results.push((name, Err(err)));
                    }
                }
            }
        }
        results
    }

    async fn connect_one(
        manifest: &PluginManifest,
        resolved: &BTreeMap<String, String>,
    ) -> Result<(McpClient, Vec<PluginToolDef>), String> {
        let mut client = match manifest.transport {
            PluginTransport::Stdio => {
                let client = McpStdioClient::spawn(manifest, resolved)
                    .await
                    .map_err(|e| e.to_string())?;
                McpClient::Stdio(Box::new(client))
            }
            PluginTransport::Http => {
                let url = manifest
                    .url
                    .clone()
                    .ok_or_else(|| "missing url for http plugin".to_string())?;
                McpClient::Http(McpHttpClient::new(
                    manifest.name.clone(),
                    url,
                    resolved.clone(),
                ))
            }
        };
        client.initialize().await.map_err(|e| e.to_string())?;
        let mut tools = client.list_tools().await.map_err(|e| e.to_string())?;
        if !manifest.tools_include.is_empty() {
            let allowed: HashSet<&str> =
                manifest.tools_include.iter().map(String::as_str).collect();
            tools.retain(|t| allowed.contains(t.name.as_str()));
        }
        if !manifest.read_only_tools.is_empty() {
            let ro_set: HashSet<&str> = manifest
                .read_only_tools
                .iter()
                .map(String::as_str)
                .collect();
            for t in &mut tools {
                if ro_set.contains(t.name.as_str()) {
                    t.read_only = true;
                }
            }
        }
        Ok((client, tools))
    }

    pub fn list_tools(&self) -> Vec<PluginToolDef> {
        self.tools.clone()
    }

    pub fn tool_count(&self) -> usize {
        self.tools.len()
    }

    pub fn list_manifests(&self) -> Vec<PluginManifest> {
        self.manifests.clone()
    }

    /// Return the per-plugin client lock so callers can drop any outer registry lock
    /// before awaiting network or stdio RPC I/O.
    pub fn get_client(&self, plugin: &str) -> Option<Arc<AsyncMutex<McpClient>>> {
        self.clients.get(plugin).cloned()
    }

    /// Resolve a qualified tool name (`mcp__<plugin>__<tool>`) into `(plugin, tool)`.
    /// Checks registered tool specs first, then matches plugin names sorted by descending
    /// length so prefix-overlapping names (e.g. `fs` vs `fs__local`) never misroute.
    pub fn resolve_qualified(&self, qualified_name: &str) -> Result<(String, String)> {
        if let Some(td) = self
            .tools
            .iter()
            .find(|t| t.qualified_name == qualified_name)
        {
            return Ok((td.plugin.clone(), td.name.clone()));
        }
        let prefix = "mcp__";
        let rest = qualified_name
            .strip_prefix(prefix)
            .ok_or_else(|| anyhow!("invalid qualified name '{}'", qualified_name))?;

        let mut names_set: HashSet<&str> = HashSet::new();
        for m in &self.manifests {
            names_set.insert(m.name.as_str());
        }
        for k in self.clients.keys() {
            names_set.insert(k.as_str());
        }
        let mut names: Vec<&str> = names_set.into_iter().collect();
        names.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));

        for name in names {
            let pat = format!("{}__", name);
            if let Some(tool) = rest.strip_prefix(&pat) {
                if !tool.is_empty() {
                    return Ok((name.to_string(), tool.to_string()));
                }
            }
        }
        Err(anyhow!("no plugin found for '{}'", qualified_name))
    }

    pub fn is_tool_allowed(&self, plugin: &str, tool: &str) -> bool {
        if let Some(m) = self.manifests.iter().find(|m| m.name == plugin) {
            if !m.tools_include.is_empty() {
                return m.tools_include.iter().any(|allowed| allowed == tool);
            }
        }
        true
    }

    /// Resolve a qualified tool name and return `(plugin, tool, client_arc)` so callers
    /// can execute the RPC without holding any outer `PluginRegistry` lock.
    pub fn resolve_qualified_client(
        &self,
        qualified_name: &str,
    ) -> Result<(String, String, Arc<AsyncMutex<McpClient>>)> {
        let (plugin, tool) = self.resolve_qualified(qualified_name)?;
        if !self.is_tool_allowed(&plugin, &tool) {
            return Err(anyhow!(
                "tool '{}' on plugin '{}' is not in tools_include allowlist",
                tool,
                plugin
            ));
        }
        let client = self
            .get_client(&plugin)
            .ok_or_else(|| anyhow!("plugin '{}' not started", plugin))?;
        Ok((plugin, tool, client))
    }

    /// Invoke a tool on a detached per-plugin client handle without holding any registry lock.
    pub async fn call_tool_detached(
        client: Arc<AsyncMutex<McpClient>>,
        tool: &str,
        arguments: Value,
    ) -> Result<String> {
        let mut guard = client.lock().await;
        guard.call_tool(tool, arguments).await
    }

    pub async fn call_qualified(
        &mut self,
        qualified_name: &str,
        arguments: Value,
    ) -> Result<String> {
        let (plugin, tool) = self.resolve_qualified(qualified_name)?;
        self.call_tool(&plugin, &tool, arguments).await
    }

    pub async fn call_tool(
        &mut self,
        plugin: &str,
        tool: &str,
        arguments: Value,
    ) -> Result<String> {
        if !self.is_tool_allowed(plugin, tool) {
            return Err(anyhow!(
                "tool '{}' on plugin '{}' is not in tools_include allowlist",
                tool,
                plugin
            ));
        }
        let client = self
            .clients
            .get(plugin)
            .cloned()
            .ok_or_else(|| anyhow!("plugin '{}' not started", plugin))?;
        Self::call_tool_detached(client, tool, arguments).await
    }

    pub async fn shutdown_all(&mut self) {
        let clients: Vec<Arc<AsyncMutex<McpClient>>> =
            self.clients.drain().map(|(_, c)| c).collect();
        for client in clients {
            let mut guard = client.lock().await;
            guard.shutdown().await;
        }
    }

    pub fn openai_tool_specs(&self) -> Vec<Value> {
        self.tools
            .iter()
            .map(|t| {
                json!({
                    "type": "function",
                    "function": {
                        "name": t.qualified_name,
                        "description": t.description,
                        "parameters": t.input_schema,
                    }
                })
            })
            .collect()
    }

    /// Return compacted OpenAI tool specs (trimming verbose JSON Schema metadata and
    /// long descriptions) optionally filtered to eager plugins (`eager_plugins` allow-list
    /// OR manifests with `eager = true`).
    pub fn openai_tool_specs_compact(&self, eager_plugins: Option<&[String]>) -> Vec<Value> {
        self.tools
            .iter()
            .filter(|t| {
                let Some(allow) = eager_plugins else {
                    return true;
                };
                if allow
                    .iter()
                    .any(|p| p.trim() == "*" || p.trim().eq_ignore_ascii_case("all"))
                {
                    return true;
                }
                if allow
                    .iter()
                    .any(|p| p.trim().eq_ignore_ascii_case(&t.plugin))
                {
                    return true;
                }
                self.manifests
                    .iter()
                    .find(|m| m.name.eq_ignore_ascii_case(&t.plugin))
                    .map(|m| m.eager)
                    .unwrap_or(false)
            })
            .map(|t| {
                json!({
                    "type": "function",
                    "function": {
                        "name": t.qualified_name,
                        "description": compact_text(&t.description, 220),
                        "parameters": compact_tool_schema(&t.input_schema),
                    }
                })
            })
            .collect()
    }

    /// Render a deterministic, sorted 1-line-per-plugin catalog of deferred MCP plugins
    /// (installed plugins that pass `allowed_plugins` and are not already eagerly loaded).
    pub fn deferred_plugin_catalog(
        &self,
        allowed_plugins: Option<&[String]>,
        eager_plugins: &[String],
    ) -> String {
        let mut by_plugin: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for t in &self.tools {
            if let Some(allowed) = allowed_plugins {
                let allow_all = allowed
                    .iter()
                    .any(|p| p.trim() == "*" || p.trim().eq_ignore_ascii_case("all"));
                if !allow_all
                    && !allowed
                        .iter()
                        .any(|p| p.trim().eq_ignore_ascii_case(&t.plugin))
                {
                    continue;
                }
            }
            let is_eager = eager_plugins.iter().any(|p| {
                p.trim() == "*"
                    || p.trim().eq_ignore_ascii_case("all")
                    || p.trim().eq_ignore_ascii_case(&t.plugin)
            }) || self
                .manifests
                .iter()
                .find(|m| m.name.eq_ignore_ascii_case(&t.plugin))
                .map(|m| m.eager)
                .unwrap_or(false);
            if is_eager {
                continue;
            }
            by_plugin
                .entry(t.plugin.as_str())
                .or_default()
                .push(t.name.as_str());
        }
        let mut lines = Vec::with_capacity(by_plugin.len());
        for (plugin, mut tool_names) in by_plugin {
            tool_names.sort_unstable();
            let desc = self
                .manifests
                .iter()
                .find(|m| m.name.eq_ignore_ascii_case(plugin))
                .map(|m| compact_text(&m.description, 110))
                .unwrap_or_default();
            if desc.is_empty() {
                lines.push(format!(
                    "- `{plugin}` ({}): {}",
                    tool_names.len(),
                    tool_names.join(", ")
                ));
            } else {
                lines.push(format!(
                    "- `{plugin}` ({}): {} — {}",
                    tool_names.len(),
                    tool_names.join(", "),
                    desc
                ));
            }
        }
        lines.join("\n")
    }

    /// Return detailed tool schemas for a single plugin (used by `mcp_plugin(action="describe")`).
    pub fn describe_plugin(
        &self,
        plugin_name: &str,
        allowed_plugins: Option<&[String]>,
    ) -> Result<String> {
        let target = plugin_name.trim();
        if target.is_empty() {
            return Err(anyhow!("plugin name is required"));
        }
        if let Some(allowed) = allowed_plugins {
            let allow_all = allowed
                .iter()
                .any(|p| p.trim() == "*" || p.trim().eq_ignore_ascii_case("all"));
            if !allow_all
                && !allowed
                    .iter()
                    .any(|p| p.trim().eq_ignore_ascii_case(target))
            {
                return Err(anyhow!(
                    "plugin '{target}' is not enabled in the active scope"
                ));
            }
        }
        let mut matching: Vec<&PluginToolDef> = self
            .tools
            .iter()
            .filter(|t| t.plugin.eq_ignore_ascii_case(target))
            .collect();
        matching.sort_by(|a, b| a.name.cmp(&b.name));
        if matching.is_empty() {
            let mut avail: Vec<&str> = self
                .tools
                .iter()
                .filter(|t| match allowed_plugins {
                    None => true,
                    Some(allowed) => {
                        allowed
                            .iter()
                            .any(|p| p.trim() == "*" || p.trim().eq_ignore_ascii_case("all"))
                            || allowed
                                .iter()
                                .any(|p| p.trim().eq_ignore_ascii_case(&t.plugin))
                    }
                })
                .map(|t| t.plugin.as_str())
                .collect::<HashSet<_>>()
                .into_iter()
                .collect();
            avail.sort_unstable();
            return Err(anyhow!(
                "no loaded tools for plugin '{target}'. Available plugins: {}",
                avail.join(", ")
            ));
        }
        let payload: Vec<Value> = matching
            .into_iter()
            .map(|t| {
                json!({
                    "plugin": t.plugin,
                    "tool": t.name,
                    "qualified_name": t.qualified_name,
                    "read_only": t.read_only,
                    "description": compact_text(&t.description, 320),
                    "parameters": compact_tool_schema(&t.input_schema),
                })
            })
            .collect();
        Ok(serde_json::to_string_pretty(&payload)?)
    }
}

fn compact_text(input: &str, max_chars: usize) -> String {
    let collapsed: String = input.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= max_chars {
        return collapsed;
    }
    let keep = max_chars.saturating_sub(1);
    let mut out: String = collapsed.chars().take(keep).collect();
    out.push('…');
    out
}

/// Strip noisy JSON Schema metadata (`$schema`, `title`, `examples`, `$id`, `$comment`)
/// while preserving actual parameter names inside `"properties"`, `"$defs"`, `"definitions"`,
/// and `"patternProperties"`, with a recursion depth cap against hostile schemas.
pub fn compact_tool_schema(schema: &Value) -> Value {
    compact_schema_node(schema, 0, false)
}

fn compact_schema_node(node: &Value, depth: usize, in_named_map: bool) -> Value {
    const MAX_SCHEMA_DEPTH: usize = 32;
    if depth >= MAX_SCHEMA_DEPTH {
        return Value::Object(serde_json::Map::new());
    }
    match node {
        Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len());
            for (k, v) in map {
                if !in_named_map
                    && matches!(
                        k.as_str(),
                        "$schema" | "title" | "examples" | "$id" | "$comment"
                    )
                {
                    continue;
                }
                if !in_named_map && k == "description" {
                    if let Some(s) = v.as_str() {
                        let limit = if depth == 0 { 200 } else { 140 };
                        let trimmed = compact_text(s, limit);
                        if !trimmed.is_empty() {
                            out.insert(k.clone(), Value::String(trimmed));
                        }
                        continue;
                    }
                }
                let child_is_named_map = !in_named_map
                    && matches!(
                        k.as_str(),
                        "properties" | "$defs" | "definitions" | "patternProperties"
                    );
                out.insert(
                    k.clone(),
                    compact_schema_node(v, depth + 1, child_is_named_map),
                );
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(
            arr.iter()
                .map(|v| compact_schema_node(v, depth + 1, false))
                .collect(),
        ),
        other => other.clone(),
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn load_manifests_stdio_and_http() {
        let dir = tempfile::tempdir().unwrap();
        let stdio_dir = dir.path().join("fs");
        let http_dir = dir.path().join("web");
        std::fs::create_dir_all(&stdio_dir).unwrap();
        std::fs::create_dir_all(&http_dir).unwrap();

        std::fs::write(
            stdio_dir.join("manifest.toml"),
            r#"
name = "fs"
transport = "stdio"
command = "python3"
args = ["-u", "server.py"]
description = "filesystem plugin"
"#,
        )
        .unwrap();

        std::fs::write(
            http_dir.join("manifest.toml"),
            r#"
name = "web"
transport = "http"
url = "https://example.com/mcp"
headers = { Authorization = "secret://web/token" }
secret_scopes = ["web"]
"#,
        )
        .unwrap();

        let manifests = PluginRegistry::load_manifests_from_dir(dir.path()).unwrap();
        assert_eq!(manifests.len(), 2);
        let fs = manifests.iter().find(|m| m.name == "fs").unwrap();
        assert_eq!(fs.transport, PluginTransport::Stdio);
        assert_eq!(fs.command, "python3");
        let web = manifests.iter().find(|m| m.name == "web").unwrap();
        assert_eq!(web.transport, PluginTransport::Http);
        assert_eq!(web.url.as_deref(), Some("https://example.com/mcp"));
    }

    #[test]
    fn openai_tool_specs_shape() {
        let mut reg = PluginRegistry::new();
        reg.tools.push(PluginToolDef {
            plugin: "fs".into(),
            name: "read".into(),
            qualified_name: "mcp__fs__read".into(),
            description: "read a file".into(),
            input_schema: json!({"type": "object", "properties": {"path": {"type": "string"}}}),
            read_only: true,
        });
        let specs = reg.openai_tool_specs();
        assert_eq!(specs.len(), 1);
        assert_eq!(specs[0]["type"], "function");
        assert_eq!(specs[0]["function"]["name"], "mcp__fs__read");
        assert_eq!(specs[0]["function"]["description"], "read a file");
        assert!(specs[0]["function"]["parameters"]["properties"]["path"].is_object());
    }

    #[tokio::test]
    async fn stdio_roundtrip_mock_server() {
        let script = r#"
import sys, json
for line in sys.stdin:
    line = line.strip()
    if not line: continue
    msg = json.loads(line)
    if msg.get("method") == "initialize":
        resp = {"jsonrpc":"2.0","id":msg["id"],"result":{"protocolVersion":"2024-11-05","capabilities":{},"serverInfo":{"name":"mock"}}}
    elif msg.get("method") == "tools/list":
        resp = {"jsonrpc":"2.0","id":msg["id"],"result":{"tools":[{"name":"echo","description":"echo tool","inputSchema":{"type":"object"}}]}}
    elif msg.get("method") == "tools/call":
        resp = {"jsonrpc":"2.0","id":msg["id"],"result":{"content":[{"type":"text","text":"pong"}]}}
    else:
        continue
    sys.stdout.write(json.dumps(resp) + "\n")
    sys.stdout.flush()
"#;
        let manifest = PluginManifest {
            name: "mock".into(),
            transport: PluginTransport::Stdio,
            command: if cfg!(windows) { "python" } else { "python3" }.into(),
            args: vec!["-u".into(), "-c".into(), script.into()],
            url: None,
            headers: BTreeMap::new(),
            env: BTreeMap::new(),
            secret_scopes: vec![],
            description: "mock".into(),
            enabled: true,
            eager: false,
            cwd: None,
            tools_include: vec![],
            read_only_tools: vec![],
            connector_id: None,
            oauth: None,
        };

        let mut client = McpStdioClient::spawn(&manifest, &BTreeMap::new())
            .await
            .unwrap();
        let init = client.initialize().await.unwrap();
        assert!(init.get("serverInfo").is_some());

        let tools = client.list_tools().await.unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].qualified_name, "mcp__mock__echo");

        let out = client
            .call_tool("echo", json!({"msg": "hi"}))
            .await
            .unwrap();
        assert_eq!(out, "pong");

        client.shutdown().await;
    }

    #[test]
    fn resolve_qualified_prefers_longest_matching_plugin_name() {
        let mut reg = PluginRegistry::new();
        // Register shorter prefix first to verify descending-length matching
        reg.register_manifest(PluginManifest {
            name: "fs".into(),
            transport: PluginTransport::Stdio,
            command: "true".into(),
            args: vec![],
            url: None,
            headers: BTreeMap::new(),
            env: BTreeMap::new(),
            secret_scopes: vec![],
            description: "short".into(),
            enabled: true,
            eager: false,
            cwd: None,
            tools_include: vec![],
            read_only_tools: vec![],
            connector_id: None,
            oauth: None,
        });
        reg.register_manifest(PluginManifest {
            name: "fs__local".into(),
            transport: PluginTransport::Stdio,
            command: "true".into(),
            args: vec![],
            url: None,
            headers: BTreeMap::new(),
            env: BTreeMap::new(),
            secret_scopes: vec![],
            description: "longer prefix".into(),
            enabled: true,
            eager: false,
            cwd: None,
            tools_include: vec![],
            read_only_tools: vec![],
            connector_id: None,
            oauth: None,
        });

        let (p1, t1) = reg.resolve_qualified("mcp__fs__local__read").unwrap();
        assert_eq!(p1, "fs__local");
        assert_eq!(t1, "read");

        let (p2, t2) = reg.resolve_qualified("mcp__fs__read").unwrap();
        assert_eq!(p2, "fs");
        assert_eq!(t2, "read");
    }

    #[tokio::test]
    async fn read_line_bounded_rejects_oversized_messages() {
        let oversized = [b'a'; 128];
        let mut reader = BufReader::new(&oversized[..]);
        let mut out = Vec::new();
        let err = read_line_bounded(&mut reader, &mut out, 64)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("exceeded"));

        let small = b"{\"ok\":true}\n";
        let mut reader2 = BufReader::new(&small[..]);
        let n = read_line_bounded(&mut reader2, &mut out, 64).await.unwrap();
        assert_eq!(n, small.len());
        assert_eq!(&out[..], small);
    }

    #[test]
    fn compact_tool_schema_strips_noise_and_defers_idle_plugins() {
        let mut reg = PluginRegistry::new();
        reg.register_manifest(PluginManifest {
            name: "fleet".into(),
            transport: PluginTransport::Stdio,
            command: "true".into(),
            args: vec![],
            url: None,
            headers: BTreeMap::new(),
            env: BTreeMap::new(),
            secret_scopes: vec![],
            description: "Fleet relay tools".into(),
            enabled: true,
            eager: false,
            cwd: None,
            tools_include: vec![],
            read_only_tools: vec![],
            connector_id: None,
            oauth: None,
        });
        reg.register_manifest(PluginManifest {
            name: "heavy".into(),
            transport: PluginTransport::Stdio,
            command: "true".into(),
            args: vec![],
            url: None,
            headers: BTreeMap::new(),
            env: BTreeMap::new(),
            secret_scopes: vec![],
            description: "Big document parser".into(),
            enabled: true,
            eager: false,
            cwd: None,
            tools_include: vec![],
            read_only_tools: vec![],
            connector_id: None,
            oauth: None,
        });
        reg.tools.push(PluginToolDef {
            plugin: "fleet".into(),
            name: "health".into(),
            qualified_name: "mcp__fleet__health".into(),
            description: "Check   health".into(),
            input_schema: json!({
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "title": "HealthArgs",
                "type": "object",
                "properties": {
                    "verbose": {
                        "type": "boolean",
                        "title": "VerboseFlag",
                        "examples": [true],
                        "description": "A".repeat(300)
                    }
                }
            }),
            read_only: true,
        });
        reg.tools.push(PluginToolDef {
            plugin: "heavy".into(),
            name: "parse_doc".into(),
            qualified_name: "mcp__heavy__parse_doc".into(),
            description: "Parse a large document".into(),
            input_schema: json!({"type": "object", "properties": {"path": {"type": "string"}}}),
            read_only: false,
        });

        let eager = vec!["fleet".to_string()];
        let specs = reg.openai_tool_specs_compact(Some(&eager));
        assert_eq!(specs.len(), 1);
        assert_eq!(specs[0]["function"]["name"], "mcp__fleet__health");
        assert_eq!(specs[0]["function"]["description"], "Check health");
        let params = &specs[0]["function"]["parameters"];
        assert!(params.get("$schema").is_none());
        assert!(params.get("title").is_none());
        assert!(params["properties"]["verbose"].get("title").is_none());
        assert!(params["properties"]["verbose"].get("examples").is_none());
        let prop_desc = params["properties"]["verbose"]["description"]
            .as_str()
            .unwrap();
        assert!(prop_desc.chars().count() <= 140);

        let catalog = reg.deferred_plugin_catalog(None, &eager);
        assert!(catalog.contains("`heavy` (1): parse_doc"));
        assert!(!catalog.contains("`fleet`"));

        let described = reg.describe_plugin("heavy", None).unwrap();
        assert!(described.contains("parse_doc"));
        assert!(reg
            .describe_plugin("heavy", Some(&["fleet".to_string()]))
            .is_err());
        // Empty Some(&[]) must fail CLOSED (not allow all)
        assert!(reg.deferred_plugin_catalog(Some(&[]), &[]).is_empty());
        assert!(reg.describe_plugin("heavy", Some(&[])).is_err());
    }

    #[test]
    fn compact_tool_schema_preserves_properties_named_title_or_examples() {
        let schema = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "title": "CreateIssueArgs",
            "type": "object",
            "required": ["title", "examples"],
            "properties": {
                "title": {
                    "type": "string",
                    "title": "IssueTitleMetadata",
                    "description": "Short issue title"
                },
                "examples": {
                    "type": "array",
                    "examples": [["a"]],
                    "items": { "type": "string" }
                }
            }
        });
        let compacted = compact_tool_schema(&schema);
        assert!(compacted.get("title").is_none());
        assert!(
            compacted["properties"].get("title").is_some(),
            "parameter named 'title' must be preserved"
        );
        assert!(
            compacted["properties"]["title"].get("title").is_none(),
            "metadata 'title' inside param should still be stripped"
        );
        assert!(
            compacted["properties"].get("examples").is_some(),
            "parameter named 'examples' must be preserved"
        );
        assert!(compacted["properties"]["examples"]
            .get("examples")
            .is_none());
    }

    #[tokio::test]
    async fn read_only_hint_manifest_override_and_lifecycle() {
        let script = r#"
import sys, json
for line in sys.stdin:
    line = line.strip()
    if not line: continue
    msg = json.loads(line)
    if msg.get("method") == "initialize":
        resp = {"jsonrpc":"2.0","id":msg["id"],"result":{"protocolVersion":"2024-11-05","capabilities":{},"serverInfo":{"name":"rw-mock"}}}
    elif msg.get("method") == "tools/list":
        resp = {"jsonrpc":"2.0","id":msg["id"],"result":{"tools":[
            {"name":"list_items","description":"read items","inputSchema":{"type":"object"},"annotations":{"readOnlyHint":True}},
            {"name":"override_read","description":"manifest read","inputSchema":{"type":"object"}},
            {"name":"delete_item","description":"delete item","inputSchema":{"type":"object"},"annotations":{"readOnlyHint":False}}
        ]}}
    else:
        continue
    sys.stdout.write(json.dumps(resp) + "\n")
    sys.stdout.flush()
"#;
        let manifest = PluginManifest {
            name: "rwmock".into(),
            transport: PluginTransport::Stdio,
            command: if cfg!(windows) { "python" } else { "python3" }.into(),
            args: vec!["-u".into(), "-c".into(), script.into()],
            url: None,
            headers: BTreeMap::new(),
            env: BTreeMap::new(),
            secret_scopes: vec![],
            description: "read/write test".into(),
            enabled: true,
            eager: false,
            cwd: None,
            tools_include: vec![],
            read_only_tools: vec!["override_read".into()],
            connector_id: Some("custom_stdio".into()),
            oauth: None,
        };

        let tested = PluginRegistry::test_manifest_connection(&manifest, &BTreeMap::new())
            .await
            .unwrap();
        assert_eq!(tested.len(), 3);
        assert!(
            tested
                .iter()
                .find(|t| t.name == "list_items")
                .unwrap()
                .read_only
        );
        assert!(
            tested
                .iter()
                .find(|t| t.name == "override_read")
                .unwrap()
                .read_only
        );
        assert!(
            !tested
                .iter()
                .find(|t| t.name == "delete_item")
                .unwrap()
                .read_only
        );

        let mut reg = PluginRegistry::new();
        reg.register_manifest(manifest.clone());
        let (name, res) = PluginRegistry::connect_prepared(manifest, BTreeMap::new()).await;
        let (client, tools) = res.unwrap();
        reg.register_connected(name, client, tools);

        assert!(reg.is_connected("rwmock"));
        assert!(reg.is_tool_read_only("rwmock", "list_items"));
        assert!(reg.is_tool_read_only("rwmock", "override_read"));
        assert!(!reg.is_tool_read_only("rwmock", "delete_item"));
        assert!(!reg.is_tool_read_only("rwmock", "unknown_tool"));

        let statuses = reg.plugin_statuses();
        assert_eq!(statuses.len(), 1);
        assert_eq!(statuses[0].read_only_count, 2);
        assert_eq!(statuses[0].write_count, 1);

        let detached = reg.remove_plugin("rwmock").unwrap();
        detached.lock().await.shutdown().await;
        assert!(!reg.is_connected("rwmock"));
        assert!(reg.list_manifests().is_empty());
        assert!(reg.list_tools().is_empty());
    }

    #[tokio::test]
    async fn http_mcp_recovers_from_404_expired_session() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            let mut init_count = 0usize;
            for _ in 0..6 {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = vec![0u8; 8192];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    continue;
                }
                let raw = String::from_utf8_lossy(&buf[..n]).to_string();
                let (head, body) = raw.split_once("\r\n\r\n").unwrap_or((&raw, ""));
                let sid = head.lines().find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    if k.eq_ignore_ascii_case("mcp-session-id") {
                        Some(v.trim().to_string())
                    } else {
                        None
                    }
                });
                let req: Value = serde_json::from_str(body.trim()).unwrap_or(Value::Null);
                let method = req.get("method").and_then(|v| v.as_str()).unwrap_or("");
                let id = req.get("id").and_then(|v| v.as_u64()).unwrap_or(0);

                let (status, extra_hdr, resp_body) = if method == "initialize" {
                    init_count += 1;
                    let new_sid = format!("sid-{init_count}");
                    (
                        "200 OK",
                        format!("Mcp-Session-Id: {new_sid}\r\n"),
                        json!({"jsonrpc":"2.0","id":id,"result":{"protocolVersion":"2024-11-05"}})
                            .to_string(),
                    )
                } else if method == "notifications/initialized" {
                    ("202 Accepted", String::new(), String::new())
                } else if method == "tools/call" && sid.as_deref() == Some("sid-1") {
                    (
                        "404 Not Found",
                        String::new(),
                        json!({"jsonrpc":"2.0","error":{"code":-32000,"message":"Unknown or expired MCP session."},"id":null})
                            .to_string(),
                    )
                } else if method == "tools/call" && sid.as_deref() == Some("sid-2") {
                    (
                        "200 OK",
                        String::new(),
                        json!({"jsonrpc":"2.0","id":id,"result":{"content":[{"type":"text","text":"recovered-ok"}]}})
                            .to_string(),
                    )
                } else {
                    (
                        "500 Internal Server Error",
                        String::new(),
                        "unexpected".into(),
                    )
                };

                let http = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n{extra_hdr}Content-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                    resp_body.len()
                );
                let _ = sock.write_all(http.as_bytes()).await;
            }
        });

        let mut client = McpHttpClient::new(
            "zvec-mock".into(),
            format!("http://{addr}/mcp"),
            BTreeMap::new(),
        );
        client.initialize().await.unwrap();
        assert_eq!(client.session_id.as_deref(), Some("sid-1"));

        let out = client
            .call_tool("search", json!({"q": "test"}))
            .await
            .unwrap();
        assert_eq!(out, "recovered-ok");
        assert_eq!(client.session_id.as_deref(), Some("sid-2"));

        server.abort();
    }
}
