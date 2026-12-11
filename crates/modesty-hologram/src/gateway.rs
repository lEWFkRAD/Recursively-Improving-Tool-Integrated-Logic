//! Zero-dependency `std::net::TcpStream` Modesty gateway client.
//! - Zero serde, zero serde_json, zero tokio, zero reqwest!
//! - Polls `/api/status`, `/api/jobs`, `/api/sessions`, `/api/senses`
//! - Live streaming `POST /api/chat` SSE (animates the mouse in real time to every reasoning/tool/content token!)
//! - Direct `POST /api/subagents/spawn` background job dispatch
//! - One-click `POST /api/approvals/{id}/decide` approval resolution

use crate::brain::{EnvTelemetry, WorkMode};
use std::io::{BufRead, BufReader, Read, Write};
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
    pub pending_approvals: u32,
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
            pending_approvals: 0,
            just_finished_busy: false,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct ChatStreamState {
    pub active: bool,
    pub live_mode: Option<WorkMode>,
    pub status_line: String,
    pub reply_text: String,
    pub finished_pulse: bool,
}

pub fn load_gateway_config(cli_url: Option<String>, cli_token: Option<String>) -> (String, String) {
    let mut url = cli_url.or_else(|| std::env::var("MODESTY_URL").ok()).unwrap_or_default();
    let mut token = cli_token.or_else(|| std::env::var("MODESTY_TOKEN").ok()).unwrap_or_default();

    if url.is_empty() || token.is_empty() {
        if let Ok(home) = std::env::var("HOME") {
            let p = format!("{home}/.modesty/desktop-prefs.json");
            if let Ok(raw) = std::fs::read_to_string(p) {
                if url.is_empty() {
                    if let Some(u) = json_get_str(&raw, "gatewayUrl") {
                        url = u.trim().to_string();
                    }
                }
                if token.is_empty() {
                    if let Some(tk) = json_get_str(&raw, "gatewayToken") {
                        token = tk.trim().to_string();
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

// ── Tiny Zero-Dependency JSON Helpers ───────────────────────────────────────
pub fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {}
            c => out.push(c),
        }
    }
    out
}

fn find_key_value<'a>(json: &'a str, key: &str) -> Option<&'a str> {
    let needle = format!("\"{key}\"");
    let mut rest = json;
    while let Some(idx) = rest.find(&needle) {
        let after = rest[idx + needle.len()..].trim_start();
        if let Some(val) = after.strip_prefix(':') {
            return Some(val.trim_start());
        }
        rest = &rest[idx + needle.len()..];
    }
    None
}

pub fn json_get_str(json: &str, key: &str) -> Option<String> {
    let val = find_key_value(json, key)?;
    let s = val.strip_prefix('"')?;
    let mut out = String::new();
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '"' {
            return Some(out);
        }
        if c == '\\' {
            match chars.next()? {
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                '/' => out.push('/'),
                'u' => {
                    let mut hex = String::with_capacity(4);
                    for _ in 0..4 {
                        if let Some(h) = chars.next() {
                            hex.push(h);
                        }
                    }
                    if let Ok(code) = u32::from_str_radix(&hex, 16) {
                        if let Some(uc) = char::from_u32(code) {
                            out.push(uc);
                        }
                    }
                }
                other => out.push(other),
            }
        } else {
            out.push(c);
        }
    }
    None
}

