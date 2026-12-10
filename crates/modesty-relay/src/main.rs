use std::collections::HashSet;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result};
use clap::Parser;
use modesty_relay::{build_router, spawn_sweeper, RelayConfig, RelayState};
use tokio::net::TcpListener;

#[derive(Debug, Parser)]
#[command(
    name = "modesty-relay",
    version,
    about = "Zero-knowledge encrypted mailbox relay for Modesty peer-to-peer messaging"
)]
struct Cli {
    /// Socket address to bind the HTTP/SSE server to (env: RELAY_BIND)
    #[arg(long, default_value = "127.0.0.1:8795")]
    bind: String,

    /// Path to the SQLite WAL mailbox database (env: RELAY_DB)
    #[arg(long, default_value = "./relay.db")]
    db: PathBuf,

    /// Public hostname used in relay challenge-response auth signatures (env: RELAY_PUBLIC_HOST)
    #[arg(long, default_value = "localhost")]
    public_host: String,

    /// Optional comma-separated list of allowed peer_ids for private/firm relays (env: RELAY_ALLOWED_PEERS)
    #[arg(long)]
    allowed_peers: Option<String>,

    /// Maximum POST /v1/envelopes requests per minute per client IP
    #[arg(long, default_value_t = 30)]
    rate_limit: u32,

    /// Optional directory serving self-hosted Modesty app & server updates (env: RELAY_UPDATES_DIR)
    #[arg(long)]
    updates_dir: Option<PathBuf>,

    /// Optional comma-separated trusted reverse-proxy IPs whose CF-Connecting-IP / X-Forwarded-For headers are honored (env: RELAY_TRUSTED_PROXIES)
    #[arg(long)]
    trusted_proxies: Option<String>,
}

fn resolve_arg_or_env(cli_val: String, default_val: &str, env_key: &str) -> String {
    if cli_val != default_val {
        return cli_val;
    }
    match std::env::var(env_key) {
        Ok(v) if !v.trim().is_empty() => v.trim().to_string(),
        _ => cli_val,
    }
}

fn parse_trusted_proxies(raw: Option<String>) -> Result<HashSet<IpAddr>> {
    let Some(raw) = raw.or_else(|| std::env::var("RELAY_TRUSTED_PROXIES").ok()) else {
        return Ok(HashSet::new());
    };
    let mut set = HashSet::new();
    for entry in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let ip: IpAddr = entry
            .parse()
            .with_context(|| format!("invalid trusted proxy IP '{entry}'"))?;
        set.insert(ip);
    }
    Ok(set)
}

fn parse_allowed_peers(raw: Option<String>) -> Option<HashSet<String>> {
    let raw = raw.or_else(|| std::env::var("RELAY_ALLOWED_PEERS").ok())?;
    let set: HashSet<String> = raw
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect();
    if set.is_empty() {
        None
    } else {
        Some(set)
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();

    let bind_raw = resolve_arg_or_env(cli.bind, "127.0.0.1:8795", "RELAY_BIND");
    let bind_addr: SocketAddr = bind_raw
        .parse()
        .with_context(|| format!("invalid bind address '{bind_raw}'"))?;

    let db_path = if cli.db == std::path::Path::new("./relay.db") {
        match std::env::var("RELAY_DB") {
            Ok(v) if !v.trim().is_empty() => PathBuf::from(v.trim()),
            _ => cli.db,
        }
    } else {
        cli.db
    };

    let public_host = resolve_arg_or_env(cli.public_host, "localhost", "RELAY_PUBLIC_HOST");
    let allowed_peers = parse_allowed_peers(cli.allowed_peers);
    let trusted_proxies = parse_trusted_proxies(cli.trusted_proxies)?;
    let updates_dir = cli.updates_dir.or_else(|| {
        std::env::var("RELAY_UPDATES_DIR")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    });

    let config = RelayConfig {
        bind_addr,
        db_path,
        public_host,
        rate_limit_per_min: cli.rate_limit,
        trusted_proxies,
        allowed_peers,
        updates_dir,
        ..RelayConfig::default()
    };

    let state = Arc::new(RelayState::open(config)?);
    let _sweeper = spawn_sweeper(Arc::clone(&state));

    let app = build_router(Arc::clone(&state));
    let listener = TcpListener::bind(state.config.bind_addr)
        .await
        .with_context(|| format!("bind TCP listener on {}", state.config.bind_addr))?;

    eprintln!(
        "modesty-relay v{} listening on {} (public_host={}, db={})",
        env!("CARGO_PKG_VERSION"),
        listener.local_addr()?,
        state.config.public_host,
        state.config.db_path.display()
    );

    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await
    .context("serve modesty-relay HTTP/SSE server")?;

    Ok(())
}
