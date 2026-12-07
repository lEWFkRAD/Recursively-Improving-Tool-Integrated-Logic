//! First-class Connectors catalog, atomic TOML manifest persistence,
//! vault-backed secret sealing, and live MCP lifecycle API routes.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path as FsPath, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    Json,
};
use modesty_core::ModestyRuntime;
use modesty_plugins::{PluginManifest, PluginRegistry, PluginTransport};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

// ---------------------------------------------------------------------------
// Catalog definitions
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct ConnectorFieldSpec {
    pub key: &'static str,
    pub label: &'static str,
    pub env_var: &'static str,
    pub kind: &'static str, // "text" | "number" | "select" | "secret"
    pub required: bool,
    pub placeholder: &'static str,
    pub default_value: &'static str,
    pub help: &'static str,
    pub options: &'static [&'static str],
}

#[derive(Debug, Clone, Serialize)]
pub struct ConnectorPreset {
    pub id: &'static str,
    pub label: &'static str,
    pub help_url: &'static str,
    pub values: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ConnectorTemplate {
    pub id: &'static str,
    pub name: &'static str,
    pub category: &'static str,
    pub tagline: &'static str,
    pub description: &'static str,
    pub script_file: &'static str,
    pub secret_scope: &'static str,
    pub health_tool: &'static str,
    pub docs_hint: &'static str,
    pub oauth_mcp_url: Option<&'static str>,
    pub oauth_scopes: &'static str,
    pub token_help_url: &'static str,
    pub fields: Vec<ConnectorFieldSpec>,
    pub presets: Vec<ConnectorPreset>,
}

fn preset(
    id: &'static str,
    label: &'static str,
    help_url: &'static str,
    pairs: &[(&str, &str)],
) -> ConnectorPreset {
    let mut values = BTreeMap::new();
    for (k, v) in pairs {
        values.insert((*k).to_string(), (*v).to_string());
    }
    ConnectorPreset {
        id,
        label,
        help_url,
        values,
    }
}

pub fn catalog_templates() -> Vec<ConnectorTemplate> {
    vec![
        ConnectorTemplate {
            id: "mail",
            name: "Mail (IMAP + SMTP)",
            category: "Communication",
            tagline: "Read, search, draft, and send email",
            description: "Standard IMAP/SMTP connector working with Gmail App Passwords, Fastmail, iCloud Mail, Outlook, and custom mail servers. Reads use BODY.PEEK so messages stay unread.",
            script_file: "mail_mcp.py",
            secret_scope: "mail",
            health_tool: "mail_check_connection",
            docs_hint: "For Gmail or iCloud, create an App Password in your account security settings and paste it below.",
            oauth_mcp_url: None,
            oauth_scopes: "",
            token_help_url: "https://myaccount.google.com/apppasswords",
            fields: vec![
                ConnectorFieldSpec {
                    key: "username",
                    label: "Email / Username",
                    env_var: "MAIL_USERNAME",
                    kind: "text",
                    required: true,
                    placeholder: "you@example.com",
                    default_value: "",
                    help: "Login email address or IMAP/SMTP username.",
                    options: &[],
                },
                ConnectorFieldSpec {
                    key: "password",
                    label: "App Password / Password",
                    env_var: "MAIL_PASSWORD",
                    kind: "secret",
                    required: true,
                    placeholder: "Paste app password…",
                    default_value: "",
                    help: "Stored encrypted in vault.enc as secret://mail/password.",
                    options: &[],
                },
                ConnectorFieldSpec {
                    key: "imap_host",
                    label: "IMAP Host",
                    env_var: "MAIL_IMAP_HOST",
                    kind: "text",
                    required: true,
                    placeholder: "imap.gmail.com",
                    default_value: "",
                    help: "Incoming IMAP server hostname (TLS/SSL).",
                    options: &[],
                },
                ConnectorFieldSpec {
                    key: "imap_port",
                    label: "IMAP Port",
                    env_var: "MAIL_IMAP_PORT",
                    kind: "number",
                    required: false,
                    placeholder: "993",
                    default_value: "993",
                    help: "Standard IMAP over SSL port is 993.",
                    options: &[],
                },
                ConnectorFieldSpec {
                    key: "smtp_host",
                    label: "SMTP Host",
                    env_var: "MAIL_SMTP_HOST",
                    kind: "text",
                    required: false,
                    placeholder: "smtp.gmail.com",
                    default_value: "",
                    help: "Outgoing SMTP hostname (optional if read-only).",
                    options: &[],
                },
                ConnectorFieldSpec {
                    key: "smtp_port",
                    label: "SMTP Port",
                    env_var: "MAIL_SMTP_PORT",
                    kind: "number",
                    required: false,
                    placeholder: "587",
                    default_value: "587",
                    help: "587 for STARTTLS, or 465 for direct SSL.",
                    options: &[],
                },
                ConnectorFieldSpec {
                    key: "smtp_security",
                    label: "SMTP Security",
                    env_var: "MAIL_SMTP_SECURITY",
                    kind: "select",
                    required: false,
                    placeholder: "starttls",
                    default_value: "starttls",
                    help: "Use starttls on port 587 or ssl on port 465.",
                    options: &["starttls", "ssl"],
                },
                ConnectorFieldSpec {
                    key: "from_addr",
                    label: "From Address (optional)",
                    env_var: "MAIL_FROM",
                    kind: "text",
                    required: false,
                    placeholder: "Defaults to username",
                    default_value: "",
                    help: "Optional alias or display address for outgoing mail.",
                    options: &[],
                },
            ],
            presets: vec![
                preset(
                    "gmail",
                    "Gmail",
                    "https://myaccount.google.com/apppasswords",
                    &[
                        ("imap_host", "imap.gmail.com"),
                        ("imap_port", "993"),
                        ("smtp_host", "smtp.gmail.com"),
                        ("smtp_port", "587"),
                        ("smtp_security", "starttls"),
                    ],
                ),
                preset(
                    "fastmail",
                    "Fastmail",
                    "https://app.fastmail.com/settings/security/tokens",
                    &[
                        ("imap_host", "imap.fastmail.com"),
                        ("imap_port", "993"),
                        ("smtp_host", "smtp.fastmail.com"),
                        ("smtp_port", "465"),
                        ("smtp_security", "ssl"),
                    ],
                ),
                preset(
                    "icloud",
                    "iCloud",
                    "https://account.apple.com/account/manage",
                    &[
                        ("imap_host", "imap.mail.me.com"),
                        ("imap_port", "993"),
                        ("smtp_host", "smtp.mail.me.com"),
                        ("smtp_port", "587"),
                        ("smtp_security", "starttls"),
                    ],
                ),
                preset(
                    "outlook",
                    "Outlook / M365",
                    "https://account.live.com/proofs/manage/additional",
                    &[
                        ("imap_host", "outlook.office365.com"),
                        ("imap_port", "993"),
                        ("smtp_host", "smtp.office365.com"),
                        ("smtp_port", "587"),
                        ("smtp_security", "starttls"),
                    ],
                ),
            ],
        },
        ConnectorTemplate {
            id: "cloudflare",
            name: "Cloudflare",
            category: "Infrastructure",
            tagline: "Zones, DNS records, Tunnels, Workers, KV, cache purge",
            description: "Manage Cloudflare DNS zones and records, inspect cloudflared Tunnels and Workers, read/write KV, and purge zone cache.",
            script_file: "cloudflare_mcp.py",
            secret_scope: "cloudflare",
            health_tool: "cf_verify_token",
            docs_hint: "Click Sign in with Cloudflare for 1-click browser login, or paste a scoped API Token from dash.cloudflare.com/profile/api-tokens.",
            oauth_mcp_url: Some("https://mcp.cloudflare.com/mcp"),
            oauth_scopes: "offline_access user:read account:read zone.read dns.read dns.write argotunnel.read argotunnel.write workers-scripts.read workers-scripts.write workers-routes.read workers-routes.write workers-kv-storage.read workers-kv-storage.write pages.metadata_read workers-r2.read workers-r2.write cache.purge",
            token_help_url: "https://dash.cloudflare.com/profile/api-tokens",
            fields: vec![
                ConnectorFieldSpec {
                    key: "api_token",
                    label: "API Token",
                    env_var: "CLOUDFLARE_API_TOKEN",
                    kind: "secret",
                    required: true,
                    placeholder: "Paste Cloudflare API token…",
                    default_value: "",
                    help: "Stored encrypted in vault.enc as secret://cloudflare/api_token.",
                    options: &[],
                },
                ConnectorFieldSpec {
                    key: "account_id",
                    label: "Account ID (optional)",
                    env_var: "CLOUDFLARE_ACCOUNT_ID",
                    kind: "text",
                    required: false,
                    placeholder: "Auto-discovered if blank",
                    default_value: "",
                    help: "Optional 32-char Cloudflare Account ID for Workers/Tunnels/KV.",
                    options: &[],
                },
            ],
            presets: vec![],
        },
        ConnectorTemplate {
            id: "stripe",
            name: "Stripe",
            category: "Finance",
            tagline: "Balances, customers, invoices, subscriptions, refunds",
            description: "Inspect Stripe balances, customers, invoices, subscriptions, payments, and products. Write tools (draft invoices, payment links, refunds, cancellations) require confirmation.",
            script_file: "stripe_mcp.py",
            secret_scope: "stripe",
            health_tool: "stripe_get_balance",
            docs_hint: "Click Sign in with Stripe for 1-click browser login, or paste a Restricted API Key (rk_live_... or rk_test_...) from dashboard.stripe.com/apikeys.",
            oauth_mcp_url: Some("https://mcp.stripe.com"),
            oauth_scopes: "",
            token_help_url: "https://dashboard.stripe.com/apikeys",
            fields: vec![
                ConnectorFieldSpec {
                    key: "api_key",
                    label: "Secret / Restricted API Key",
                    env_var: "STRIPE_API_KEY",
                    kind: "secret",
                    required: true,
                    placeholder: "rk_live_… or sk_test_…",
                    default_value: "",
                    help: "Stored encrypted in vault.enc as secret://stripe/api_key.",
                    options: &[],
                },
                ConnectorFieldSpec {
                    key: "mode",
                    label: "Environment Label",
                    env_var: "STRIPE_MODE",
                    kind: "select",
                    required: false,
                    placeholder: "test",
                    default_value: "test",
                    help: "Display reminder (Stripe routes based on the key prefix).",
                    options: &["test", "live"],
                },
            ],
            presets: vec![],
        },
        ConnectorTemplate {
            id: "github",
            name: "GitHub",
            category: "Developer",
            tagline: "Repos, issues, PRs, Actions workflows, code search",
            description: "Inspect repositories, issues, pull requests, workflow runs, and code search; create issues/PRs, post comments, and trigger workflow_dispatch runs.",
            script_file: "github_mcp.py",
            secret_scope: "github",
            health_tool: "gh_whoami",
            docs_hint: "Click Import from GitHub CLI (1-click if `gh` is logged in), or paste a Fine-Grained Personal Access Token.",
            oauth_mcp_url: None,
            oauth_scopes: "",
            token_help_url: "https://github.com/settings/personal-access-tokens/new",
            fields: vec![
                ConnectorFieldSpec {
                    key: "token",
                    label: "Personal Access Token",
                    env_var: "GITHUB_TOKEN",
                    kind: "secret",
                    required: true,
                    placeholder: "github_pat_… or ghp_…",
                    default_value: "",
                    help: "Stored encrypted in vault.enc as secret://github/token.",
                    options: &[],
                },
                ConnectorFieldSpec {
                    key: "default_owner",
                    label: "Default Owner / Org (optional)",
                    env_var: "GITHUB_DEFAULT_OWNER",
                    kind: "text",
                    required: false,
                    placeholder: "e.g. your-github-handle",
                    default_value: "",
                    help: "Used when a tool call passes repo without an owner prefix.",
                    options: &[],
                },
                ConnectorFieldSpec {
                    key: "api_url",
                    label: "API Base URL",
                    env_var: "GITHUB_API_URL",
                    kind: "text",
                    required: false,
                    placeholder: "https://api.github.com",
                    default_value: "https://api.github.com",
                    help: "Override only for GitHub Enterprise Server.",
                    options: &[],
                },
            ],
            presets: vec![],
        },
        ConnectorTemplate {
            id: "linear",
            name: "Linear",
            category: "Productivity",
            tagline: "Teams, issues, search, projects, comments",
            description: "Browse Linear teams, issues, and projects; search across your workspace; create/update issues and post comments.",
            script_file: "linear_mcp.py",
            secret_scope: "linear",
            health_tool: "linear_whoami",
            docs_hint: "Click Sign in with Linear for 1-click browser login, or paste a Personal API Key from Linear Settings.",
            oauth_mcp_url: Some("https://mcp.linear.app/mcp"),
            oauth_scopes: "read write",
            token_help_url: "https://linear.app/settings/api",
            fields: vec![
                ConnectorFieldSpec {
                    key: "api_key",
                    label: "Linear API Key",
                    env_var: "LINEAR_API_KEY",
                    kind: "secret",
                    required: true,
                    placeholder: "lin_api_…",
                    default_value: "",
                    help: "Stored encrypted in vault.enc as secret://linear/api_key.",
                    options: &[],
                },
                ConnectorFieldSpec {
                    key: "default_team",
                    label: "Default Team Key (optional)",
                    env_var: "LINEAR_DEFAULT_TEAM",
                    kind: "text",
                    required: false,
                    placeholder: "e.g. ENG",
                    default_value: "",
                    help: "Optional default team key for listing issues.",
                    options: &[],
                },
            ],
            presets: vec![],
        },
        ConnectorTemplate {
            id: "slack",
            name: "Slack",
            category: "Communication",
            tagline: "Channels, threads, search, messages, reactions",
            description: "Read channels, threads, and workspace users; search messages; post messages, thread replies, and emoji reactions.",
            script_file: "slack_mcp.py",
            secret_scope: "slack",
            health_tool: "slack_auth_test",
            docs_hint: "Create a Slack App Bot User OAuth Token (xoxb-...) with channels:read, channels:history, chat:write.",
            oauth_mcp_url: None,
            oauth_scopes: "",
            token_help_url: "https://api.slack.com/apps",
            fields: vec![
                ConnectorFieldSpec {
                    key: "bot_token",
                    label: "Bot User OAuth Token",
                    env_var: "SLACK_BOT_TOKEN",
                    kind: "secret",
                    required: true,
                    placeholder: "xoxb-…",
                    default_value: "",
                    help: "Stored encrypted in vault.enc as secret://slack/bot_token.",
                    options: &[],
                },
                ConnectorFieldSpec {
                    key: "default_channel",
                    label: "Default Channel ID (optional)",
                    env_var: "SLACK_DEFAULT_CHANNEL",
                    kind: "text",
                    required: false,
                    placeholder: "C01234567",
                    default_value: "",
                    help: "Optional default channel ID when omitted by tool calls.",
                    options: &[],
                },
            ],
            presets: vec![],
        },
        ConnectorTemplate {
            id: "notion",
            name: "Notion",
            category: "Productivity",
            tagline: "Search pages/databases, read blocks, create & update",
            description: "Search shared Notion pages and databases, read block content, query databases, create pages, and append text blocks.",
            script_file: "notion_mcp.py",
            secret_scope: "notion",
            health_tool: "notion_whoami",
            docs_hint: "Click Sign in with Notion for 1-click browser login, or paste an Internal Integration Secret.",
            oauth_mcp_url: Some("https://mcp.notion.com/mcp"),
            oauth_scopes: "",
            token_help_url: "https://www.notion.so/profile/integrations",
            fields: vec![
                ConnectorFieldSpec {
                    key: "api_key",
                    label: "Internal Integration Secret",
                    env_var: "NOTION_API_KEY",
                    kind: "secret",
                    required: true,
                    placeholder: "ntn_… or secret_…",
                    default_value: "",
                    help: "Stored encrypted in vault.enc as secret://notion/api_key.",
                    options: &[],
                },
                ConnectorFieldSpec {
                    key: "notion_version",
                    label: "Notion API Version",
                    env_var: "NOTION_VERSION",
                    kind: "text",
                    required: false,
                    placeholder: "2022-06-28",
                    default_value: "2022-06-28",
                    help: "Notion-Version HTTP header (default 2022-06-28).",
                    options: &[],
                },
            ],
            presets: vec![],
        },
    ]
}

pub fn find_template(id: &str) -> Option<ConnectorTemplate> {
    catalog_templates()
        .into_iter()
        .find(|t| t.id.eq_ignore_ascii_case(id.trim()))
}

// ---------------------------------------------------------------------------
// Validation & safe atomic manifest persistence
// ---------------------------------------------------------------------------

pub fn validate_plugin_name(name: &str) -> Result<String, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.len() > 48 {
        return Err("connector name must be 1–48 characters".to_string());
    }
    let bytes = trimmed.as_bytes();
    if !bytes[0].is_ascii_lowercase() && !bytes[0].is_ascii_digit() {
        return Err("connector name must start with a lowercase letter or digit".to_string());
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-' || *b == b'_')
    {
        return Err(
            "connector name may only contain lowercase letters, digits, '-' and '_'".to_string(),
        );
    }
    Ok(trimmed.to_string())
}

fn validate_secret_key(key: &str) -> Result<String, String> {
    let trimmed = key.trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return Err("secret key must be 1–64 characters".to_string());
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(format!("invalid secret key '{trimmed}'"));
    }
    Ok(trimmed.to_string())
}