pub fn json_get_f64(json: &str, key: &str) -> Option<f64> {
    let val = find_key_value(json, key)?;
    let end = val
        .find(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-' || c == '+' || c == 'e' || c == 'E'))
        .unwrap_or(val.len());
    if end == 0 {
        return None;
    }
    val[..end].parse::<f64>().ok()
}

pub fn json_get_bool(json: &str, key: &str) -> Option<bool> {
    let val = find_key_value(json, key)?;
    if val.starts_with("true") {
        Some(true)
    } else if val.starts_with("false") {
        Some(false)
    } else {
        None
    }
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

fn resolve_addr(base_url: &str) -> Option<(SocketAddr, String)> {
    let (host, port) = parse_host_port(base_url)?;
    let addr = format!("{host}:{port}").to_socket_addrs().ok()?.next()?;
    Some((addr, host))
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

fn http_request(addr: SocketAddr, host: &str, method: &str, path: &str, token: &str, body: Option<&str>) -> Option<String> {
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(800)).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(1200)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(600)));
    let auth = if token.is_empty() {
        String::new()
    } else {
        format!("Authorization: Bearer {token}\r\n")
    };
    let req = if let Some(b) = body {
        format!(
            "{method} {path} HTTP/1.1\r\nHost: {host}\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{b}",
            b.len()
        )
    } else {
        format!("{method} {path} HTTP/1.1\r\nHost: {host}\r\n{auth}Connection: close\r\nAccept: application/json\r\n\r\n")
    };
    stream.write_all(req.as_bytes()).ok()?;

    let mut buf = Vec::with_capacity(4096);
    let _ = stream.read_to_end(&mut buf);
    let sep = buf.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = std::str::from_utf8(&buf[..sep]).ok()?;
    if !head.starts_with("HTTP/1.1 200") && !head.starts_with("HTTP/1.0 200") && !head.starts_with("HTTP/1.1 201") {
        return None;
    }
    let raw_body = &buf[sep + 4..];
    if head.to_ascii_lowercase().contains("transfer-encoding: chunked") {
        let dec = decode_chunked(raw_body)?;
        String::from_utf8(dec).ok()
    } else {
        String::from_utf8(raw_body.to_vec()).ok()
    }
}

/// Stream a direct chat turn with Modesty (`POST /api/chat`) in a background thread!
pub fn send_chat_async(
    base_url: String,
    token: String,
    message: String,
    chat_state: Arc<Mutex<ChatStreamState>>,
) {
    std::thread::spawn(move || {
        if let Ok(mut st) = chat_state.lock() {
            st.active = true;
            st.live_mode = Some(WorkMode::Thinking);
            st.status_line = "THINKING...".into();
            st.reply_text.clear();
            st.finished_pulse = false;
        }
        let Some((addr, host)) = resolve_addr(&base_url) else {
            if let Ok(mut st) = chat_state.lock() {
                st.active = false;
                st.live_mode = None;
                st.status_line = "GATEWAY OFFLINE".into();
                st.reply_text = "Could not connect to Modesty gateway.".into();
            }
            return;
        };

        let body = format!(
            "{{\"session_id\":\"mouse-companion\",\"message\":\"{}\",\"origin\":\"obsidian-mouse-rust\"}}",
            json_escape(&message)
        );
        let auth = if token.is_empty() {
            String::new()
        } else {
            format!("Authorization: Bearer {token}\r\n")
        };
        let req = format!(
            "POST /api/chat HTTP/1.1\r\nHost: {host}\r\n{auth}Content-Type: application/json\r\nAccept: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );

        let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_secs(2)) else {
            if let Ok(mut st) = chat_state.lock() {
                st.active = false;
                st.live_mode = None;
                st.status_line = "GATEWAY OFFLINE".into();
                st.reply_text = "Start Modesty daemon on :8790 to talk!".into();
            }
            return;
        };
        let _ = stream.set_read_timeout(Some(Duration::from_secs(90)));
        if stream.write_all(req.as_bytes()).is_err() {
            return;
        }

        let mut reader = BufReader::new(stream);
        // Skip HTTP response headers
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if line == "\r\n" || line == "\n" {
                        break;
                    }
                }
            }
        }

        // Read SSE stream line-by-line
        let mut fence_count = 0usize;
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let trimmed = line.trim();
                    let Some(payload) = trimmed.strip_prefix("data:").map(str::trim) else {
                        continue;
                    };
                    if payload.is_empty() || payload == "[DONE]" {
                        continue;
                    }
                    let kind = json_get_str(payload, "event")
                        .or_else(|| json_get_str(payload, "type"))
                        .unwrap_or_default();

                    if kind == "reasoning_delta" {
                        if let Ok(mut st) = chat_state.lock() {
                            st.live_mode = Some(WorkMode::Thinking);
                            st.status_line = "THINKING...".into();
                        }
                    } else if kind == "content_delta" {
                        if let Some(chunk) = json_get_str(payload, "text") {
                            fence_count += chunk.matches("```").count();
                            if let Ok(mut st) = chat_state.lock() {
                                st.live_mode = Some(if fence_count % 2 == 1 { WorkMode::Coding } else { WorkMode::Writing });
                                st.status_line = "REPLYING...".into();
                                st.reply_text.push_str(&chunk);
                                // Keep last ~360 chars crisp in speech bubble
                                if st.reply_text.len() > 600 {
                                    let cut = st.reply_text.len() - 420;
                                    if let Some(idx) = st.reply_text[cut..].find(' ') {
                                        let kept = st.reply_text[cut + idx + 1..].to_string();
                                        st.reply_text = kept;
                                    }
                                }
                            }
                        }
                    } else if kind == "tool_call_progress" || kind == "tir_hop" {
                        let tool = json_get_str(payload, "tool").unwrap_or_default();
                        let mode = WorkMode::classify_tool(&tool);
                        if let Ok(mut st) = chat_state.lock() {
                            st.live_mode = Some(mode);
                            st.status_line = format!("TOOL: {}", tool.to_ascii_uppercase());
                        }
                    } else if kind == "subagent_start" {
                        if let Ok(mut st) = chat_state.lock() {
                            st.live_mode = Some(WorkMode::Swarm);
                            st.status_line = "SWARM RUNNING...".into();
                        }
                    } else if kind == "tool_call_pending" || kind == "ask_user" {
                        if let Ok(mut st) = chat_state.lock() {
                            st.live_mode = Some(WorkMode::Alert);
                            st.status_line = "APPROVAL NEEDED!".into();
                        }
                    } else if kind == "done" {
                        break;
                    }
                }
            }
        }

        if let Ok(mut st) = chat_state.lock() {
            st.active = false;
            st.live_mode = None;
            st.status_line = "READY".into();
            if st.reply_text.is_empty() {
                st.reply_text = "Done!".into();
            }
            st.finished_pulse = true;
        }
    });
}

