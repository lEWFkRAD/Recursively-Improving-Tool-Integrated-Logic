//! MCP client support (stdio + Streamable HTTP) and plugin registry
//! with scoped `secret://` injection.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout};

use modesty_secrets::SecretVault;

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
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginToolDef {
    pub plugin: String,
    pub name: String,
    pub qualified_name: String,
    pub description: String,
    pub input_schema: Value,
}

impl PluginToolDef {
    fn new(plugin: &str, tool: &Value) -> Self {
        let name = tool.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let description = tool
            .get("description")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let input_schema = tool.get("inputSchema").cloned().unwrap_or(json!({"type": "object"}));
        let qualified_name = format!("mcp__{}__{}", plugin, name);
        PluginToolDef {
            plugin: plugin.to_string(),
            name,
            qualified_name,
            description,
            input_schema,
        }
    }
}

// ---------------------------------------------------------------------------
// Stdio client
// ---------------------------------------------------------------------------

pub struct McpStdioClient {
    plugin_name: String,
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl McpStdioClient {
    pub async fn spawn(
        manifest: &PluginManifest,
        resolved_env: &BTreeMap<String, String>,
    ) -> Result<Self> {
        let mut cmd = tokio::process::Command::new(&manifest.command);
        cmd.args(&manifest.args);
        for (k, v) in resolved_env {
            cmd.env(k, v);
        }
        cmd.stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null());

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
        self.stdin.write_all(line.as_bytes()).await?;
        self.stdin.flush().await?;

        let mut buf = String::with_capacity(256);
        loop {
            buf.clear();
            let n = self.stdout.read_line(&mut buf).await?;
            if n == 0 {
                return Err(anyhow!("plugin '{}' stdout closed", self.plugin_name));
            }
            let trimmed = buf.trim();
            if trimmed.is_empty() {
                continue;
            }
            let msg: Value = match serde_json::from_str(trimmed) {
                Ok(v) => v,
                Err(_) => continue, // ignore non-JSON noise
            };
            if msg.get("id").and_then(|v| v.as_u64()) == Some(id) {
                if let Some(err) = msg.get("error") {
                    return Err(anyhow!("RPC error from '{}': {}", self.plugin_name, err));
                }
                return Ok(msg.get("result").cloned().unwrap_or(Value::Null));
            }
            // else: notification/unrelated message, keep reading
        }
    }

    async fn notify(&mut self, method: &str) -> Result<()> {
        let msg = json!({ "jsonrpc": "2.0", "method": method });
        let mut line = serde_json::to_string(&msg)?;
        line.push('\n');
        self.stdin.write_all(line.as_bytes()).await?;
        self.stdin.flush().await?;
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
        let result = self.rpc("tools/list", json!({})).await?;
        let tools = result.get("tools").and_then(|t| t.as_array()).cloned().unwrap_or_default();
        Ok(tools.iter().map(|t| PluginToolDef::new(&self.plugin_name, t)).collect())
    }

    pub async fn call_tool(&mut self, name: &str, arguments: Value) -> Result<String> {
        let params = json!({ "name": name, "arguments": arguments });
        let result = self.rpc("tools/call", params).await?;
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
        Ok(text)
    }

    pub async fn shutdown(&mut self) {
        let _ = self.child.kill().await;
        let _ = self.child.wait().await;
    }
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

impl McpHttpClient {
    pub fn new(plugin: String, url: String, headers: BTreeMap<String, String>) -> Self {
        Self {
            plugin,
            url,
            headers,
            client: reqwest::Client::new(),
            session_id: None,
            next_id: 0,
        }
    }

    async fn rpc(&mut self, method: &str, params: Value) -> Result<Value> {
        self.next_id += 1;
        let id = self.next_id;
        let body = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });

        let mut req = self.client.post(&self.url).json(&body);
        for (k, v) in &self.headers {
            req = req.header(k, v);
        }
        req = req.header("Accept", "application/json, text/event-stream");
        if let Some(sid) = &self.session_id {
            req = req.header("Mcp-Session-Id", sid);
        }

        let resp = req.send().await
            .with_context(|| format!("HTTP request to plugin '{}' failed", self.plugin))?;

        if let Some(sid) = resp.headers().get("mcp-session-id").and_then(|v| v.to_str().ok()) {
            self.session_id = Some(sid.to_string());
        }

        let content_type = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();

        let text = resp.text().await?;

        let msg: Value = if content_type.contains("text/event-stream") {
            // Parse SSE: take the last `data:` payload
            let mut last: Option<Value> = None;
            for line in text.lines() {
                if let Some(data) = line.trim().strip_prefix("data:") {
                    let data = data.trim();
                    if data.is_empty() {
                        continue;
                    }
                    if let Ok(v) = serde_json::from_str::<Value>(data) {
                        last = Some(v);
                    }
                }
            }
            last.ok_or_else(|| anyhow!("no SSE data in response from '{}'", self.plugin))?
        } else {
            serde_json::from_str(&text)
                .with_context(|| format!("invalid JSON response from '{}'", self.plugin))?
        };