/// The Python interpreter to spawn: `python` on Windows (where `python3`
/// is usually the Microsoft Store stub), `/usr/bin/python3` or `python3`
/// elsewhere.
pub fn resolve_python_binary() -> String {
    if cfg!(windows) {
        "python".to_string()
    } else if FsPath::new("/usr/bin/python3").is_file() {
        "/usr/bin/python3".to_string()
    } else {
        "python3".to_string()
    }
}

pub(crate) fn manifest_file_path_for(plugins_dir: &FsPath, name: &str) -> PathBuf {
    let dir_manifest = plugins_dir.join(name).join("manifest.toml");
    if dir_manifest.is_file() {
        return dir_manifest;
    }
    plugins_dir.join(format!("{name}.toml"))
}

pub(crate) fn write_manifest_atomic(
    path: &FsPath,
    manifest: &PluginManifest,
) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create plugins directory: {e}"))?;
    }
    let serialized = toml::to_string_pretty(manifest)
        .map_err(|e| format!("failed to serialize plugin manifest: {e}"))?;
    let tmp = path.with_extension(format!("toml.tmp.{}", uuid::Uuid::new_v4()));
    std::fs::write(&tmp, serialized.as_bytes())
        .map_err(|e| format!("failed to write temp manifest: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("failed to finalize manifest {}: {e}", path.display())
    })?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Request DTOs
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct InstallConnectorReq {
    /// Built-in template id ("mail", "cloudflare", "stripe", "github", "linear", "slack", "notion")
    /// OR "custom_http" / "custom_stdio".
    pub connector_id: String,
    /// Optional plugin instance name (defaults to `connector_id` for built-in templates).
    #[serde(default)]
    pub name: Option<String>,
    /// Optional custom description override.
    #[serde(default)]
    pub description: Option<String>,
    /// Enable & connect immediately (defaults to true).
    #[serde(default = "default_true_bool")]
    pub enabled: bool,
    /// Non-secret config fields for built-in connectors (keyed by field `key`).
    #[serde(default)]
    pub config: BTreeMap<String, String>,
    /// Secret fields to seal into vault.enc (keyed by field `key` or env var for custom stdio).
    /// Blank values preserve an already-sealed secret in vault.enc.
    #[serde(default)]
    pub secrets: BTreeMap<String, String>,
    /// Custom HTTP MCP endpoint URL (`connector_id == "custom_http"`).
    #[serde(default)]
    pub url: Option<String>,
    /// Custom HTTP auth header name (default "Authorization").
    #[serde(default)]
    pub auth_header: Option<String>,
    /// Custom HTTP auth value prefix (default "Bearer ").
    #[serde(default)]
    pub auth_prefix: Option<String>,
    /// Custom HTTP auth secret token (optional).
    #[serde(default)]
    pub auth_token: Option<String>,
    /// Additional non-secret HTTP headers for custom HTTP connectors.
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    /// Custom stdio command (`connector_id == "custom_stdio"`).
    #[serde(default)]
    pub command: Option<String>,
    /// Custom stdio arguments.
    #[serde(default)]
    pub args: Vec<String>,
    /// Optional working directory for custom stdio.
    #[serde(default)]
    pub cwd: Option<String>,
    /// Non-secret env vars for custom stdio.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Optional explicit list of read-only tool names.
    #[serde(default)]
    pub read_only_tools: Vec<String>,
    /// Optional closed allowlist of tool names.
    #[serde(default)]
    pub tools_include: Vec<String>,
}