/// Dispatch an autonomous background job/specialist (`POST /api/subagents/spawn`) right from the mouse!
pub fn dispatch_job_async(
    base_url: String,
    token: String,
    prompt: String,
    chat_state: Arc<Mutex<ChatStreamState>>,
) {
    std::thread::spawn(move || {
        if let Ok(mut st) = chat_state.lock() {
            st.active = true;
            st.live_mode = Some(WorkMode::Swarm);
            st.status_line = "DISPATCHING JOB...".into();
            st.reply_text = format!("Launching background job: {prompt}");
        }
        let Some((addr, host)) = resolve_addr(&base_url) else {
            if let Ok(mut st) = chat_state.lock() {
                st.active = false;
                st.live_mode = None;
                st.status_line = "OFFLINE".into();
                st.reply_text = "Gateway offline — could not spawn job.".into();
            }
            return;
        };

        let body = format!(
            "{{\"session_id\":\"mouse-companion\",\"role\":\"specialist\",\"prompt\":\"{}\",\"read_only\":false,\"max_steps\":12}}",
            json_escape(&prompt)
        );
        let resp = http_request(addr, &host, "POST", "/api/subagents/spawn", &token, Some(&body));
        if let Ok(mut st) = chat_state.lock() {
            st.active = false;
            st.live_mode = None;
            if let Some(r) = resp {
                let id = json_get_str(&r, "id").unwrap_or_else(|| "started".into());
                st.status_line = "JOB DISPATCHED!".into();
                st.reply_text = format!("Job [{id}] running in background! I will watch it for you.");
                st.finished_pulse = true;
            } else {
                st.status_line = "JOB FAILED".into();
                st.reply_text = "Could not dispatch job (check gateway auth/status).".into();
            }
        }
    });
}

/// Approve the first pending approval right from the mouse HUD!
pub fn approve_pending_async(base_url: String, token: String, chat_state: Arc<Mutex<ChatStreamState>>) {
    std::thread::spawn(move || {
        let Some((addr, host)) = resolve_addr(&base_url) else { return };
        let Some(list) = http_request(addr, &host, "GET", "/api/approvals", &token, None) else { return };
        if let Some(id) = json_get_str(&list, "id") {
            let path = format!("/api/approvals/{id}/decide");
            let _ = http_request(addr, &host, "POST", &path, &token, Some("{\"approve\":true}"));
            if let Ok(mut st) = chat_state.lock() {
                st.status_line = "APPROVED!".into();
                st.reply_text = format!("Approved pending request {id}.");
                st.finished_pulse = true;
            }
        }
    });
}

