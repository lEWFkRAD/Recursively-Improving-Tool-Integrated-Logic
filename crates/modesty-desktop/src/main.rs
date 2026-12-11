use serde_json::{json, Value};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::net::TcpStream;
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tao::dpi::{LogicalPosition, LogicalSize};
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy};
use tao::window::{Icon, Window, WindowBuilder};
use wry::http::{header::CONTENT_TYPE, Response, StatusCode};
use wry::{NewWindowResponse, WebView, WebViewBuilder};

const BRIDGE_JS: &str = include_str!("bridge.js");
const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
const MAX_HTML_PREVIEW_BYTES: u64 = 5 * 1024 * 1024;
const WIDGET_FULL_W: f64 = 388.0;
const WIDGET_FULL_H: f64 = 532.0;
const WIDGET_COMPACT_W: f64 = 352.0;
const WIDGET_COMPACT_H: f64 = 122.0;
const WIDGET_EDGE_MARGIN: f64 = 22.0;

const ALLOWED_OPEN_EXTS: &[&str] = &[
    "txt", "md", "json", "csv", "pdf", "png", "jpg", "jpeg", "gif", "webp", "mp3", "wav", "mp4",
    "mov", "log", "yaml", "yml", "toml", "rs", "js", "ts", "py", "css", "swift", "c", "h", "cpp",
    "go", "sql", "xlsx", "docx", "pptx",
];

#[derive(Debug)]
enum UserEvent {
    Ipc { id: u64, cmd: String, args: Value },
    IpcReply { id: u64, ok: bool, payload: Value },
    OpenExternal(String),
}

struct AppConfig {
    widget_mode: bool,
    api_base: String,
    api_token: String,
    bind_addr: String,
    glass_window: bool,
    backend_child: Arc<Mutex<Option<Child>>>,
}

fn home_dir() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("."))
}

fn modesty_dir() -> PathBuf {
    home_dir().join(".modesty")
}

fn desktop_prefs_path() -> PathBuf {
    modesty_dir().join("desktop-prefs.json")
}

fn widget_prefs_path() -> PathBuf {
    modesty_dir().join("widget-prefs.json")
}

fn read_json_map(path: &Path) -> serde_json::Map<String, Value> {
    fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default()
}

fn write_json_map(path: &Path, map: &serde_json::Map<String, Value>) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    if let Ok(text) = serde_json::to_string_pretty(&Value::Object(map.clone())) {
        if fs::write(&tmp, format!("{text}\n")).is_ok() {
            let _ = fs::rename(&tmp, path);
        }
    }
}

fn patch_json_map(path: &Path, patch: &serde_json::Map<String, Value>) -> Value {
    let mut cur = read_json_map(path);
    for (k, v) in patch {
        cur.insert(k.clone(), v.clone());
    }
    write_json_map(path, &cur);
    Value::Object(cur)
}

fn load_widget_prefs() -> Value {
    let saved = read_json_map(&widget_prefs_path());
    json!({
        "theme": saved.get("theme").and_then(|v| v.as_str()).unwrap_or("rack"),
        "compact": saved.get("compact").and_then(|v| v.as_bool()).unwrap_or(false),
        "pinned": saved.get("pinned").and_then(|v| v.as_bool()).unwrap_or(true),
        "allWorkspaces": saved.get("allWorkspaces").and_then(|v| v.as_bool()).unwrap_or(true),
        "x": saved.get("x").and_then(|v| v.as_i64()),
        "y": saved.get("y").and_then(|v| v.as_i64()),
        "sessionId": saved.get("sessionId").and_then(|v| v.as_str()),
    })
}

fn normalize_ui_scale(raw: f64) -> f64 {
    if !raw.is_finite() || raw <= 0.0 {
        1.0
    } else {
        raw.clamp(0.8, 1.6)
    }
}