fn default_true_bool() -> bool {
    true
}

#[derive(Debug, Deserialize)]
pub struct ToggleConnectorReq {
    pub enabled: bool,
}

#[derive(Debug, Deserialize)]
pub struct TestConnectorReq {
    #[serde(default = "default_true_bool")]
    pub run_health_tool: bool,
}

#[derive(Debug, Deserialize)]
pub struct DeleteConnectorQuery {
    #[serde(default)]
    pub revoke_secrets: bool,
}

#[derive(Debug, Deserialize)]
pub struct CallConnectorToolReq {
    pub tool: String,
    #[serde(default)]
    pub arguments: Value,
}

// ---------------------------------------------------------------------------
// API handlers
// ---------------------------------------------------------------------------

pub async fn api_connectors_list(State(rt): State<Arc<ModestyRuntime>>) -> Json<Value> {
    rt.reload_vault_from_disk().await;
    let secret_handles: HashSet<String> =
        rt.vault.read().await.list_handles().into_iter().collect();

    let (statuses, all_tools) = {
        let reg = rt.plugins.lock().await;
        (reg.plugin_statuses(), reg.list_tools())
    };
    let policy = rt.effects.policy();

    let mut catalog_json = Vec::new();
    for tpl in catalog_templates() {
        let matched = statuses.iter().find(|s| {
            s.manifest
                .connector_id
                .as_deref()
                .is_some_and(|cid| cid.eq_ignore_ascii_case(tpl.id))
                || s.manifest.name.eq_ignore_ascii_case(tpl.id)
        });
        let scope = matched
            .and_then(|s| s.manifest.secret_scopes.first().cloned())
            .unwrap_or_else(|| tpl.secret_scope.to_string());

        let mut config_values = BTreeMap::new();
        let mut secrets_configured = BTreeMap::new();
        for f in &tpl.fields {
            if f.kind == "secret" {
                let handle = format!("secret://{}/{}", scope, f.key);
                secrets_configured.insert(f.key.to_string(), secret_handles.contains(&handle));
            } else {
                let val = matched
                    .and_then(|s| s.manifest.env.get(f.env_var).cloned())
                    .filter(|v| !v.starts_with("secret://"))
                    .unwrap_or_else(|| f.default_value.to_string());
                config_values.insert(f.key.to_string(), val);
            }
        }

        let installed = matched.is_some();
        let enabled = matched.map(|s| s.manifest.enabled).unwrap_or(false);
        let connected = matched.map(|s| s.connected).unwrap_or(false);
        let tool_count = matched.map(|s| s.tool_count).unwrap_or(0);
        let read_only_count = matched.map(|s| s.read_only_count).unwrap_or(0);
        let write_count = matched.map(|s| s.write_count).unwrap_or(0);
        let last_error = matched.and_then(|s| s.last_error.clone());
        let plugin_name = matched
            .map(|s| s.manifest.name.clone())
            .unwrap_or_else(|| tpl.id.to_string());

        let auth_mode = matched
            .map(|s| {
                if s.manifest.oauth.is_some() {
                    "oauth"
                } else {
                    "token"
                }
            })
            .unwrap_or("none");

        catalog_json.push(json!({
            "id": tpl.id,
            "plugin_name": plugin_name,
            "name": tpl.name,
            "category": tpl.category,
            "tagline": tpl.tagline,
            "description": tpl.description,
            "health_tool": tpl.health_tool,
            "docs_hint": tpl.docs_hint,
            "oauth_supported": tpl.oauth_mcp_url.is_some(),
            "oauth_mcp_url": tpl.oauth_mcp_url,
            "token_help_url": tpl.token_help_url,
            "auth_mode": auth_mode,
            "fields": tpl.fields,
            "presets": tpl.presets,
            "installed": installed,
            "enabled": enabled,
            "connected": connected,
            "tool_count": tool_count,
            "read_only_count": read_only_count,
            "write_count": write_count,
            "last_error": last_error,
            "config_values": config_values,
            "secrets_configured": secrets_configured,
        }));
    }

    let mut installed_json = Vec::new();
    for st in &statuses {
        let tools_for_plugin: Vec<Value> = all_tools
            .iter()
            .filter(|t| t.plugin == st.manifest.name)
            .map(|t| {
                json!({
                    "name": t.name,
                    "qualified_name": t.qualified_name,
                    "description": t.description,
                    "read_only": t.read_only,
                })
            })
            .collect();

        // Sanitize manifest env/headers: keep secret:// handles as handles, never raw values.
        let safe_env: BTreeMap<String, String> = st.manifest.env.clone();
        let safe_headers: BTreeMap<String, String> = st.manifest.headers.clone();

        installed_json.push(json!({
            "name": st.manifest.name,
            "connector_id": st.manifest.connector_id,
            "transport": st.manifest.transport,
            "description": st.manifest.description,
            "enabled": st.manifest.enabled,
            "connected": st.connected,
            "url": st.manifest.url,
            "command": st.manifest.command,
            "args": st.manifest.args,
            "cwd": st.manifest.cwd,
            "secret_scopes": st.manifest.secret_scopes,
            "env": safe_env,
            "headers": safe_headers,
            "read_only_tools": st.manifest.read_only_tools,
            "tools_include": st.manifest.tools_include,
            "tool_count": st.tool_count,
            "read_only_count": st.read_only_count,
            "write_count": st.write_count,
            "last_error": st.last_error,
            "oauth_connected": st.manifest.oauth.is_some(),
            "oauth_expires_at": st.manifest.oauth.as_ref().and_then(|o| o.expires_at),
            "tools": tools_for_plugin,
        }));
    }

    Json(json!({
        "catalog": catalog_json,
        "installed": installed_json,
        "policy": {
            "plugin_tool_read": policy.plugin_tool_read,
            "plugin_tool": policy.plugin_tool,
        },
        "scripts_dir": rt.connectors_scripts_dir().to_string_lossy(),
    }))
}