pub fn spawn_poller(
    base_url: String,
    token: String,
    shared: Arc<Mutex<GatewaySnapshot>>,
    stop: Arc<AtomicBool>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut poll_tick: u32 = 0;
        let mut failures: u32 = 0;
        let mut was_busy = false;

        while !stop.load(Ordering::Relaxed) {
            if let Some((addr, host)) = resolve_addr(&base_url) {
                if let Some(status) = http_request(addr, &host, "GET", "/api/status", &token, None) {
                    failures = 0;
                    let jobs = http_request(addr, &host, "GET", "/api/jobs", &token, None).unwrap_or_default();
                    let sessions = http_request(addr, &host, "GET", "/api/sessions", &token, None).unwrap_or_default();
                    let senses = if poll_tick % 3 == 0 {
                        http_request(addr, &host, "GET", "/api/senses", &token, None)
                    } else {
                        None
                    };
                    poll_tick = poll_tick.wrapping_add(1);

                    let pending_approvals = json_get_f64(&status, "pending_approvals").unwrap_or(0.0) as u32;
                    let active_subagents = json_get_f64(&status, "active_subagents").unwrap_or(0.0) as u32;
                    let running_jobs = json_get_f64(&jobs, "running").unwrap_or(0.0) as u32
                        + json_get_f64(&jobs, "pending").unwrap_or(0.0) as u32;
                    let active_sess = sessions.contains("\"running\":true")
                        || sessions.contains("\"is_running\":true")
                        || sessions.contains("\"status\":\"running\"")
                        || sessions.contains("\"status\":\"streaming\"");
                    let active_tool = json_get_str(&status, "active_tool")
                        .or_else(|| json_get_str(&sessions, "active_tool"))
                        .unwrap_or_default();
                    let busy_flag = json_get_bool(&status, "busy").unwrap_or(false)
                        || json_get_f64(&status, "active_turns").unwrap_or(0.0) > 0.0;

                    let (mode, label) = if pending_approvals > 0 {
                        (WorkMode::Alert, format!("APPROVAL ({pending_approvals})"))
                    } else if active_subagents > 0 {
                        (WorkMode::Swarm, format!("SWARM · {active_subagents} AGENTS"))
                    } else if !active_tool.is_empty() {
                        let m = WorkMode::classify_tool(&active_tool);
                        (m, format!("{} · {}", m.as_str().to_ascii_uppercase(), active_tool.to_ascii_uppercase()))
                    } else if running_jobs > 0 {
                        (WorkMode::Building, format!("WORKING · {running_jobs} JOB{}", if running_jobs == 1 { "" } else { "S" }))
                    } else if active_sess || busy_flag {
                        (WorkMode::Coding, "CODING & THINKING".into())
                    } else {
                        (WorkMode::Idle, "READY".into())
                    };

                    let is_busy_now = mode.is_task_active();
                    let finished = was_busy && mode == WorkMode::Idle;
                    was_busy = is_busy_now;

                    if let Ok(mut g) = shared.lock() {
                        g.online = true;
                        g.mode = mode;
                        g.label = label;
                        g.pending_approvals = pending_approvals;
                        g.env.subagents = active_subagents;
                        g.env.active_tool = active_tool;
                        if finished {
                            g.just_finished_busy = true;
                        }
                        if let Some(sn) = senses {
                            g.env.gpu_temp_c = json_get_f64(&sn, "temp_c").map(|v| v as f32);
                            g.env.gpu_util = json_get_f64(&sn, "util_pct").unwrap_or(0.0) as f32;
                            g.env.cpu_load = json_get_f64(&sn, "one").unwrap_or(0.0) as f32;
                            g.env.mem_pct = json_get_f64(&sn, "used_pct").unwrap_or(0.0) as f32;
                        }
                    }
                } else {
                    failures = (failures + 1).min(6);
                    if let Ok(mut g) = shared.lock() {
                        g.online = false;
                        g.mode = WorkMode::Idle;
                        g.label = "STANDALONE".into();
                        g.pending_approvals = 0;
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
