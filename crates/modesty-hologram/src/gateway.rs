//! Ultra-lightweight `std::net::TcpStream` Modesty gateway poller.
//! Zero tokio, zero reqwest, zero TLS overhead (~100 KB stack, ~0% idle CPU).

use crate::brain::{EnvTelemetry, WorkMode};
use serde_json::Value;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use std::time::Duration;

#[derive(Clone, Debug)]
pub struct GatewaySnapshot {
    pub online: bool,
    pub mode: WorkMode,
    pub label: String,
    pub env: EnvTelemetry,
    pub just_finished_busy: bool,
}

impl Default for GatewaySnapshot {
    fn default() -> Self {
        Self {
            online: false,
            mode: WorkMode::Idle,
            label: "STANDALONE".into(),
            env: EnvTelemetry {
                quirks_enabled: true,
                ..Default::default()
            },
            just_finished_busy: false,
        }
    }
}

pub fn load_gateway_config(cli_url: Option<String>, cli_token: Option<String>) -> (String, String) {
    let mut url = cli_url
        .or_else(|| std::env::var("MODESTY_URL").ok())
        .unwrap_or_default();
    let mut token = cli_token
        .or_else(|| std::env::var("MODESTY_TOKEN").ok())
        .unwrap_or_default();

    if url.is_empty() || token.is_empty() {
        if let Some(home) = dirs::home_dir() {
            let p = home.join(".modesty").join("desktop-prefs.json");
            if let Ok(raw) = std::fs::read_to_string(p) {
                if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                    if url.is_empty() {
                        if let Some(u) = v.get("gatewayUrl").and_then(Value::as_str) {
                            url = u.trim().to_string();
                        }
                    }
                    if token.is_empty() {
                        if let Some(tk) = v.get("gatewayToken").and_then(Value::as_str) {
                            token = tk.trim().to_string();
                        }
                    }
                }
            }
        }
    }

    if url.is_empty() {
        let bind = std::env::var("MODESTY_BIND").unwrap_or_else(|_| "127.0.0.1:8790".into());
        url = format!("http://{bind}");
    }
    (url.trim_end_matches('/').to_string(), token)
}

fn parse_host_port(base_url: &str) -> Option<(String, u16)> {
    let stripped = base_url
        .strip_prefix("http://")
        .or_else(|| base_url.strip_prefix("https://"))
        .unwrap_or(base_url);
    let authority = stripped.split('/').next()?;
    if let Some((h, p)) = authority.rsplit_once(':') {
        let port = p.parse::<u16>().ok()?;
        Some((h.to_string(), port))
    } else {
        Some((authority.to_string(), 80))
    }
}

fn http_get_json(addr: SocketAddr, host: &str, path: &str, token: &str) -> Option<Value> {
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(750)).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(900)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
    let auth = if token.is_empty() {
        String::new()
    } else {
        format!("Authorization: Bearer {token}\r\n")
    };
    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: {host}\r\n{auth}Connection: close\r\nAccept: application/json\r\n\r\n"
    );
    stream.write_all(req.as_bytes()).ok()?;

    let mut buf = Vec::with_capacity(4096);
    let _ = stream.read_to_end(&mut buf);
    let sep = buf.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = std::str::from_utf8(&buf[..sep]).ok()?;
    if !head.starts_with("HTTP/1.1 200") && !head.starts_with("HTTP/1.0 200") {
        return None;
    }
    let body = &buf[sep + 4..];
    // Handle chunked transfer encoding if present
    let is_chunked = head.to_ascii_lowercase().contains("transfer-encoding: chunked");
    if is_chunked {
        let decoded = decode_chunked(body)?;
        serde_json::from_slice(&decoded).ok()
    } else {
        serde_json::from_slice(body).ok()
    }
}

fn decode_chunked(mut data: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    while !data.is_empty() {
        let crlf = data.windows(2).position(|w| w == b"\r\n")?;
        let len_str = std::str::from_utf8(&data[..crlf]).ok()?.trim();
        let size = usize::from_str_radix(len_str.split(';').next()?, 16).ok()?;
        data = &data[crlf + 2..];
        if size == 0 {
            break;
        }
        if data.len() < size {
            return None;
        }
        out.extend_from_slice(&data[..size]);
        data = &data[size..];
        if data.starts_with(b"\r\n") {
            data = &data[2..];
        }
    }
    Some(out)
}