pub async fn api_connectors_install(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(req): Json<InstallConnectorReq>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let cid = req.connector_id.trim().to_ascii_lowercase();
    let plugin_name = match req.name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(n) => validate_plugin_name(n).map_err(|e| (StatusCode::BAD_REQUEST, e))?,
        None => {
            if cid == "custom_http" || cid == "custom_stdio" {
                return Err((
                    StatusCode::BAD_REQUEST,
                    "custom connectors require a 'name'".to_string(),
                ));
            }
            validate_plugin_name(&cid).map_err(|e| (StatusCode::BAD_REQUEST, e))?
        }
    };

    let manifest = if let Some(tpl) = find_template(&cid) {
        build_template_manifest(&rt, &tpl, &plugin_name, &req).await?
    } else if cid == "custom_http" {
        build_custom_http_manifest(&rt, &plugin_name, &req).await?
    } else if cid == "custom_stdio" {
        build_custom_stdio_manifest(&rt, &plugin_name, &req).await?
    } else {
        return Err((
            StatusCode::BAD_REQUEST,
            format!("unknown connector_id '{cid}'"),
        ));
    };

    let path = manifest_file_path_for(&rt.plugins_dir(), &plugin_name);
    write_manifest_atomic(&path, &manifest).map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;

    let connect_res = rt.upsert_and_connect_plugin(manifest.clone()).await;
    let tools = {
        let reg = rt.plugins.lock().await;
        reg.list_tools()
            .into_iter()
            .filter(|t| t.plugin == plugin_name)
            .map(|t| {
                json!({
                    "name": t.name,
                    "qualified_name": t.qualified_name,
                    "description": t.description,
                    "read_only": t.read_only,
                })
            })
            .collect::<Vec<_>>()
    };

    match connect_res {
        Ok(count) => Ok(Json(json!({
            "ok": true,
            "name": plugin_name,
            "saved": true,
            "enabled": manifest.enabled,
            "connected": manifest.enabled,
            "tool_count": count,
            "tools": tools,
            "manifest_path": path.to_string_lossy(),
        }))),
        Err(err) => Ok(Json(json!({
            "ok": false,
            "name": plugin_name,
            "saved": true,
            "enabled": manifest.enabled,
            "connected": false,
            "tool_count": 0,
            "tools": [],
            "error": rt.scrub(&err),
            "manifest_path": path.to_string_lossy(),
        }))),
    }
}