fn resolve_desktop_dir() -> PathBuf {
    if let Ok(env_dir) = std::env::var("MODESTY_DESKTOP_DIR") {
        let p = PathBuf::from(env_dir);
        if p.join("renderer/index.html").is_file() {
            return p;
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        for ancestor in exe.ancestors() {
            let cand = ancestor.join("desktop");
            if cand.join("renderer/index.html").is_file() {
                return cand;
            }
        }
    }
    let cwd_cand = PathBuf::from("desktop");
    if cwd_cand.join("renderer/index.html").is_file() {
        return cwd_cand;
    }
    let home_cand = home_dir().join("modesty/desktop");
    if home_cand.join("renderer/index.html").is_file() {
        return home_cand;
    }
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../desktop")
        .canonicalize()
        .unwrap_or_else(|_| PathBuf::from("desktop"))
}

fn find_sibling_binary(name: &str) -> Option<PathBuf> {
    let exe_name = if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_string()
    };
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let p = dir.join(&exe_name);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    let local = home_dir().join(".local/bin").join(&exe_name);
    if local.is_file() {
        return Some(local);
    }
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let p = dir.join(&exe_name);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

fn resolve_modesty_bin() -> Option<PathBuf> {
    if let Ok(b) = std::env::var("MODESTY_BIN") {
        let p = PathBuf::from(b);
        if p.is_file() {
            return Some(p);
        }
    }
    find_sibling_binary("modesty")
}

fn hostname_str() -> String {
    fs::read_to_string("/etc/hostname")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var("HOSTNAME").ok())
        .unwrap_or_default()
}

fn platform_targets() -> (&'static str, &'static str) {
    let os = if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "macos") {
        "macos"
    } else {
        "linux"
    };
    let arch = if cfg!(target_arch = "aarch64") {
        "aarch64"
    } else {
        "x86_64"
    };
    match (os, arch) {
        ("linux", "x86_64") => ("desktop-linux-x86_64", "server-linux-x86_64"),
        ("linux", "aarch64") => ("desktop-linux-aarch64", "server-linux-aarch64"),
        ("macos", "aarch64") => ("desktop-macos-aarch64", "server-macos-aarch64"),
        ("macos", "x86_64") => ("desktop-macos-x86_64", "server-macos-x86_64"),
        ("windows", "aarch64") => ("desktop-windows-aarch64", "server-windows-aarch64"),
        _ => ("desktop-windows-x86_64", "server-windows-x86_64"),
    }
}

fn parse_bind_addr(api_base: &str, fallback: &str) -> String {
    if let Ok(u) = url::Url::parse(api_base) {
        if let Some(host) = u.host_str() {
            let h = if host == "localhost" { "127.0.0.1" } else { host };
            let port = u
                .port_or_known_default()
                .unwrap_or(if u.scheme() == "https" { 443 } else { 80 });
            return format!("{h}:{port}");
        }
    }
    fallback.to_string()
}

fn is_loopback_url(raw: &str) -> bool {
    url::Url::parse(raw)
        .ok()
        .and_then(|u| {
            u.host_str()
                .map(|h| matches!(h, "127.0.0.1" | "localhost" | "::1" | "[::1]"))
        })
        .unwrap_or(false)
}

fn tcp_reachable(addr: &str) -> bool {
    addr.parse()
        .ok()
        .and_then(|sa| TcpStream::connect_timeout(&sa, Duration::from_millis(250)).ok())
        .is_some()
}

fn ensure_local_backend(api_base: &str, bind_addr: &str) -> Option<Child> {
    if !is_loopback_url(api_base) || tcp_reachable(bind_addr) {
        return None;
    }
    let bin = resolve_modesty_bin()?;
    let mut child = Command::new(bin)
        .args(["serve", "--bind", bind_addr])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .ok()?;
    for _ in 0..30 {
        if tcp_reachable(bind_addr) {
            return Some(child);
        }
        if let Ok(Some(_)) = child.try_wait() {
            return None;
        }
        std::thread::sleep(Duration::from_millis(75));
    }
    Some(child)
}

fn load_window_icon(desktop_dir: &Path) -> Option<Icon> {
    let path = desktop_dir.join("icon.png");
    let file = fs::File::open(path).ok()?;
    let mut decoder = png::Decoder::new(file);
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let mut buf = vec![0; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).ok()?;
    let bytes = &buf[..info.buffer_size()];
    let rgba = match info.color_type {
        png::ColorType::Rgba => bytes.to_vec(),
        png::ColorType::Rgb => bytes
            .chunks_exact(3)
            .flat_map(|c| [c[0], c[1], c[2], 255])
            .collect(),
        png::ColorType::GrayscaleAlpha => bytes
            .chunks_exact(2)
            .flat_map(|c| [c[0], c[0], c[0], c[1]])
            .collect(),
        png::ColorType::Grayscale => bytes
            .iter()
            .flat_map(|&g| [g, g, g, 255])
            .collect(),
        _ => return None,
    };
    Icon::from_rgba(rgba, info.width, info.height).ok()
}