        if let Some(err) = msg.get("error") {
            return Err(anyhow!("RPC error from '{}': {}", self.plugin, err));
        }
        Ok(msg.get("result").cloned().unwrap_or(Value::Null))
    }

    pub async fn initialize(&mut self) -> Result<Value> {
        let params = json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": { "name": "modesty", "version": "0.1.0" },
        });
        self.rpc("initialize", params).await
    }

    pub async fn list_tools(&mut self) -> Result<Vec<PluginToolDef>> {
        let result = self.rpc("tools/list", json!({})).await?;
        let tools = result.get("tools").and_then(|t| t.as_array()).cloned().unwrap_or_default();
        Ok(tools.iter().map(|t| PluginToolDef::new(&self.plugin, t)).collect())
    }

    pub async fn call_tool(&mut self, name: &str, arguments: Value) -> Result<String> {
        let params = json!({ "name": name, "arguments": arguments });
        let result = self.rpc("tools/call", params).await?;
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
        Ok(text)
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
    clients: HashMap<String, McpClient>,
    tools: Vec<PluginToolDef>,
}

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
            if !manifest_path.exists() || manifest_path.extension().map(|e| e != "toml").unwrap_or(true) {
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
    }

    pub async fn start_all(&mut self, vault: &SecretVault) -> Vec<(String, Result<usize, String>)> {
        let mut results = Vec::new();
        let manifests = self.manifests.clone();
        // Resolve secrets up front (fast, in-memory) and spawn enabled plugins concurrently
        let mut join_set = tokio::task::JoinSet::new();
        for manifest in manifests {
            if !manifest.enabled {
                results.push((manifest.name.clone(), Err("disabled".to_string())));
                continue;
            }
            let prep = match manifest.transport {
                PluginTransport::Stdio => vault
                    .resolve_env_map(&manifest.env, &manifest.secret_scopes)
                    .map(|env| (manifest.clone(), env))
                    .map_err(|e| e.to_string()),
                PluginTransport::Http => vault
                    .resolve_env_map(&manifest.headers, &manifest.secret_scopes)
                    .map(|hdrs| (manifest.clone(), hdrs))
                    .map_err(|e| e.to_string()),
            };
            match prep {
                Err(err) => results.push((manifest.name, Err(err))),
                Ok((m, resolved)) => {
                    join_set.spawn(async move {
                        let name = m.name.clone();
                        let res = Self::connect_one(&m, &resolved).await;
                        (name, res)
                    });
                }
            }
        }
        while let Some(joined) = join_set.join_next().await {
            if let Ok((name, res)) = joined {
                match res {
                    Ok((client, tools)) => {
                        let count = tools.len();
                        self.tools.retain(|t| t.plugin != name);
                        self.tools.extend(tools);
                        self.clients.insert(name.clone(), client);
                        results.push((name, Ok(count)));
                    }
                    Err(err) => results.push((name, Err(err))),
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
                McpClient::Http(McpHttpClient::new(manifest.name.clone(), url, resolved.clone()))
            }
        };
        client.initialize().await.map_err(|e| e.to_string())?;
        let tools = client.list_tools().await.map_err(|e| e.to_string())?;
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

    pub async fn call_qualified(&mut self, qualified_name: &str, arguments: Value) -> Result<String> {
        // Find plugin by prefix match: mcp__<plugin>__<tool>
        let prefix = "mcp__";
        if !qualified_name.starts_with(prefix) {
            return Err(anyhow!("invalid qualified name '{}'", qualified_name));
        }
        let rest = &qualified_name[prefix.len()..];
        let mut matched: Option<(String, String)> = None;
        for manifest in &self.manifests {
            let pat = format!("{}__", manifest.name);
            if let Some(tool) = rest.strip_prefix(&pat) {
                matched = Some((manifest.name.clone(), tool.to_string()));
                break;
            }
        }
        let (plugin, tool) = matched.ok_or_else(|| anyhow!("no plugin found for '{}'", qualified_name))?;
        self.call_tool(&plugin, &tool, arguments).await
    }

    pub async fn call_tool(&mut self, plugin: &str, tool: &str, arguments: Value) -> Result<String> {
        let client = self.clients.get_mut(plugin)
            .ok_or_else(|| anyhow!("plugin '{}' not started", plugin))?;
        client.call_tool(tool, arguments).await
    }

    pub fn openai_tool_specs(&self) -> Vec<Value> {
        self.tools.iter().map(|t| {
            json!({
                "type": "function",
                "function": {
                    "name": t.qualified_name,
                    "description": t.description,
                    "parameters": t.input_schema,
                }
            })
        }).collect()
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
        ).unwrap();

        std::fs::write(
            http_dir.join("manifest.toml"),
            r#"
name = "web"
transport = "http"
url = "https://example.com/mcp"
headers = { Authorization = "secret://web/token" }
secret_scopes = ["web"]
"#,
        ).unwrap();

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
            command: "python3".into(),
            args: vec!["-u".into(), "-c".into(), script.into()],
            url: None,
            headers: BTreeMap::new(),
            env: BTreeMap::new(),
            secret_scopes: vec![],
            description: "mock".into(),
            enabled: true,
        };

        let mut client = McpStdioClient::spawn(&manifest, &BTreeMap::new()).await.unwrap();
        let init = client.initialize().await.unwrap();
        assert!(init.get("serverInfo").is_some());

        let tools = client.list_tools().await.unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].qualified_name, "mcp__mock__echo");

        let out = client.call_tool("echo", json!({"msg": "hi"})).await.unwrap();
        assert_eq!(out, "pong");

        client.shutdown().await;
    }
}