async fn build_template_manifest(
    rt: &Arc<ModestyRuntime>,
    tpl: &ConnectorTemplate,
    plugin_name: &str,
    req: &InstallConnectorReq,
) -> Result<PluginManifest, (StatusCode, String)> {
    let script_path = rt.connectors_scripts_dir().join(tpl.script_file);
    if !script_path.is_file() {
        return Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("connector script not found at {}", script_path.display()),
        ));
    }

    let secret_scope = if plugin_name == tpl.id {
        tpl.secret_scope.to_string()
    } else {
        plugin_name.to_string()
    };

    let mut env = BTreeMap::new();
    let mut has_secret_scope = false;

    // Seal secrets first and check required fields.
    rt.reload_vault_from_disk().await;
    for field in &tpl.fields {
        if field.kind == "secret" {
            has_secret_scope = true;
            let raw_val = req.secrets.get(field.key).map(|s| s.trim()).unwrap_or("");
            if !raw_val.is_empty() {
                let skey =
                    validate_secret_key(field.key).map_err(|e| (StatusCode::BAD_REQUEST, e))?;
                rt.vault
                    .write()
                    .await
                    .set(&secret_scope, &skey, raw_val)
                    .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
                rt.sync_redactor().await;
            } else if field.required {
                let exists = rt
                    .vault
                    .read()
                    .await
                    .get_unscoped(&secret_scope, field.key)
                    .is_some();
                if !exists {
                    return Err((
                        StatusCode::BAD_REQUEST,
                        format!("{} is required", field.label),
                    ));
                }
            }
            env.insert(
                field.env_var.to_string(),
                format!("secret://{}/{}", secret_scope, field.key),
            );
        } else {
            let val = req
                .config
                .get(field.key)
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .unwrap_or(field.default_value);
            if field.required && val.is_empty() {
                return Err((
                    StatusCode::BAD_REQUEST,
                    format!("{} is required", field.label),
                ));
            }
            if !val.is_empty() {
                env.insert(field.env_var.to_string(), val.to_string());
            }
        }
    }

    let desc = req
        .description
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(tpl.description)
        .to_string();

    Ok(PluginManifest {
        name: plugin_name.to_string(),
        transport: PluginTransport::Stdio,
        command: resolve_python_binary(),
        args: vec![script_path.to_string_lossy().to_string()],
        url: None,
        headers: BTreeMap::new(),
        env,
        secret_scopes: if has_secret_scope {
            vec![secret_scope]
        } else {
            vec![]
        },
        description: desc,
        enabled: req.enabled,
        eager: false,
        cwd: None,
        tools_include: req.tools_include.clone(),
        read_only_tools: req.read_only_tools.clone(),
        connector_id: Some(tpl.id.to_string()),
        oauth: None,
    })
}