fn mime_for_path(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("js" | "mjs") => "application/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        Some("json") => "application/json; charset=utf-8",
        _ => "application/octet-stream",
    }
}

fn serve_protocol_asset(desktop_dir: &Path, uri_path: &str) -> Response<Vec<u8>> {
    let raw = uri_path.trim_start_matches('/');
    let rel = if raw.is_empty() {
        "renderer/index.html"
    } else {
        raw
    };
    let mut clean = PathBuf::new();
    for comp in Path::new(rel).components() {
        match comp {
            Component::Normal(seg) => clean.push(seg),
            Component::CurDir => {}
            _ => {
                return Response::builder()
                    .status(StatusCode::FORBIDDEN)
                    .header(CONTENT_TYPE, "text/plain")
                    .body(b"Forbidden".to_vec())
                    .unwrap();
            }
        }
    }
    let full = desktop_dir.join(&clean);
    match (desktop_dir.canonicalize(), full.canonicalize()) {
        (Ok(root), Ok(target)) if target.starts_with(&root) && target.is_file() => {
            match fs::read(&target) {
                Ok(bytes) => Response::builder()
                    .status(StatusCode::OK)
                    .header(CONTENT_TYPE, mime_for_path(&target))
                    .body(bytes)
                    .unwrap(),
                Err(_) => Response::builder()
                    .status(StatusCode::INTERNAL_SERVER_ERROR)
                    .header(CONTENT_TYPE, "text/plain")
                    .body(b"Read error".to_vec())
                    .unwrap(),
            }
        }
        _ => Response::builder()
            .status(StatusCode::NOT_FOUND)
            .header(CONTENT_TYPE, "text/plain")
            .body(b"Not found".to_vec())
            .unwrap(),
    }
}

fn is_sensitive_home_path(resolved: &Path, home_real: &Path) -> bool {
    if !resolved.starts_with(home_real) {
        return false;
    }
    const BLOCKED: &[&str] = &[
        ".ssh",
        ".gnupg",
        ".aws",
        ".kube",
        ".netrc",
        ".modesty/master.key",
        ".modesty/vault.enc",
    ];
    BLOCKED.iter().any(|rel| resolved.starts_with(home_real.join(rel)))
}

fn expand_user_path(raw: &str) -> Option<PathBuf> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if s.to_ascii_lowercase().starts_with("file://") {
        return url::Url::parse(s).ok().and_then(|u| u.to_file_path().ok());
    }
    if s == "~" {
        return Some(home_dir());
    }
    if let Some(rest) = s.strip_prefix("~/") {
        return Some(home_dir().join(rest));
    }
    Some(PathBuf::from(s))
}

fn open_with_system(target: &str) -> bool {
    #[cfg(target_os = "linux")]
    let cmd = ("xdg-open", vec![target]);
    #[cfg(target_os = "macos")]
    let cmd = ("open", vec![target]);
    #[cfg(target_os = "windows")]
    let cmd = ("cmd", vec!["/C", "start", "", target]);
    Command::new(cmd.0)
        .args(cmd.1)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .is_ok()
}

fn handle_read_html_file(raw_path: &str) -> Value {
    let Some(p) = expand_user_path(raw_path) else {
        return json!({ "ok": false, "error": "Empty or malformed path" });
    };
    let Ok(resolved) = p.canonicalize() else {
        return json!({ "ok": false, "error": "File not found" });
    };
    let home_real = home_dir().canonicalize().unwrap_or_else(|_| home_dir());
    let tmp_real = std::env::temp_dir()
        .canonicalize()
        .unwrap_or_else(|_| std::env::temp_dir());
    if !resolved.starts_with(&home_real) && !resolved.starts_with(&tmp_real) {
        return json!({ "ok": false, "error": "Path outside home or temp directory" });
    }
    if is_sensitive_home_path(&resolved, &home_real) {
        return json!({ "ok": false, "error": "Path is inside a protected credential directory" });
    }
    let ext = resolved
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    if !matches!(ext.as_str(), "html" | "htm" | "svg") {
        return json!({ "ok": false, "error": format!("Unsupported preview extension: .{ext}") });
    }
    let Ok(meta) = fs::metadata(&resolved) else {
        return json!({ "ok": false, "error": "Cannot stat file" });
    };
    if !meta.is_file() {
        return json!({ "ok": false, "error": "Target is not a regular file" });
    }
    if meta.len() > MAX_HTML_PREVIEW_BYTES {
        return json!({ "ok": false, "error": "File exceeds 5 MB preview limit" });
    }
    match fs::read_to_string(&resolved) {
        Ok(content) => json!({ "ok": true, "path": resolved.to_string_lossy(), "content": content }),
        Err(e) => json!({ "ok": false, "error": e.to_string() }),
    }
}