pub fn spawn_poller(
    base_url: String,
    token: String,
    shared: Arc<Mutex<GatewaySnapshot>>,
    stop: Arc<AtomicBool>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let Some((host, port)) = parse_host_port(&base_url) else {
            return;
        };
        let mut poll_tick: u32 = 0;
        let mut failures: u32 = 0;
        let mut was_busy = false;

        while !stop.load(Ordering::Relaxed) {
            let addr_opt = format!("{host}:{port}").to_socket_addrs().ok().and_then(|mut it| it.next());
            if let Some(addr) = addr_opt {
                if let Some(status) = http_get_json(addr, &host, "/api/status", &token) {
                    failures = 0;
                    let jobs = http_get_json(addr, &host, "/api/jobs", &token).unwrap_or(Value::Null);
                    let sessions = http_get_json(addr, &host, "/api/sessions", &token).unwrap_or(Value::Null);
                    // Poll hardware proprioception (/api/senses) every ~3rd cycle (~5.5s)
                    let senses = if poll_tick % 3 == 0 {
                        http_get_json(addr, &host, "/api/senses", &token)
                    } else {
                        None
                    };
                    poll_tick = poll_tick.wrapping_add(1);

                    let pending_approvals = status.get("pending_approvals").and_then(Value::as_u64).unwrap_or(0);
                    let active_subagents = status.get("active_subagents").and_then(Value::as_u64).unwrap_or(0) as u32;

                    let active_jobs = if let Some(sum) = jobs.get("summary") {
                        sum.get("running").and_then(Value::as_u64).unwrap_or(0)
                            + sum.get("pending").and_then(Value::as_u64).unwrap_or(0)
                    } else if let Some(arr) = jobs.get("jobs").and_then(Value::as_array) {
                        arr.iter()
                            .filter(|j| {
                                matches!(
                                    j.get("status").and_then(Value::as_str).unwrap_or("").to_ascii_lowercase().as_str(),
                                    "running" | "pending" | "awaiting_handoff" | "awaiting_verification"
                                )
                            })
                            .count() as u64
                    } else {
                        0
                    };

                    let sess_arr = sessions
                        .get("sessions")
                        .and_then(Value::as_array)
                        .or_else(|| sessions.as_array());
                    let active_sess = sess_arr.and_then(|arr| {
                        arr.iter().find(|s| {
                            s.get("running").and_then(Value::as_bool).unwrap_or(false)
                                || s.get("is_running").and_then(Value::as_bool).unwrap_or(false)
                                || s.get("active_turn").and_then(Value::as_bool).unwrap_or(false)
                                || matches!(s.get("status").and_then(Value::as_str), Some("running" | "streaming"))
                        })
                    });

                    let active_tool = status
                        .get("active_tool")
                        .and_then(Value::as_str)
                        .or_else(|| active_sess.and_then(|s| s.get("active_tool").and_then(Value::as_str)))
                        .or_else(|| active_sess.and_then(|s| s.get("current_tool").and_then(Value::as_str)))
                        .unwrap_or("")
                        .trim()
                        .to_string();

                    let (mode, label) = if pending_approvals > 0 {
                        (WorkMode::Alert, format!("APPROVAL ({pending_approvals})"))
                    } else if active_subagents > 0 {
                        (WorkMode::Swarm, format!("SWARM · {active_subagents} AGENTS"))
                    } else if !active_tool.is_empty() {
                        let m = WorkMode::classify_tool(&active_tool);
                        (m, format!("{} · {}", m.as_str().to_ascii_uppercase(), active_tool.to_ascii_uppercase()))
                    } else if active_jobs > 0 {
                        (WorkMode::Building, format!("WORKING · {active_jobs} JOB{}", if active_jobs == 1 { "" } else { "S" }))
                    } else if active_sess.is_some()
                        || status.get("busy").and_then(Value::as_bool).unwrap_or(false)
                        || status.get("active_turns").and_then(Value::as_u64).unwrap_or(0) > 0
                    {
                        (WorkMode::Coding, "CODING & THINKING".into())
                    } else {
                        (WorkMode::Idle, "READY".into())
                    };

                    let is_busy_now = mode.is_task_active();
                    let finished = was_busy && mode == WorkMode::Idle;
                    was_busy = is_busy_now;

                    if let Ok(mut guard) = shared.lock() {
                        guard.online = true;
                        guard.mode = mode;
                        guard.label = label;
                        guard.env.subagents = active_subagents;
                        guard.env.active_tool = active_tool;
                        if finished {
                            guard.just_finished_busy = true;
                        }
                        if let Some(sn) = senses.and_then(|v| v.get("snapshot").cloned()) {
                            if let Some(hw) = sn.get("hardware") {
                                if let Some(gpu0) = hw.get("gpus").and_then(Value::as_array).and_then(|a| a.first()) {
                                    guard.env.gpu_temp_c = gpu0.get("temp_c").and_then(Value::as_f64).map(|x| x as f32);
                                    guard.env.gpu_util = gpu0.get("util_pct").and_then(Value::as_f64).unwrap_or(0.0) as f32;
                                }
                                if let Some(load) = hw.get("load") {
                                    guard.env.cpu_load = load.get("one").and_then(Value::as_f64).unwrap_or(0.0) as f32;
                                }
                                if let Some(mem) = hw.get("memory") {
                                    guard.env.mem_pct = mem.get("used_pct").and_then(Value::as_f64).unwrap_or(0.0) as f32;
                                }
                            }
                        }
                    }
                } else {
                    failures = (failures + 1).min(6);
                    if let Ok(mut guard) = shared.lock() {
                        guard.online = false;
                        guard.mode = WorkMode::Idle;
                        guard.label = "STANDALONE".into();
                    }
                }
            } else {
                failures = (failures + 1).min(6);
            }

            let sleep_ms = if failures == 0 { 1800 } else { (2200 * failures as u64).min(12_000) };
            let mut waited = 0u64;
            while waited < sleep_ms && !stop.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(120));
                waited += 120;
            }
        }
    })
}