async fn build_custom_http_manifest(
    rt: &Arc<ModestyRuntime>,
    plugin_name: &str,
    req: &InstallConnectorReq,
) -> Result<PluginManifest, (StatusCode, String)> {
    let raw_url = req
        .url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                "HTTP connector requires 'url'".to_string(),
            )
        })?;
    let parsed = url::Url::parse(raw_url)
        .map_err(|e| (StatusCode::BAD_REQUEST, format!("invalid url: {e}")))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err((
            StatusCode::BAD_REQUEST,
            "HTTP connector URL must use http:// or https://".to_string(),
        ));
    }

    let mut headers = req.headers.clone();
    let mut secret_scopes = Vec::new();
    let auth_hdr = req
        .auth_header
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Authorization")
        .to_string();
    let auth_prefix = req.auth_prefix.as_deref().unwrap_or("Bearer ");

    let token_val = req
        .auth_token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    rt.reload_vault_from_disk().await;
    if let Some(tok) = token_val {
        rt.vault
            .write()
            .await
            .set(plugin_name, "api_token", tok)
            .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
        rt.sync_redactor().await;
        headers.insert(
            auth_hdr,
            format!("{auth_prefix}secret://{plugin_name}/api_token"),
        );
        secret_scopes.push(plugin_name.to_string());
    } else {
        // Preserve existing token if one was already sealed for this custom connector.
        let exists = rt
            .vault
            .read()
            .await
            .get_unscoped(plugin_name, "api_token")
            .is_some();
        if exists && !headers.contains_key(&auth_hdr) {
            headers.insert(
                auth_hdr,
                format!("{auth_prefix}secret://{plugin_name}/api_token"),
            );
            secret_scopes.push(plugin_name.to_string());
        } else if headers.values().any(|v| v.contains("secret://")) {
            secret_scopes.push(plugin_name.to_string());
        }
    }

    let desc = req
        .description
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Custom Streamable HTTP MCP connector")
        .to_string();

    Ok(PluginManifest {
        name: plugin_name.to_string(),
        transport: PluginTransport::Http,
        command: String::new(),
        args: vec![],
        url: Some(raw_url.to_string()),
        headers,
        env: BTreeMap::new(),
        secret_scopes,
        description: desc,
        enabled: req.enabled,
        eager: false,
        cwd: None,
        tools_include: req.tools_include.clone(),
        read_only_tools: req.read_only_tools.clone(),
        connector_id: Some("custom_http".to_string()),
        oauth: None,
    })
}

async fn build_custom_stdio_manifest(
    rt: &Arc<ModestyRuntime>,
    plugin_name: &str,
    req: &InstallConnectorReq,
) -> Result<PluginManifest, (StatusCode, String)> {
    let command = req
        .command
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                "Stdio connector requires 'command'".to_string(),
            )
        })?
        .to_string();

    let mut env = req.env.clone();
    let mut secret_scopes = Vec::new();
    for (env_key, raw_val) in &req.secrets {
        let trimmed_key = env_key.trim();
        let trimmed_val = raw_val.trim();
        if trimmed_key.is_empty() || trimmed_val.is_empty() {
            continue;
        }
        let skey = validate_secret_key(&trimmed_key.to_ascii_lowercase())
            .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
        rt.vault
            .write()
            .await
            .set(plugin_name, &skey, trimmed_val)
            .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
        rt.sync_redactor().await;
        env.insert(
            trimmed_key.to_string(),
            format!("secret://{plugin_name}/{skey}"),
        );
        if !secret_scopes.iter().any(|s| s == plugin_name) {
            secret_scopes.push(plugin_name.to_string());
        }
    }
    if env.values().any(|v| v.contains("secret://"))
        && !secret_scopes.iter().any(|s| s == plugin_name)
    {
        secret_scopes.push(plugin_name.to_string());
    }

    let desc = req
        .description
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Custom stdio MCP connector")
        .to_string();

    Ok(PluginManifest {
        name: plugin_name.to_string(),
        transport: PluginTransport::Stdio,
        command,
        args: req.args.clone(),
        url: None,
        headers: BTreeMap::new(),
        env,
        secret_scopes,
        description: desc,
        enabled: req.enabled,
        eager: false,
        cwd: req
            .cwd
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string),
        tools_include: req.tools_include.clone(),
        read_only_tools: req.read_only_tools.clone(),
        connector_id: Some("custom_stdio".to_string()),
        oauth: None,
    })
}