fn handle_open_path(raw: &str) -> bool {
    let s = raw.trim();
    if s.is_empty() {
        return false;
    }
    if let Ok(u) = url::Url::parse(s) {
        if matches!(u.scheme(), "http" | "https") {
            return open_with_system(u.as_str());
        }
    }
    let Some(p) = expand_user_path(s) else {
        return false;
    };
    let Ok(resolved) = p.canonicalize() else {
        return false;
    };
    let home_real = home_dir().canonicalize().unwrap_or_else(|_| home_dir());
    if !resolved.starts_with(&home_real) || is_sensitive_home_path(&resolved, &home_real) {
        return false;
    }
    if resolved.is_file() {
        let ext = resolved
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        if !ALLOWED_OPEN_EXTS.contains(&ext.as_str()) {
            if let Some(parent) = resolved.parent() {
                return open_with_system(&parent.to_string_lossy());
            }
            return false;
        }
    }
    open_with_system(&resolved.to_string_lossy())
}

fn append_log_line(file_name: &str, src: &str, msg: &str, detail: &str) {
    let dir = modesty_dir();
    let _ = fs::create_dir_all(&dir);
    if let Ok(mut f) = OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join(file_name))
    {
        let _ = writeln!(f, "[{src}] {msg} {detail}");
    }
}

fn snap_widget(window: &Window, corner: &str) -> Option<(i32, i32)> {
    let monitor = window.current_monitor().or_else(|| window.primary_monitor())?;
    let scale = monitor.scale_factor();
    let m_pos = monitor.position().to_logical::<f64>(scale);
    let m_sz = monitor.size().to_logical::<f64>(scale);
    let w_sz = window.outer_size().to_logical::<f64>(scale);
    let (x, y) = match corner {
        "top-left" => (m_pos.x + WIDGET_EDGE_MARGIN, m_pos.y + WIDGET_EDGE_MARGIN),
        "top-right" => (
            m_pos.x + m_sz.width - w_sz.width - WIDGET_EDGE_MARGIN,
            m_pos.y + WIDGET_EDGE_MARGIN,
        ),
        "bottom-left" => (
            m_pos.x + WIDGET_EDGE_MARGIN,
            m_pos.y + m_sz.height - w_sz.height - WIDGET_EDGE_MARGIN,
        ),
        _ => (
            m_pos.x + m_sz.width - w_sz.width - WIDGET_EDGE_MARGIN,
            m_pos.y + m_sz.height - w_sz.height - WIDGET_EDGE_MARGIN,
        ),
    };
    window.set_outer_position(LogicalPosition::new(x, y));
    Some((x.round() as i32, y.round() as i32))
}

fn send_ipc_reply(webview: &WebView, id: u64, ok: bool, payload: &Value) {
    let json_payload = serde_json::to_string(payload).unwrap_or_else(|_| "null".into());
    let js = format!("window.__modestyIpcResolve({id},{ok},{json_payload});");
    let _ = webview.evaluate_script(&js);
}

fn handle_ipc(
    cfg: &AppConfig,
    window: &Window,
    webview: &WebView,
    proxy: &EventLoopProxy<UserEvent>,
    control_flow: &mut ControlFlow,
    id: u64,
    cmd: &str,
    args: Value,
) {
    match cmd {
        "desktop:get-config" => {
            let prefs = read_json_map(&desktop_prefs_path());
            let ui_scale = normalize_ui_scale(
                prefs.get("uiScale").and_then(|v| v.as_f64()).unwrap_or(1.0),
            );
            let glass_saved = prefs
                .get("glassWindow")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let (desktop_plat, server_plat) = platform_targets();
            send_ipc_reply(
                webview,
                id,
                true,
                &json!({
                    "apiBase": cfg.api_base,
                    "apiToken": cfg.api_token,
                    "bindAddr": cfg.bind_addr,
                    "homeDir": home_dir().to_string_lossy(),
                    "clientOrigin": hostname_str(),
                    "glassWindow": cfg.glass_window,
                    "glassWindowSaved": glass_saved,
                    "uiScale": ui_scale,
                    "appVersion": APP_VERSION,
                    "desktopPlatform": desktop_plat,
                    "serverPlatform": server_plat,
                }),
            );
        }
        "desktop:read-html-file" => {
            let p = args.get("path").and_then(|v| v.as_str()).unwrap_or("");
            send_ipc_reply(webview, id, true, &handle_read_html_file(p));
        }
        "desktop:open-path" => {
            let p = args.get("path").and_then(|v| v.as_str()).unwrap_or("");
            send_ipc_reply(webview, id, true, &Value::Bool(handle_open_path(p)));
        }
        "desktop:set-glass-window" => {
            let enabled = args.get("enabled").and_then(|v| v.as_bool()).unwrap_or(false);
            let mut patch = serde_json::Map::new();
            patch.insert("glassWindow".into(), Value::Bool(enabled));
            patch_json_map(&desktop_prefs_path(), &patch);
            send_ipc_reply(
                webview,
                id,
                true,
                &json!({
                    "ok": true,
                    "glassWindowSaved": enabled,
                    "needsRelaunch": enabled != cfg.glass_window,
                }),
            );
        }
        "desktop:set-ui-scale" => {
            let scale = normalize_ui_scale(
                args.get("scale").and_then(|v| v.as_f64()).unwrap_or(1.0),
            );
            let _ = webview.zoom(scale);
            let mut patch = serde_json::Map::new();
            patch.insert("uiScale".into(), json!(scale));
            patch_json_map(&desktop_prefs_path(), &patch);
            send_ipc_reply(webview, id, true, &json!({ "ok": true, "uiScale": scale }));
        }
        "desktop:launch-hologram" => {
            let res = if let Some(bin) = find_sibling_binary("modesty-hologram") {
                match Command::new(bin)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                {
                    Ok(_) => json!({ "ok": true, "backend": "rust" }),
                    Err(e) => json!({ "ok": false, "error": e.to_string() }),
                }
            } else {
                json!({ "ok": false, "error": "modesty-hologram binary not found" })
            };
            send_ipc_reply(webview, id, true, &res);
        }
        "desktop:launch-widget" => {
            let ok = std::env::current_exe()
                .ok()
                .and_then(|exe| Command::new(exe).arg("--widget").spawn().ok())
                .is_some();
            send_ipc_reply(webview, id, true, &json!({ "ok": ok }));
        }
        "desktop:relaunch" => {
            if let Ok(exe) = std::env::current_exe() {
                let mut cmd = Command::new(exe);
                if cfg.widget_mode {
                    cmd.arg("--widget");
                }
                let _ = cmd.spawn();
            }
            send_ipc_reply(webview, id, true, &Value::Bool(true));
            *control_flow = ControlFlow::Exit;
        }
        "desktop:install-update" => {
            let kind = args
                .get("kind")
                .and_then(|v| v.as_str())
                .unwrap_or("desktop")
                .to_ascii_lowercase();
            let channel = args
                .get("channel")
                .and_then(|v| v.as_str())
                .unwrap_or("stable")
                .to_string();
            let install_url = args
                .get("installUrl")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            if kind == "server" {
                if let Some(bin) = resolve_modesty_bin() {
                    let api_base = cfg.api_base.clone();
                    let api_token = cfg.api_token.clone();
                    let proxy_bg = proxy.clone();
                    std::thread::spawn(move || {
                        let mut c = Command::new(&bin);
                        c.args([
                            "update",
                            "install",
                            "--url",
                            &api_base,
                            "--channel",
                            &channel,
                            "--dest",
                            &bin.to_string_lossy(),
                        ]);
                        if !api_token.is_empty() {
                            c.env("MODESTY_GATEWAY_TOKEN", &api_token);
                        }
                        let payload = match c.output() {
                            Ok(out) if out.status.success() => json!({
                                "ok": true,
                                "verified": true,
                                "needsRelaunch": true,
                                "action": "server-installed",
                                "message": String::from_utf8_lossy(&out.stdout).trim().to_string(),
                            }),
                            Ok(out) => json!({
                                "ok": false,
                                "error": String::from_utf8_lossy(&out.stderr).trim().to_string(),
                            }),
                            Err(e) => json!({ "ok": false, "error": e.to_string() }),
                        };
                        let _ = proxy_bg.send_event(UserEvent::IpcReply {
                            id,
                            ok: true,
                            payload,
                        });
                    });
                    return;
                }
            }
            if !install_url.is_empty() && handle_open_path(&install_url) {
                send_ipc_reply(
                    webview,
                    id,
                    true,
                    &json!({ "ok": true, "action": "opened-url", "message": "Opened update link in your browser." }),
                );
            } else {
                send_ipc_reply(
                    webview,
                    id,
                    true,
                    &json!({ "ok": false, "error": "No update installer URL available" }),
                );
            }
        }
        "desktop:log-error" | "widget:log-error" => {
            let file = if cmd.starts_with("widget") {
                "widget.log"
            } else {
                "desktop.log"
            };
            let src = args.get("source").and_then(|v| v.as_str()).unwrap_or("ui");
            let msg = args.get("message").and_then(|v| v.as_str()).unwrap_or("");
            let detail = args.get("detail").and_then(|v| v.as_str()).unwrap_or("");
            append_log_line(file, src, msg, detail);
            send_ipc_reply(webview, id, true, &Value::Bool(true));
        }
        "window:minimize" => {
            window.set_minimized(true);
            send_ipc_reply(webview, id, true, &Value::Bool(true));
        }
        "window:maximize" => {
            window.set_maximized(!window.is_maximized());
            send_ipc_reply(webview, id, true, &Value::Bool(true));
        }
        "window:close" => {
            send_ipc_reply(webview, id, true, &Value::Bool(true));
            *control_flow = ControlFlow::Exit;
        }
        "window:set-always-on-top" => {
            let on = args.get("enabled").and_then(|v| v.as_bool()).unwrap_or(false);
            window.set_always_on_top(on);
            send_ipc_reply(webview, id, true, &Value::Bool(true));
        }
        "window:set-size" => {
            if let (Some(w), Some(h)) = (
                args.get("width").and_then(|v| v.as_f64()),
                args.get("height").and_then(|v| v.as_f64()),
            ) {
                if w > 100.0 && h > 80.0 {
                    window.set_inner_size(LogicalSize::new(w, h));
                }
            }
            send_ipc_reply(webview, id, true, &Value::Bool(true));
        }
        "widget:get-config" => {
            send_ipc_reply(
                webview,
                id,
                true,
                &json!({
                    "apiBase": cfg.api_base,
                    "apiToken": cfg.api_token,
                    "clientOrigin": hostname_str(),
                    "shortcut": std::env::var("MODESTY_WIDGET_SHORTCUT").unwrap_or_else(|_| "CommandOrControl+Shift+M".into()),
                    "platform": std::env::consts::OS,
                    "prefs": load_widget_prefs(),
                }),
            );
        }
        "widget:set-prefs" => {
            let mut clean = serde_json::Map::new();
            if let Some(obj) = args.as_object() {
                for key in ["theme", "compact", "pinned", "allWorkspaces", "sessionId"] {
                    if let Some(val) = obj.get(key) {
                        clean.insert(key.into(), val.clone());
                    }
                }
            }
            patch_json_map(&widget_prefs_path(), &clean);
            let next = load_widget_prefs();
            if let Some(compact) = clean.get("compact").and_then(|v| v.as_bool()) {
                let (w, h) = if compact {
                    (WIDGET_COMPACT_W, WIDGET_COMPACT_H)
                } else {
                    (WIDGET_FULL_W, WIDGET_FULL_H)
                };
                window.set_inner_size(LogicalSize::new(w, h));
            }
            if let Some(pinned) = next.get("pinned").and_then(|v| v.as_bool()) {
                window.set_always_on_top(pinned);
            }
            send_ipc_reply(webview, id, true, &next);
        }
        "widget:hide" => {
            window.set_minimized(true);
            send_ipc_reply(webview, id, true, &Value::Bool(true));
        }
        "widget:snap" => {
            let corner = args
                .get("corner")
                .and_then(|v| v.as_str())
                .unwrap_or("bottom-right");
            if let Some((x, y)) = snap_widget(window, corner) {
                let mut patch = serde_json::Map::new();
                patch.insert("x".into(), json!(x));
                patch.insert("y".into(), json!(y));
                patch_json_map(&widget_prefs_path(), &patch);
            }
            send_ipc_reply(webview, id, true, &load_widget_prefs());
        }
        "widget:open-full-app" => {
            let ok = std::env::current_exe()
                .ok()
                .and_then(|exe| Command::new(exe).spawn().ok())
                .is_some();
            send_ipc_reply(webview, id, true, &Value::Bool(ok));
        }
        "widget:quit" => {
            send_ipc_reply(webview, id, true, &Value::Bool(true));
            *control_flow = ControlFlow::Exit;
        }
        _ => send_ipc_reply(
            webview,
            id,
            false,
            &Value::String(format!("Unknown IPC command: {cmd}")),
        ),
    }
}