pub async fn api_connectors_test(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(raw_name): Path<String>,
    body: Option<Json<TestConnectorReq>>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let name = validate_plugin_name(&raw_name).map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    let run_health = body.map(|b| b.run_health_tool).unwrap_or(true);
    let mut manifest = {
        let reg = rt.plugins.lock().await;
        reg.list_manifests().into_iter().find(|m| m.name == name)
    }
    .ok_or_else(|| {
        (
            StatusCode::NOT_FOUND,
            format!("connector '{name}' not found"),
        )
    })?;

    let _ = crate::oauth::maybe_refresh_oauth_token(&rt, &mut manifest, false).await;

    let t0 = Instant::now();
    let tools = match rt.test_plugin_manifest(&manifest).await {
        Ok(t) => t,
        Err(err) => {
            return Ok(Json(json!({
                "ok": false,
                "name": name,
                "latency_ms": t0.elapsed().as_millis() as u64,
                "error": rt.scrub(&err),
            })));
        }
    };

    // Optionally run the connector's built-in read-only health check tool if connected.
    let mut health_output: Option<String> = None;
    let mut health_ok: Option<bool> = None;
    if run_health {
        let health_tool_name = manifest
            .connector_id
            .as_deref()
            .and_then(find_template)
            .map(|t| t.health_tool)
            .filter(|t| !t.is_empty());

        if let Some(ht) = health_tool_name {
            let client_opt = {
                let reg = rt.plugins.lock().await;
                if reg.is_tool_read_only(&name, ht) {
                    reg.get_client(&name)
                } else {
                    None
                }
            };
            if let Some(client) = client_opt {
                match PluginRegistry::call_tool_detached(client, ht, json!({})).await {
                    Ok(out) => {
                        health_ok = Some(true);
                        health_output = Some(rt.scrub(&out));
                    }
                    Err(e) => {
                        health_ok = Some(false);
                        health_output = Some(rt.scrub(&e.to_string()));
                    }
                }
            }
        }
    }

    let read_only_count = tools.iter().filter(|t| t.read_only).count();
    let write_count = tools.len().saturating_sub(read_only_count);
    let overall_ok = health_ok.unwrap_or(true);

    Ok(Json(json!({
        "ok": overall_ok,
        "name": name,
        "latency_ms": t0.elapsed().as_millis() as u64,
        "tool_count": tools.len(),
        "read_only_count": read_only_count,
        "write_count": write_count,
        "health_ok": health_ok,
        "health_output": health_output,
        "tools": tools.iter().map(|t| json!({
            "name": t.name,
            "qualified_name": t.qualified_name,
            "read_only": t.read_only,
            "description": t.description,
        })).collect::<Vec<_>>(),
    })))
}

pub async fn api_connectors_toggle(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(raw_name): Path<String>,
    Json(req): Json<ToggleConnectorReq>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let name = validate_plugin_name(&raw_name).map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    let mut manifest = {
        let reg = rt.plugins.lock().await;
        reg.list_manifests().into_iter().find(|m| m.name == name)
    }
    .ok_or_else(|| {
        (
            StatusCode::NOT_FOUND,
            format!("connector '{name}' not found"),
        )
    })?;

    manifest.enabled = req.enabled;
    let path = manifest_file_path_for(&rt.plugins_dir(), &name);
    write_manifest_atomic(&path, &manifest).map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;

    match rt.upsert_and_connect_plugin(manifest.clone()).await {
        Ok(count) => Ok(Json(json!({
            "ok": true,
            "name": name,
            "enabled": manifest.enabled,
            "connected": manifest.enabled,
            "tool_count": count,
        }))),
        Err(err) => Ok(Json(json!({
            "ok": false,
            "name": name,
            "enabled": manifest.enabled,
            "connected": false,
            "error": rt.scrub(&err),
        }))),
    }
}

pub async fn api_connectors_reload(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(raw_name): Path<String>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let name = validate_plugin_name(&raw_name).map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    let path = manifest_file_path_for(&rt.plugins_dir(), &name);
    let mut manifest: PluginManifest = if path.is_file() {
        let text = std::fs::read_to_string(&path)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        toml::from_str(&text)
            .map_err(|e| (StatusCode::BAD_REQUEST, format!("invalid manifest: {e}")))?
    } else {
        let reg = rt.plugins.lock().await;
        reg.list_manifests()
            .into_iter()
            .find(|m| m.name == name)
            .ok_or_else(|| {
                (
                    StatusCode::NOT_FOUND,
                    format!("connector '{name}' not found"),
                )
            })?
    };

    let _ = crate::oauth::maybe_refresh_oauth_token(&rt, &mut manifest, false).await;

    match rt.upsert_and_connect_plugin(manifest.clone()).await {
        Ok(count) => Ok(Json(json!({
            "ok": true,
            "name": name,
            "connected": manifest.enabled,
            "tool_count": count,
        }))),
        Err(err) => Ok(Json(json!({
            "ok": false,
            "name": name,
            "connected": false,
            "error": rt.scrub(&err),
        }))),
    }
}

pub async fn api_connectors_reload_all(State(rt): State<Arc<ModestyRuntime>>) -> Json<Value> {
    let results = rt.reload_all_plugins_from_disk().await;
    let summary: Vec<Value> = results
        .into_iter()
        .map(|(name, res)| match res {
            Ok(count) => json!({"name": name, "ok": true, "tool_count": count}),
            Err(err) => json!({"name": name, "ok": false, "error": rt.scrub(&err)}),
        })
        .collect();
    Json(json!({ "ok": true, "results": summary }))
}