fn main() -> wry::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("modesty-desktop {APP_VERSION} (Native Rust WebView Shell)\nUsage: modesty-desktop [--widget] [--version] [--help]");
        return Ok(());
    }
    if args.iter().any(|a| a == "-V" || a == "--version") {
        println!("modesty-desktop {APP_VERSION}");
        return Ok(());
    }
    let widget_mode = args.iter().any(|a| a == "--widget");

    #[cfg(target_os = "linux")]
    {
        // Bypass ibus-gtk3 <-> WebKitGTK 2.52 <-> wry preedit keyboard lockups on X11/Wayland.
        if std::env::var_os("MODESTY_KEEP_IM_MODULE").is_none()
            && std::env::var_os("GTK_IM_MODULE").is_none()
        {
            std::env::set_var("GTK_IM_MODULE", "gtk-im-context-simple");
        }
        // Avoid NVIDIA WebKitGTK DMABUF repaint/input stalls on Linux.
        if std::env::var_os("WEBKIT_DISABLE_DMABUF_RENDERER").is_none() {
            std::env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
        }
    }

    let desktop_dir = resolve_desktop_dir();
    let saved = read_json_map(&desktop_prefs_path());

    let bind_env = std::env::var("MODESTY_BIND").unwrap_or_else(|_| "127.0.0.1:8790".into());
    let api_base = std::env::var("MODESTY_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            saved
                .get("gatewayUrl")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
        })
        .unwrap_or_else(|| format!("http://{bind_env}"))
        .trim_end_matches('/')
        .to_string();

    let api_token = std::env::var("MODESTY_TOKEN")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            saved
                .get("gatewayToken")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
        })
        .or_else(|| {
            ["gateway_token", "gateway.token"].into_iter().find_map(|f| {
                fs::read_to_string(modesty_dir().join(f))
                    .ok()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            })
        })
        .unwrap_or_default();

    let bind_addr = parse_bind_addr(&api_base, &bind_env);
    let glass_window = std::env::var("MODESTY_GLASS_WINDOW").as_deref() == Ok("1")
        || saved
            .get("glassWindow")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
    let initial_scale = normalize_ui_scale(
        saved
            .get("uiScale")
            .and_then(|v| v.as_f64())
            .unwrap_or(1.0),
    );

    let backend_child = Arc::new(Mutex::new(if widget_mode {
        None
    } else {
        ensure_local_backend(&api_base, &bind_addr)
    }));

    let cfg = AppConfig {
        widget_mode,
        api_base,
        api_token,
        bind_addr,
        glass_window,
        backend_child: backend_child.clone(),
    };

    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();

    let mut wb = WindowBuilder::new().with_window_icon(load_window_icon(&desktop_dir));
    wb = if widget_mode {
        let wp = load_widget_prefs();
        let compact = wp.get("compact").and_then(|v| v.as_bool()).unwrap_or(false);
        let pinned = wp.get("pinned").and_then(|v| v.as_bool()).unwrap_or(true);
        let (w, h) = if compact {
            (WIDGET_COMPACT_W, WIDGET_COMPACT_H)
        } else {
            (WIDGET_FULL_W, WIDGET_FULL_H)
        };
        wb.with_title("Modesty Widget")
            .with_inner_size(LogicalSize::new(w, h))
            .with_min_inner_size(LogicalSize::new(WIDGET_COMPACT_W, WIDGET_COMPACT_H))
            .with_decorations(false)
            .with_transparent(true)
            .with_resizable(false)
            .with_always_on_top(pinned)
    } else {
        wb.with_title("Modesty")
            .with_inner_size(LogicalSize::new(1340.0, 860.0))
            .with_min_inner_size(LogicalSize::new(920.0, 620.0))
            .with_transparent(glass_window)
    };
    let window = wb.build(&event_loop).expect("failed to create window");

    if widget_mode {
        let wp = load_widget_prefs();
        if let (Some(x), Some(y)) = (
            wp.get("x").and_then(|v| v.as_i64()),
            wp.get("y").and_then(|v| v.as_i64()),
        ) {
            window.set_outer_position(LogicalPosition::new(x as f64, y as f64));
        } else {
            let _ = snap_widget(&window, "bottom-right");
        }
    }

    let proto_dir = desktop_dir.clone();
    let ipc_proxy = proxy.clone();
    let ext_proxy = proxy.clone();
    let start_url = if widget_mode {
        "modesty://localhost/widget/widget.html"
    } else {
        "modesty://localhost/renderer/index.html"
    };

    let builder = WebViewBuilder::new()
        .with_user_agent(format!("ModestyDesktop/{APP_VERSION}"))
        .with_transparent(widget_mode || glass_window)
        .with_clipboard(true)
        .with_focused(true)
        .with_initialization_script(BRIDGE_JS)
        .with_custom_protocol("modesty".into(), move |_id, req| {
            serve_protocol_asset(&proto_dir, req.uri().path()).map(Into::into)
        })
        .with_ipc_handler(move |req| {
            if let Ok(v) = serde_json::from_str::<Value>(req.body()) {
                if let (Some(id), Some(cmd)) = (
                    v.get("id").and_then(|x| x.as_u64()),
                    v.get("cmd").and_then(|x| x.as_str()),
                ) {
                    let args = v.get("args").cloned().unwrap_or(Value::Null);
                    let _ = ipc_proxy.send_event(UserEvent::Ipc {
                        id,
                        cmd: cmd.to_string(),
                        args,
                    });
                }
            }
        })
        .with_navigation_handler(|url| {
            url.starts_with("modesty://localhost/") || url == "about:blank"
        })
        .with_new_window_req_handler(move |url, _| {
            let _ = ext_proxy.send_event(UserEvent::OpenExternal(url));
            NewWindowResponse::Deny
        })
        .with_url(start_url);

    #[cfg(any(target_os = "windows", target_os = "macos"))]
    let webview = builder.build(&window)?;
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let webview = {
        use tao::platform::unix::WindowExtUnix;
        use wry::WebViewBuilderExtUnix;
        let vbox = window.default_vbox().expect("GTK default vbox missing");
        builder.build_gtk(vbox)?
    };

    if !widget_mode && (initial_scale - 1.0).abs() > 0.001 {
        let _ = webview.zoom(initial_scale);
    }

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        match event {
            Event::UserEvent(UserEvent::Ipc { id, cmd, args }) => {
                handle_ipc(&cfg, &window, &webview, &proxy, control_flow, id, &cmd, args);
            }
            Event::UserEvent(UserEvent::IpcReply { id, ok, payload }) => {
                send_ipc_reply(&webview, id, ok, &payload);
            }
            Event::UserEvent(UserEvent::OpenExternal(url)) => {
                let _ = handle_open_path(&url);
            }
            Event::WindowEvent {
                event: WindowEvent::Focused(true),
                ..
            } => {
                let _ = webview.focus();
            }
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                *control_flow = ControlFlow::Exit;
            }
            Event::LoopDestroyed => {
                if let Ok(mut guard) = cfg.backend_child.lock() {
                    if let Some(mut child) = guard.take() {
                        let _ = child.kill();
                        let _ = child.wait();
                    }
                }
            }
            _ => {}
        }
    });
}