pub async fn api_connectors_delete(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(raw_name): Path<String>,
    Query(q): Query<DeleteConnectorQuery>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let name = validate_plugin_name(&raw_name).map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    let manifest_opt = {
        let reg = rt.plugins.lock().await;
        reg.list_manifests().into_iter().find(|m| m.name == name)
    };
    rt.disconnect_plugin_live(&name, true).await;

    let path = manifest_file_path_for(&rt.plugins_dir(), &name);
    let mut removed_file = false;
    if path.is_file() {
        std::fs::remove_file(&path)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        removed_file = true;
    }

    let mut revoked_secrets = 0usize;
    if q.revoke_secrets {
        let scopes: Vec<String> = manifest_opt
            .map(|m| m.secret_scopes)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| vec![name.clone()]);
        let handles = rt.vault.read().await.list_handles();
        for h in handles {
            let Some(rest) = h.strip_prefix("secret://") else {
                continue;
            };
            let Some((sc, key)) = rest.split_once('/') else {
                continue;
            };
            if scopes.iter().any(|s| s == sc)
                && rt.vault.write().await.remove(sc, key).unwrap_or(false)
            {
                revoked_secrets += 1;
            }
        }
        if revoked_secrets > 0 {
            rt.sync_redactor().await;
        }
    }

    Ok(Json(json!({
        "ok": true,
        "name": name,
        "removed_file": removed_file,
        "revoked_secrets": revoked_secrets,
    })))
}

/// Return full MCP tool definitions (including `inputSchema` and `annotations`) for a connected plugin.
pub async fn api_connectors_tools(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(raw_name): Path<String>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let name = validate_plugin_name(&raw_name).map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    let (exists, connected, tools) = {
        let reg = rt.plugins.lock().await;
        let exists = reg.list_manifests().iter().any(|m| m.name == name);
        let connected = reg.is_connected(&name);
        let tools: Vec<Value> = reg
            .list_tools()
            .into_iter()
            .filter(|t| t.plugin == name)
            .map(|t| {
                json!({
                    "name": t.name,
                    "description": t.description,
                    "inputSchema": t.input_schema,
                    "annotations": { "readOnlyHint": t.read_only },
                })
            })
            .collect();
        (exists, connected, tools)
    };
    if !exists {
        return Err((
            StatusCode::NOT_FOUND,
            format!("connector '{name}' not found"),
        ));
    }
    Ok(Json(json!({
        "ok": true,
        "name": name,
        "connected": connected,
        "tools": tools,
    })))
}

/// Execute a tool on a live connected connector (with OAuth auto-refresh, secret redaction,
/// and append-only audit logging) so trusted local MCP clients (like Antigravity) can share
/// Modesty's encrypted vault & OAuth sessions without duplicating credentials.
pub async fn api_connectors_call(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(raw_name): Path<String>,
    Json(req): Json<CallConnectorToolReq>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let name = validate_plugin_name(&raw_name).map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    let tool = req.tool.trim().to_string();
    if tool.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "tool name is required".to_string()));
    }

    // Auto-refresh OAuth token if near expiry before calling.
    let manifest_opt = {
        let reg = rt.plugins.lock().await;
        reg.list_manifests().into_iter().find(|m| m.name == name)
    };
    if let Some(mut manifest) = manifest_opt {
        if let Ok(true) = crate::oauth::maybe_refresh_oauth_token(&rt, &mut manifest, false).await {
            let _ = rt.upsert_and_connect_plugin(manifest).await;
        }
    }

    let client = {
        let reg = rt.plugins.lock().await;
        if !reg.is_tool_allowed(&name, &tool) {
            return Err((
                StatusCode::FORBIDDEN,
                format!("tool '{tool}' on connector '{name}' is not allowed"),
            ));
        }
        reg.get_client(&name).ok_or_else(|| {
            (
                StatusCode::SERVICE_UNAVAILABLE,
                format!("connector '{name}' is not connected"),
            )
        })?
    };

    let args = if req.arguments.is_object() {
        req.arguments
    } else {
        json!({})
    };
    let args_preview = rt.scrub(&args.to_string());
    let summary = format!(
        "bridge {name}.{tool} args={}",
        &args_preview[..args_preview.floor_char_boundary(args_preview.len().min(300))]
    );

    match PluginRegistry::call_tool_detached(client, &tool, args).await {
        Ok(out) => {
            let scrubbed = rt.scrub(&out);
            let _ = rt.effects.record_custom_audit(
                "mcp-bridge",
                "plugin_tool",
                &summary,
                "bridge_call",
                true,
                &scrubbed,
            );
            Ok(Json(json!({
                "ok": true,
                "name": name,
                "tool": tool,
                "output": scrubbed,
            })))
        }
        Err(e) => {
            let scrubbed = rt.scrub(&e.to_string());
            let _ = rt.effects.record_custom_audit(
                "mcp-bridge",
                "plugin_tool",
                &summary,
                "bridge_call",
                false,
                &scrubbed,
            );
            Ok(Json(json!({
                "ok": false,
                "name": name,
                "tool": tool,
                "error": scrubbed,
            })))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_contains_all_first_wave_connectors() {
        let ids: Vec<&str> = catalog_templates().iter().map(|t| t.id).collect();
        for expected in [
            "mail",
            "cloudflare",
            "stripe",
            "github",
            "linear",
            "slack",
            "notion",
        ] {
            assert!(
                ids.contains(&expected),
                "missing catalog template {expected}"
            );
        }
    }

    #[test]
    fn validate_plugin_name_blocks_traversal_and_bad_chars() {
        assert_eq!(validate_plugin_name("stripe").unwrap(), "stripe");
        assert_eq!(validate_plugin_name("my-mail_2").unwrap(), "my-mail_2");
        assert!(validate_plugin_name("").is_err());
        assert!(validate_plugin_name("../evil").is_err());
        assert!(validate_plugin_name("foo/bar").is_err());
        assert!(validate_plugin_name("UPPER").is_err());
        assert!(validate_plugin_name("-leading-dash").is_err());
    }
}
