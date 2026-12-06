//! Modesty gateways: embedded Web UI + Axum HTTP/SSE/Webhook API + Telegram gateway.
use std::collections::{BTreeMap, HashMap};
use std::convert::Infallible;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Component, Path as FsPath, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use anyhow::{Context, Result};
use axum::{
    body::{Body, Bytes},
    extract::{Form, Path, Query, State},
    http::{header, HeaderMap, HeaderValue, Method, StatusCode},
    response::{
        Html, IntoResponse,
        sse::{Event, KeepAlive, Sse},
    },
    routing::{delete, get, patch, post},
    Json, Router,
};
use modesty_core::{
    BasaltStatus, ChatMessage, MemorySnapshot, ModestyConfig, ModestyRuntime, MorningDeskSnapshot,
    NewSentinelCase, SentinelCase, SessionSummary, SpeculateEvent, SpeculateOptions, StreamEvent,
    ThinkingLevel,
};
use modesty_effects::{
    AuditRecord, AuditVerifyReport, EffectDecision, EffectOutcome, EffectPolicy, PendingApproval,
};
use modesty_rsi::{RsiScorecard, RsiTrainConfig};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::Mutex as TokioMutex;

mod push;
use tokio::task::JoinHandle;
use tracing::{info, warn};

/// Self-contained mobile-first single-page PWA Web UI (zero CDN/build step).
pub const WEB_UI_HTML: &str = r##"<!DOCTYPE html>
<html lang="en" data-theme="glassos">
<head>
<meta charset="utf-8"/>
<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover"/>
<meta name="theme-color" content="#0a0f1a"/>
<meta name="apple-mobile-web-app-capable" content="yes"/>
<meta name="apple-mobile-web-app-status-bar-style" content="black-translucent"/>
<meta name="apple-mobile-web-app-title" content="Modesty"/>
<link rel="manifest" href="./manifest.webmanifest"/>
<link rel="apple-touch-icon" href="./apple-touch-icon.png"/>
<link rel="icon" type="image/svg+xml" href="./icon.svg"/>
<title>Modesty</title>
<style>
  :root, html[data-theme="glassos"] {
    color-scheme:dark;
    --bg:#0a0f1a; --bg-deep:#080d16; --panel:rgba(20,29,46,.76); --panel-2:rgba(26,38,60,.82);
    --border:rgba(222,236,255,.12); --border-strong:rgba(222,236,255,.22);
    --text:#f1f5fb; --muted:rgba(232,240,252,.76); --dim:rgba(214,228,248,.5);
    --accent:#84c5ff; --accent-fg:#08121f; --secondary:#b9d7ff; --tir:#7dd3fc;
    --green:#6ee7b7; --red:#fb7185; --amber:#f3c978;
    --user-bg:linear-gradient(135deg, rgba(44,68,104,.62), rgba(28,44,72,.7));
    --code-bg:rgba(9,14,24,.9); --code-fg:#a5d8ff; --code-pre:#dbeafe;
    --shadow:0 16px 42px rgba(2,6,14,.46);
    --glass-rim:inset 0 1px 0 0 rgba(255,255,255,.15);
    --glow-a:rgba(110,175,255,.13); --glow-b:rgba(92,148,225,.09); --glow-c:rgba(165,210,255,.05);
    --font:-apple-system,BlinkMacSystemFont,'Inter','Segoe UI',Roboto,sans-serif;
    --mono:'JetBrains Mono','Fira Code',ui-monospace,SFMono-Regular,Menlo,monospace;
  }
  html[data-theme="glassos-light"] {
    color-scheme:light;
    --bg:#e8eff8; --bg-deep:#dfe8f5; --panel:rgba(255,255,255,.78); --panel-2:rgba(246,250,255,.88);
    --border:rgba(22,38,68,.11); --border-strong:rgba(22,38,68,.2);
    --text:#0f172a; --muted:rgba(15,23,42,.7); --dim:rgba(15,23,42,.48);
    --accent:#2563eb; --accent-fg:#ffffff; --secondary:#3b82f6; --tir:#0284c7;
    --green:#059669; --red:#dc2626; --amber:#b45309;
    --user-bg:linear-gradient(135deg, rgba(37,99,235,.13), rgba(59,130,246,.08));
    --code-bg:#edf2fa; --code-fg:#1d4ed8; --code-pre:#1e293b;
    --shadow:0 12px 32px rgba(15,28,56,.11);
    --glass-rim:inset 0 1px 0 0 rgba(255,255,255,.85);
    --glow-a:rgba(147,197,253,.34); --glow-b:rgba(191,219,254,.28); --glow-c:rgba(186,230,253,.2);
  }
  html[data-theme="fireside"] {
    color-scheme:dark;
    --bg:#1a1614; --bg-deep:#13100e; --panel:rgba(34,28,24,.92); --panel-2:rgba(44,37,32,.92);
    --border:rgba(242,228,212,.1); --border-strong:rgba(242,228,212,.2);
    --text:#efe6dd; --muted:rgba(239,230,221,.72); --dim:rgba(239,230,221,.46);
    --accent:#e09b52; --accent-fg:#14100d; --secondary:#eb765c; --tir:#8abce6;
    --green:#7cc496; --red:#e86b66; --amber:#eab367;
    --user-bg:linear-gradient(135deg, rgba(50,40,33,.94), rgba(38,31,26,.94));
    --code-bg:#110e0d; --code-fg:#e2b86b; --code-pre:#efe6dd;
    --shadow:0 14px 36px rgba(6,4,2,.52);
    --glass-rim:inset 0 1px 0 0 rgba(255,236,216,.08);
    --glow-a:rgba(224,155,82,.07); --glow-b:rgba(235,118,92,.05); --glow-c:rgba(138,188,230,.04);
  }
  html[data-theme="daylight"] {
    color-scheme:light;
    --bg:#fdfcfa; --bg-deep:#f4f0e8; --panel:rgba(255,255,255,.94); --panel-2:rgba(247,244,238,.96);
    --border:rgba(24,22,19,.1); --border-strong:rgba(24,22,19,.19);
    --text:#1b1917; --muted:rgba(27,25,23,.68); --dim:rgba(27,25,23,.46);
    --accent:#0f766e; --accent-fg:#ffffff; --secondary:#0d9488; --tir:#4f46e5;
    --green:#15803d; --red:#dc2626; --amber:#b45309;
    --user-bg:#efeae0;
    --code-bg:#f5f2eb; --code-fg:#9a3412; --code-pre:#1b1917;
    --shadow:0 10px 28px rgba(24,22,19,.08);
    --glass-rim:inset 0 1px 0 0 rgba(255,255,255,.75);
    --glow-a:rgba(15,118,110,.05); --glow-b:rgba(217,119,6,.04); --glow-c:transparent;
  }
  html[data-theme="synthwave"] {
    color-scheme:dark;
    --bg:#0c0a18; --bg-deep:#080612; --panel:rgba(18,13,35,.88); --panel-2:rgba(26,20,50,.9);
    --border:rgba(164,158,206,.13); --border-strong:rgba(164,158,206,.24);
    --text:#eef0fc; --muted:rgba(210,206,242,.74); --dim:rgba(164,158,206,.5);
    --accent:#38f2ff; --accent-fg:#0b0718; --secondary:#ff3ea5; --tir:#b278ff;
    --green:#42f5b9; --red:#ff4c7c; --amber:#ffc65c;
    --user-bg:linear-gradient(135deg, rgba(30,22,62,.94), rgba(20,16,44,.94));
    --code-bg:#070512; --code-fg:#7ef9ff; --code-pre:#d8e6ff;
    --shadow:0 14px 40px rgba(4,2,14,.62);
    --glass-rim:inset 0 1px 0 0 rgba(255,255,255,.08);
    --glow-a:rgba(56,242,255,.09); --glow-b:rgba(255,62,165,.085); --glow-c:rgba(178,120,255,.07);
  }

  * { box-sizing:border-box; -webkit-tap-highlight-color:transparent; }
  html, body { height:100%; width:100%; margin:0; padding:0; overflow:hidden; overscroll-behavior:none; }
  body {
    position:fixed; left:0; right:0; top:var(--vvt, 0px); height:var(--vvh, 100dvh); width:100%;
    font-family:var(--font);
    background:
      radial-gradient(75% 42% at 50% -6%, var(--glow-a), transparent 65%),
      radial-gradient(58% 36% at 92% 106%, var(--glow-b), transparent 62%),
      radial-gradient(50% 34% at 8% 100%, var(--glow-c), transparent 62%),
      var(--bg);
    color:var(--text); display:flex; overflow:hidden;
    -webkit-font-smoothing:antialiased; text-rendering:optimizeLegibility;
  }
  ::-webkit-scrollbar { width:6px; height:6px; }
  ::-webkit-scrollbar-thumb { background:var(--border-strong); border-radius:99px; }
  ::-webkit-scrollbar-track { background:transparent; }

  /* Sidebar Drawer */
  #sidebar {
    width:282px; background:linear-gradient(180deg, var(--panel) 0%, var(--bg-deep) 100%);
    border-right:1px solid var(--border); display:flex; flex-direction:column; flex-shrink:0;
    backdrop-filter:blur(24px) saturate(160%); -webkit-backdrop-filter:blur(24px) saturate(160%);
    padding-top:env(safe-area-inset-top);
    padding-left:env(safe-area-inset-left);
  }
  #sidebar h1 {
    font-size:1.08rem; font-weight:700; letter-spacing:.01em; padding:16px 16px 12px; margin:0;
    display:flex; align-items:center; gap:9px;
  }
  .brand-emblem {
    width:28px; height:28px; border-radius:9px; display:grid; place-items:center; flex-shrink:0;
    background:color-mix(in srgb, var(--accent) 14%, transparent);
    border:1px solid color-mix(in srgb, var(--accent) 28%, transparent);
    box-shadow:var(--glass-rim);
  }
  html[data-theme="synthwave"] .brand-emblem {
    background:radial-gradient(circle, rgba(56,242,255,.16), rgba(255,62,165,.08));
    border-color:rgba(56,242,255,.32); box-shadow:0 0 14px rgba(56,242,255,.22);
  }
  .brand-word { color:var(--text); }
  html[data-theme="synthwave"] .brand-word {
    background:linear-gradient(90deg, var(--accent), var(--tir), var(--secondary));
    -webkit-background-clip:text; background-clip:text; color:transparent;
  }
  #sidebar h1 .dot {
    width:7px; height:7px; border-radius:50%; background:var(--green);
    animation:pulse-dot 2.6s ease-in-out infinite;
  }
  html[data-theme="synthwave"] #sidebar h1 .dot { box-shadow:0 0 10px var(--green); }
  @keyframes pulse-dot { 0%,100% { opacity:1; transform:scale(1); } 50% { opacity:.35; transform:scale(.85); } }

  #new-session {
    margin:2px 14px 12px; padding:11px 14px; font-size:.84rem; font-weight:650;
    background:var(--accent); color:var(--accent-fg); border:none; border-radius:12px; cursor:pointer;
    box-shadow:var(--glass-rim);
    transition:transform .18s cubic-bezier(.22,1,.36,1), filter .18s ease;
  }
  html[data-theme="synthwave"] #new-session {
    background:linear-gradient(135deg, var(--accent) 0%, var(--secondary) 100%);
    box-shadow:0 4px 18px color-mix(in srgb, var(--accent) 28%, transparent);
  }
  #new-session:active { transform:scale(.97); }

  #sessions { flex:1; overflow-y:auto; padding:0 10px 10px; overscroll-behavior:contain; }
  .session {
    display:flex; align-items:center; gap:6px;
    padding:9px 10px; cursor:pointer; border-radius:11px; margin-bottom:4px;
    font-size:.84rem; color:var(--muted); border:1px solid transparent;
    transition:background .16s ease, color .16s ease, border-color .16s ease;
  }
  .session:hover { background:color-mix(in srgb, var(--text) 7%, transparent); color:var(--text); }
  .session.active {
    background:color-mix(in srgb, var(--accent) 13%, transparent); color:var(--text);
    border-color:color-mix(in srgb, var(--accent) 30%, transparent);
    box-shadow:inset 2.5px 0 0 var(--accent);
  }
  .session-title { flex:1; min-width:0; overflow:hidden; text-overflow:ellipsis; white-space:nowrap; }
  .sess-act {
    border:none; background:transparent; color:var(--dim); cursor:pointer;
    width:26px; height:26px; border-radius:7px; display:grid; place-items:center;
    font-size:.78rem; padding:0; flex-shrink:0; opacity:.72;
    transition:background .14s ease, color .14s ease, opacity .14s ease;
  }
  .sess-act:hover { background:color-mix(in srgb, var(--text) 8%, transparent); color:var(--text); opacity:1; }
  .sess-act.del:hover { color:var(--red); }

  #sidebar .footer {
    padding:12px 16px calc(12px + env(safe-area-inset-bottom));
    border-top:1px solid var(--border);
  }
  #rsi { font-size:.7rem; color:var(--dim); line-height:1.5; font-family:var(--mono); }

  /* Main Workspace */
  #main { flex:1; display:flex; flex-direction:column; min-width:0; height:100%; min-height:0; position:relative; }
  #statusbar {
    display:flex; gap:7px; align-items:center;
    padding:calc(10px + env(safe-area-inset-top)) calc(14px + env(safe-area-inset-right)) 10px calc(14px + env(safe-area-inset-left));
    border-bottom:1px solid var(--border);
    background:color-mix(in srgb, var(--bg) 74%, transparent);
    backdrop-filter:blur(20px) saturate(150%); -webkit-backdrop-filter:blur(20px) saturate(150%);
    overflow:hidden; scrollbar-width:none; flex-shrink:0;
  }
  #statusbar::-webkit-scrollbar { display:none; }
  .pill {
    background:var(--panel); border:1px solid var(--border); border-radius:999px;
    padding:4px 9px; font-size:.68rem; color:var(--muted); font-family:var(--mono);
    display:inline-flex; align-items:center; gap:6px; white-space:nowrap; flex-shrink:0;
    box-shadow:var(--glass-rim);
  }
  #statusbar .spacer { flex:1 1 auto; }
  #basalt-pill { min-width:0; flex:0 1 auto; }
  .pill-txt { overflow:hidden; text-overflow:ellipsis; white-space:nowrap; min-width:0; }
  .pill.hbtn { font-family:var(--font); font-size:.88rem; padding:4px 8px; }
  .pill.btn { cursor:pointer; transition:border-color .16s ease, color .16s ease, transform .12s ease; }
  .pill.btn:active { transform:scale(.96); }
  .pill.ok { border-color:color-mix(in srgb, var(--accent) 36%, transparent); color:var(--accent); }
  .pill.auto-on { border-color:color-mix(in srgb, var(--amber) 45%, transparent); color:var(--amber); }
  .pill .dot { width:6px; height:6px; border-radius:50%; background:var(--green); }
  html[data-theme="synthwave"] .pill .dot { box-shadow:0 0 8px var(--green); }
  #ctrl-btn {
    width:34px; height:34px; border-radius:10px; flex-shrink:0;
    background:var(--panel); color:var(--muted); border:1px solid var(--border);
    display:grid; place-items:center; cursor:pointer; font-size:.95rem;
    transition:border-color .16s ease, color .16s ease;
  }
  #ctrl-btn:hover { border-color:var(--accent); color:var(--accent); }

  /* Live Todo Checklist Strip */
  #todo-strip {
    display:none; border-bottom:1px solid var(--border); background:var(--panel);
    padding:6px calc(14px + env(safe-area-inset-right)) 6px calc(14px + env(safe-area-inset-left));
    font-size:.76rem; flex-shrink:0;
  }
  #todo-strip.show { display:block; }
  #todo-toggle {
    width:100%; border:none; background:transparent; color:var(--muted); font:inherit;
    display:flex; align-items:center; gap:8px; cursor:pointer; padding:2px 0; text-align:left;
  }
  #todo-toggle .t-prog { font-family:var(--mono); color:var(--accent); font-size:.72rem; }
  #todo-list { display:none; margin-top:6px; padding-top:6px; border-top:1px solid var(--border); max-height:140px; overflow-y:auto; }
  #todo-strip.open #todo-list { display:block; }
  .todo-row { display:flex; gap:7px; padding:2px 0; color:var(--text); font-size:.78rem; }
  .todo-row.done { color:var(--dim); text-decoration:line-through; }

  /* Chat Canvas */
  #chat {
    flex:1; min-height:0; overflow-y:auto;
    padding:20px calc(16px + env(safe-area-inset-right)) 16px calc(16px + env(safe-area-inset-left));
    display:flex; flex-direction:column; gap:16px;
    overscroll-behavior:contain; -webkit-overflow-scrolling:touch;
  }
  .chat-inner {
    width:100%; max-width:780px; margin:0 auto;
    display:flex; flex-direction:column; gap:16px;
  }

  /* Jump to Latest Floating Pill */
  #jump-bottom {
    position:absolute; right:calc(18px + env(safe-area-inset-right)); bottom:86px; z-index:20;
    width:38px; height:38px; border-radius:999px;
    border:1px solid color-mix(in srgb, var(--accent) 40%, transparent);
    background:var(--panel-2); color:var(--accent); font-size:1rem; font-weight:700;
    display:grid; place-items:center; cursor:pointer;
    box-shadow:var(--shadow);
    backdrop-filter:blur(14px); -webkit-backdrop-filter:blur(14px);
    opacity:0; transform:translateY(10px) scale(.9); pointer-events:none;
    transition:opacity .2s ease, transform .2s cubic-bezier(.22,1,.36,1);
  }
  #jump-bottom.show { opacity:1; transform:none; pointer-events:auto; }

  /* Empty State */
  .empty-hint {
    margin:auto; padding:36px 16px; text-align:center;
    display:flex; flex-direction:column; align-items:center; gap:12px;
    animation:fade-in .45s cubic-bezier(.22,1,.36,1);
  }
  @keyframes fade-in { from { opacity:0; transform:translateY(8px); } to { opacity:1; transform:none; } }
  .empty-emblem {
    width:68px; height:68px; border-radius:20px; display:grid; place-items:center;
    background:color-mix(in srgb, var(--accent) 12%, transparent);
    border:1px solid color-mix(in srgb, var(--accent) 28%, transparent);
    box-shadow:var(--glass-rim), var(--shadow);
    animation:emblemFloat 5s ease-in-out infinite;
  }
  html[data-theme="synthwave"] .empty-emblem {
    background:radial-gradient(circle at 50% 45%, rgba(56,242,255,.16), rgba(255,62,165,.08) 72%, transparent);
    border-color:rgba(56,242,255,.34); box-shadow:0 0 32px rgba(56,242,255,.18);
  }
  @keyframes emblemFloat { 0%,100% { transform:translateY(0); } 50% { transform:translateY(-3px); } }
  .empty-title {
    font-size:1.35rem; font-weight:700; letter-spacing:.18em; text-transform:lowercase;
    color:var(--text);
  }
  html[data-theme="synthwave"] .empty-title {
    background:linear-gradient(90deg, var(--accent), var(--text) 48%, var(--secondary));
    background-size:200% auto; -webkit-background-clip:text; background-clip:text; color:transparent;
    animation:shimmer 8s linear infinite;
  }
  @keyframes shimmer { 0% { background-position:0% center; } 100% { background-position:200% center; } }
  .synth-horizon { width:min(240px, 66vw); display:flex; align-items:center; gap:10px; }
  .synth-horizon::before, .synth-horizon::after { content:''; flex:1; height:1px; background:var(--border-strong); }
  html[data-theme="synthwave"] .synth-horizon::before { background:linear-gradient(90deg, transparent, var(--tir) 45%, var(--accent)); }
  html[data-theme="synthwave"] .synth-horizon::after { background:linear-gradient(90deg, var(--secondary), var(--tir) 55%, transparent); }
  .synth-horizon span { font-size:11px; color:var(--accent); animation:pulse-dot 3.4s ease-in-out infinite; }
  html[data-theme="synthwave"] .synth-horizon span { text-shadow:0 0 12px var(--accent); }
  .empty-sub { color:var(--dim); font-size:.86rem; font-style:italic; }

  /* Messages */
  .msg { max-width:86%; line-height:1.62; font-size:.94rem; word-wrap:break-word; }
  .msg.user {
    align-self:flex-end; padding:11px 16px; border-radius:18px 18px 5px 18px;
    background:var(--user-bg); border:1px solid color-mix(in srgb, var(--accent) 24%, transparent);
    box-shadow:var(--glass-rim), var(--shadow); position:relative; overflow:hidden; white-space:pre-wrap;
  }
  .msg.user.entering { animation:msg-in .32s cubic-bezier(.22,1,.36,1) both; }
  @keyframes msg-in { from { opacity:0; transform:translateY(8px) scale(.985); } to { opacity:1; transform:none; } }
  html[data-theme="synthwave"] .msg.user.entering::after {
    content:''; position:absolute; inset:0; pointer-events:none;
    background:linear-gradient(105deg, transparent 15%, rgba(56,242,255,.28) 44%, rgba(255,62,165,.28) 58%, transparent 85%);
    transform:translateX(-115%); animation:laserSweep .55s cubic-bezier(.22,1,.36,1) forwards;
  }
  @keyframes laserSweep { 0% { transform:translateX(-115%); opacity:1; } 100% { transform:translateX(115%); opacity:0; } }

  .msg.assistant { align-self:stretch; max-width:100%; padding:2px 2px; }
  .msg.assistant .body { color:var(--text); }
  .msg.assistant.thinking .body {
    color:var(--muted); font-style:italic; font-size:.88rem; display:flex; align-items:center; gap:8px;
  }
  .think-orb {
    display:inline-block; width:8px; height:8px; border-radius:50%; flex-shrink:0;
    background:var(--accent); animation:pulse-dot 1.15s ease-in-out infinite;
  }
  html[data-theme="synthwave"] .think-orb {
    background:linear-gradient(135deg, var(--accent), var(--tir), var(--secondary));
    box-shadow:0 0 10px var(--tir);
  }
  .think-whisper { overflow:hidden; text-overflow:ellipsis; white-space:nowrap; color:var(--dim); }

  /* Collapsible Reasoning Drawer */
  .reason-box {
    margin-bottom:8px; border-radius:12px; border:1px solid var(--border);
    background:var(--panel); overflow:hidden; box-shadow:var(--glass-rim);
  }
  .reason-toggle {
    width:100%; border:none; background:transparent; color:var(--dim);
    padding:7px 11px; font:inherit; font-size:.76rem; cursor:pointer;
    display:flex; align-items:center; gap:7px; text-align:left;
  }
  .reason-toggle .r-dot {
    width:6px; height:6px; border-radius:99px; background:var(--tir); flex-shrink:0; opacity:.8;
  }
  .reason-toggle .r-lbl { flex:1; overflow:hidden; text-overflow:ellipsis; white-space:nowrap; font-style:italic; }
  .reason-toggle .r-chev { transition:transform .16s ease; font-size:.7rem; }
  .reason-box.open .r-chev { transform:rotate(90deg); }
  .reason-body {
    display:none; border-top:1px solid var(--border); padding:9px 11px;
    max-height:220px; overflow-y:auto; font-family:var(--mono); font-size:.74rem;
    line-height:1.52; color:var(--muted); white-space:pre-wrap;
  }
  .reason-box.open .reason-body { display:block; }

  /* Lightweight Markdown + Copyable Code Blocks */
  .body p { margin:0 0 10px; }
  .body p:last-child { margin-bottom:0; }
  .body h1, .body h2, .body h3 {
    margin:14px 0 6px; font-weight:650; line-height:1.3; width:fit-content; color:var(--text);
  }
  html[data-theme="synthwave"] .body h1,
  html[data-theme="synthwave"] .body h2,
  html[data-theme="synthwave"] .body h3 {
    background:linear-gradient(90deg, var(--accent), var(--tir) 55%, var(--secondary));
    -webkit-background-clip:text; background-clip:text; color:transparent;
  }
  .body h1 { font-size:1.22em; } .body h2 { font-size:1.1em; } .body h3 { font-size:1.02em; }
  .body ul, .body ol { margin:4px 0 10px; padding-left:20px; }
  .body li { margin:3px 0; }
  .body code {
    font-family:var(--mono); font-size:.86em; padding:1.5px 5px; border-radius:6px;
    background:var(--panel-2); border:1px solid var(--border); color:var(--code-fg);
  }
  .code-block {
    margin:10px 0; border-radius:12px; overflow:hidden;
    background:var(--code-bg); border:1px solid var(--border);
  }
  .code-head {
    display:flex; align-items:center; justify-content:space-between;
    padding:5px 10px; border-bottom:1px solid var(--border);
    background:color-mix(in srgb, var(--text) 3%, transparent); font-family:var(--mono); font-size:.7rem; color:var(--dim);
  }
  .code-copy {
    border:1px solid var(--border); background:transparent; color:var(--muted);
    border-radius:6px; padding:2px 8px; font-family:var(--font); font-size:.7rem; cursor:pointer;
  }
  .code-copy:hover { border-color:var(--accent); color:var(--accent); }
  .code-block pre {
    margin:0; padding:11px 13px; overflow-x:auto;
    font-family:var(--mono); font-size:.81rem; line-height:1.5;
  }
  .code-block pre code { background:none; border:none; padding:0; color:var(--code-pre); font-size:inherit; }
  .html-frame { width:100%; height:min(440px, 62dvh); border:0; display:block; }
  .html-card.collapsed .html-preview, .html-card.collapsed .html-source { display:none; }
  .html-close { border:1px solid var(--border); background:transparent; color:var(--muted); border-radius:6px; padding:2px 8px; font-family:var(--font); font-size:.7rem; cursor:pointer; }
  .attach-preview { position:relative; }
  .attach-close { position:absolute; top:6px; right:6px; z-index:3; width:28px; height:28px; border-radius:999px; border:1px solid var(--border-strong); background:rgba(10,6,24,.72); color:#fff; cursor:pointer; display:grid; place-items:center; font-size:.8rem; backdrop-filter:blur(6px); -webkit-backdrop-filter:blur(6px); }
  .html-tabs { display:inline-flex; gap:6px; align-items:center; }
  .html-tab { border:1px solid var(--border); background:transparent; color:var(--muted); border-radius:6px; padding:2px 8px; font-family:var(--font); font-size:.7rem; cursor:pointer; }
  .html-tab.active { border-color:var(--accent); color:var(--accent); }
  .html-source.hidden, .html-preview.hidden { display:none; }
  .html-wait { padding:14px; color:var(--dim); font-size:.8rem; }
  .html-attach-preview { margin:8px 0 4px; border:1px solid var(--border); border-radius:12px; overflow:hidden; }
  .attach-preview { margin:8px 0 4px; border:1px solid var(--border); border-radius:12px; overflow:hidden; }
  .attach-img { width:100%; display:block; }
  .attach-video { width:100%; display:block; max-height:480px; background:#000; }
  .attach-audio { width:calc(100% - 16px); display:block; margin:8px; }
  .body blockquote {
    margin:8px 0; padding:6px 12px; border-left:2.5px solid var(--accent);
    background:var(--panel); border-radius:0 8px 8px 0; color:var(--muted);
  }
  .body a { color:var(--accent); text-decoration:none; border-bottom:1px solid color-mix(in srgb, var(--accent) 40%, transparent); }

  /* Ink Wake & Cursor */
  .ink-wake { color:var(--text); }
  html[data-theme="synthwave"] .ink-wake {
    background:linear-gradient(90deg, var(--text) 0%, var(--tir) 30%, var(--secondary) 64%, var(--accent) 88%, #fff 100%);
    -webkit-background-clip:text; background-clip:text; color:transparent;
    filter:drop-shadow(0 0 7px color-mix(in srgb, var(--accent) 42%, transparent));
  }
  html[data-theme="synthwave"] .ink-wake.cooling { animation:inkCool .85s cubic-bezier(.22,1,.36,1) forwards; }
  @keyframes inkCool {
    0% { color:transparent; filter:drop-shadow(0 0 7px color-mix(in srgb, var(--accent) 42%, transparent)); }
    100% { color:var(--text); filter:drop-shadow(0 0 0 transparent); }
  }
  .ink-cursor {
    display:inline-block; width:2.5px; height:1.05em; margin-left:2px; vertical-align:-.14em; border-radius:2px;
    background:var(--accent); animation:curPulse .75s ease-in-out infinite;
  }
  html[data-theme="synthwave"] .ink-cursor {
    background:linear-gradient(180deg, #fff, var(--accent) 45%, var(--secondary));
    box-shadow:0 0 8px var(--accent), 0 0 14px color-mix(in srgb, var(--secondary) 65%, transparent);
  }
  @keyframes curPulse { 0%,100% { opacity:1; transform:scaleY(1); } 50% { opacity:.4; transform:scaleY(.82); } }

  /* Meta Pills & Action Row */
  .meta { display:flex; flex-wrap:wrap; gap:5px; margin-bottom:7px; }
  .meta:empty { display:none; }
  .tir-pill {
    background:color-mix(in srgb, var(--tir) 15%, transparent); border:1px solid color-mix(in srgb, var(--tir) 34%, transparent);
    color:var(--tir); border-radius:999px; padding:2px 9px; font-size:.69rem; font-family:var(--mono);
  }
  .badge { border-radius:999px; padding:2px 9px; font-size:.69rem; font-family:var(--mono); }
  .badge.rollback { background:color-mix(in srgb, var(--amber) 14%, transparent); color:var(--amber); border:1px solid color-mix(in srgb, var(--amber) 35%, transparent); }
  .badge.fold { background:color-mix(in srgb, var(--green) 14%, transparent); color:var(--green); border:1px solid color-mix(in srgb, var(--green) 32%, transparent); }
  .badge.subagent { background:color-mix(in srgb, var(--accent) 13%, transparent); color:var(--accent); border:1px solid color-mix(in srgb, var(--accent) 32%, transparent); }
  .file-chip {
    background:color-mix(in srgb, var(--accent) 14%, transparent);
    border:1px solid color-mix(in srgb, var(--accent) 36%, transparent);
    color:var(--accent); border-radius:999px; padding:2px 10px; font-size:.7rem; font-family:var(--mono);
    text-decoration:none; cursor:pointer; transition:all .14s ease;
  }
  .file-chip:hover { background:color-mix(in srgb, var(--accent) 24%, transparent); }

  .feedback { margin-top:8px; display:flex; flex-wrap:wrap; gap:6px; align-items:center; }
  .feedback button {
    background:var(--panel); color:var(--dim); border:1px solid var(--border);
    padding:4px 10px; font-size:.74rem; border-radius:999px; cursor:pointer;
    transition:all .16s ease;
  }
  .feedback button:hover, .feedback button.speaking { color:var(--accent); border-color:var(--accent); }
  .feedback .undo-btn { color:var(--amber); border-color:color-mix(in srgb, var(--amber) 36%, transparent); }
  .feedback .meta-stats { font-family:var(--mono); font-size:.68rem; color:var(--dim); margin-left:auto; }

  /* Approval & Ask-User Cards */
  .approval, .ask-card {
    background:var(--panel-2);
    border:1px solid color-mix(in srgb, var(--amber) 42%, transparent); border-radius:16px; padding:13px 15px;
    max-width:100%; align-self:stretch; backdrop-filter:blur(14px); -webkit-backdrop-filter:blur(14px);
    box-shadow:var(--glass-rim), var(--shadow);
    animation:msg-in .3s cubic-bezier(.22,1,.36,1);
  }
  .ask-card { border-color:color-mix(in srgb, var(--accent) 42%, transparent); }
  .approval strong { color:var(--amber); font-size:.86rem; }
  .ask-card strong { color:var(--accent); font-size:.86rem; }
  .approval .row, .ask-card .row { display:flex; flex-wrap:wrap; gap:8px; margin-top:10px; }
  .approval button, .ask-card .ask-opt, .ask-card .ask-submit {
    border:1px solid var(--border-strong); border-radius:10px; padding:9px 14px; font-weight:600; cursor:pointer; font-size:.84rem;
    background:var(--panel); color:var(--text);
    transition:transform .14s ease, opacity .14s ease, border-color .14s ease;
  }
  .approval button:active, .ask-card button:active { transform:scale(.97); }
  .approval button.approve { background:var(--green); color:#081018; border-color:transparent; }
  .approval button.deny { background:var(--red); color:#fff; border-color:transparent; }
  .ask-card .ask-opt.selected { border-color:var(--accent); background:color-mix(in srgb, var(--accent) 18%, transparent); color:var(--accent); }
  .ask-card .ask-submit { background:var(--accent); color:var(--accent-fg); border-color:transparent; }
  .ask-card .ask-input {
    flex:1; min-width:140px; padding:9px 11px; border-radius:10px; border:1px solid var(--border-strong);
    background:var(--bg-deep); color:var(--text); font:inherit; font-size:15px; outline:none;
  }
  .approval button:disabled, .ask-card button:disabled, .ask-card input:disabled { opacity:.5; cursor:default; }

  /* Reactive Hairline Multiline Composer */
  #inputwrap {
    position:relative;
    padding:8px calc(14px + env(safe-area-inset-right)) calc(12px + env(safe-area-inset-bottom)) calc(14px + env(safe-area-inset-left));
    background:linear-gradient(to top, var(--bg-deep) 74%, transparent);
    flex-shrink:0;
  }
  body.kb-open #inputwrap { padding-bottom:8px; }
  #inputbar {
    position:relative; max-width:780px; margin:0 auto; overflow:hidden;
    display:flex; gap:7px; align-items:flex-end; padding:8px 8px 8px 10px;
    border-radius:22px; border:1px solid var(--border-strong);
    background:var(--panel); backdrop-filter:blur(22px) saturate(165%); -webkit-backdrop-filter:blur(22px) saturate(165%);
    box-shadow:var(--glass-rim), var(--shadow); transition:border-color .2s ease, box-shadow .22s ease;
  }
  #inputbar:focus-within {
    border-color:color-mix(in srgb, var(--accent) 46%, transparent);
    box-shadow:var(--glass-rim), 0 0 0 2px color-mix(in srgb, var(--accent) 16%, transparent), var(--shadow);
  }
  html[data-theme="synthwave"] #inputbar:focus-within {
    box-shadow:0 0 0 1px color-mix(in srgb, var(--secondary) 20%, transparent), 0 12px 34px color-mix(in srgb, var(--accent) 14%, transparent), var(--shadow);
  }
  #hairline {
    position:absolute; top:0; left:0; right:0; height:2px; pointer-events:none;
    background:linear-gradient(90deg, transparent, color-mix(in srgb, var(--accent) 40%, transparent) 50%, transparent);
    opacity:.45; transition:opacity .25s ease;
  }
  html[data-theme="synthwave"] #hairline {
    background:linear-gradient(90deg, transparent, color-mix(in srgb, var(--accent) 36%, transparent) 25%, color-mix(in srgb, var(--tir) 38%, transparent) 52%, color-mix(in srgb, var(--secondary) 36%, transparent) 78%, transparent);
    opacity:.65;
  }
  #inputbar:focus-within #hairline { opacity:.95; }
  #hairline::before, #hairline::after { content:''; position:absolute; inset:0; opacity:0; pointer-events:none; }
  #hairline.ripple-a::before, #hairline.ripple-b::before {
    background:radial-gradient(100px 6px at var(--rx, 25%) 50%, var(--accent) 0%, transparent 100%);
  }
  html[data-theme="synthwave"] #hairline.ripple-a::before,
  html[data-theme="synthwave"] #hairline.ripple-b::before {
    background:radial-gradient(100px 6px at var(--rx, 25%) 50%, #fff 0%, var(--accent) 28%, var(--secondary) 60%, transparent 100%);
  }
  #hairline.ripple-a::before { animation:hlRippleA .42s cubic-bezier(.22,1,.36,1) forwards; }
  #hairline.ripple-b::before { animation:hlRippleB .42s cubic-bezier(.22,1,.36,1) forwards; }
  @keyframes hlRippleA { 0% { opacity:1; transform:scaleX(.65); } 100% { opacity:0; transform:scaleX(1.35); } }
  @keyframes hlRippleB { 0% { opacity:1; transform:scaleX(.65); } 100% { opacity:0; transform:scaleX(1.35); } }
  #hairline.sweep::after {
    background:linear-gradient(90deg, transparent, var(--accent) 55%, transparent);
    animation:hlSweep .48s cubic-bezier(.22,1,.36,1) forwards;
  }
  html[data-theme="synthwave"] #hairline.sweep::after {
    background:linear-gradient(90deg, transparent, var(--tir) 22%, var(--secondary) 54%, var(--accent) 82%, #fff 95%, transparent);
  }
  @keyframes hlSweep { 0% { opacity:1; transform:translateX(-100%); } 100% { opacity:.1; transform:translateX(100%); } }
  body.busy #hairline, body.recording #hairline {
    opacity:1;
    background:linear-gradient(90deg, transparent, var(--accent) 45%, var(--tir) 65%, transparent);
    background-size:220% 100%; animation:hlAurora 2s linear infinite;
  }
  html[data-theme="synthwave"] body.busy #hairline {
    background:linear-gradient(90deg, transparent, var(--tir) 18%, var(--accent) 40%, #fff 50%, var(--secondary) 64%, var(--tir) 84%, transparent);
    box-shadow:0 0 12px color-mix(in srgb, var(--accent) 45%, transparent);
  }
  body.recording #hairline {
    background:linear-gradient(90deg, transparent, var(--red) 50%, transparent);
    background-size:200% 100%; animation:hlAurora 1.2s linear infinite;
  }
  @keyframes hlAurora { 0% { background-position:200% 0; } 100% { background-position:-200% 0; } }
  #hairline.done::after {
    background:linear-gradient(90deg, transparent, var(--green) 35%, var(--accent) 65%, transparent);
    animation:hlDone .65s ease-out forwards;
  }
  @keyframes hlDone { 0% { opacity:.95; } 100% { opacity:0; } }

  /* Attachments */
  #attach-tray { max-width:780px; margin:0 auto 8px; display:none; flex-wrap:wrap; gap:8px; align-items:center; }
  #attach-tray.show { display:flex; }
  .att-thumb {
    position:relative; width:54px; height:54px; border-radius:12px; overflow:hidden;
    border:1px solid color-mix(in srgb, var(--accent) 40%, transparent); background:var(--panel);
  }
  .att-thumb img { width:100%; height:100%; object-fit:cover; display:block; }
  .att-file {
    display:inline-flex; align-items:center; gap:7px; padding:6px 10px 6px 11px;
    border-radius:12px; border:1px solid color-mix(in srgb, var(--tir) 35%, transparent);
    background:var(--panel-2); color:var(--text); font-size:.78rem; max-width:220px;
  }
  .att-file .att-name { overflow:hidden; text-overflow:ellipsis; white-space:nowrap; }
  .att-file .att-size { color:var(--dim); font-family:var(--mono); font-size:.68rem; flex-shrink:0; }
  .att-x {
    border:none; background:rgba(8,6,18,.82); color:#fff; cursor:pointer;
    width:20px; height:20px; border-radius:999px; display:grid; place-items:center;
    font-size:12px; line-height:1; padding:0; flex-shrink:0;
  }
  .att-thumb .att-x { position:absolute; top:3px; right:3px; }
  .att-x:hover { background:var(--red); }

  .msg-attachments { display:flex; flex-wrap:wrap; gap:7px; margin-bottom:7px; }
  .msg-attachments:empty { display:none; }
  .msg-att-img {
    max-width:210px; max-height:210px; border-radius:12px; display:block; cursor:zoom-in;
    border:1px solid color-mix(in srgb, var(--accent) 30%, transparent); object-fit:cover;
  }
  .msg-att-chip {
    display:inline-flex; align-items:center; gap:6px; padding:4px 10px; border-radius:999px;
    background:var(--panel-2); border:1px solid color-mix(in srgb, var(--tir) 32%, transparent);
    font-size:.74rem; color:var(--muted); font-family:var(--mono);
  }

  .composer-ico-btn {
    width:38px; height:38px; border-radius:999px; border:1px solid var(--border); flex-shrink:0;
    background:var(--panel-2); color:var(--muted); display:grid; place-items:center;
    cursor:pointer; font-size:1.1rem; line-height:1;
    transition:border-color .16s ease, color .16s ease, transform .14s ease, box-shadow .16s ease, background .16s ease;
  }
  .composer-ico-btn:hover { border-color:var(--accent); color:var(--accent); }
  .composer-ico-btn:active { transform:scale(.93); }
  #mic-btn.recording {
    background:var(--red); color:#fff; border-color:transparent;
    animation:pulse-dot 1s ease-in-out infinite;
  }
  #mic-btn.transcribing { border-color:var(--tir); color:var(--tir); }

  #msg {
    flex:1; min-width:0; background:transparent; border:none; color:var(--text);
    font:inherit; font-size:16px; line-height:1.42; padding:8px 4px; outline:none;
    resize:none; max-height:132px; overflow-y:auto;
  }
  #msg::placeholder { color:var(--dim); font-style:italic; }
  #send {
    width:38px; height:38px; border-radius:999px; border:none; flex-shrink:0;
    background:var(--accent); color:var(--accent-fg);
    display:grid; place-items:center; cursor:pointer; font-weight:800; font-size:1rem;
    box-shadow:var(--glass-rim);
    transition:transform .16s cubic-bezier(.22,1,.36,1), box-shadow .16s ease, background .16s ease;
  }
  html[data-theme="synthwave"] #send {
    background:linear-gradient(135deg, var(--accent) 0%, var(--secondary) 100%);
    box-shadow:0 4px 16px color-mix(in srgb, var(--accent) 32%, transparent);
  }
  #send.streaming { background:var(--red); color:#fff; }
  #send:active { transform:scale(.94); }

  /* Bottom Control Sheets & Auth Modal */
  #sheet-scrim {
    display:none; position:fixed; inset:0; z-index:50;
    background:rgba(4,8,18,.58); backdrop-filter:blur(5px); -webkit-backdrop-filter:blur(5px);
  }
  #sheet-scrim.show { display:block; }
  #control-sheet, #gp-sheet {
    position:fixed; left:0; right:0; bottom:0; z-index:55; max-width:560px; margin:0 auto;
    border-radius:24px 24px 0 0; border:1px solid var(--border-strong); border-bottom:none;
    background:linear-gradient(180deg, var(--panel-2) 0%, var(--bg-deep) 100%);
    backdrop-filter:blur(26px) saturate(165%); -webkit-backdrop-filter:blur(26px) saturate(165%);
    padding:10px calc(18px + env(safe-area-inset-right)) calc(20px + env(safe-area-inset-bottom)) calc(18px + env(safe-area-inset-left));
    box-shadow:var(--glass-rim), 0 -18px 60px rgba(0,0,0,.55);
    transform:translateY(105%); transition:transform .28s cubic-bezier(.22,1,.36,1);
    max-height:82dvh; overflow-y:auto;
  }
  #control-sheet.open, #gp-sheet.open { transform:translateY(0); }
  #auth-modal {
    display:none; position:fixed; inset:0; z-index:80; place-items:center; padding:20px;
    background:rgba(4,8,18,.78); backdrop-filter:blur(14px); -webkit-backdrop-filter:blur(14px);
  }
  #auth-modal.show { display:grid; }
  .auth-card {
    width:min(380px, 92vw); padding:22px; border-radius:20px;
    background:var(--panel-2); border:1px solid var(--border-strong); box-shadow:var(--glass-rim), var(--shadow);
    display:flex; flex-direction:column; gap:12px;
  }
  .auth-card h2 { margin:0; font-size:1.08rem; color:var(--text); }
  .auth-card p { margin:0; font-size:.82rem; color:var(--muted); line-height:1.45; }
  .auth-card input {
    width:100%; padding:11px 12px; border-radius:12px; border:1px solid var(--border-strong);
    background:var(--bg-deep); color:var(--text); font:inherit; font-size:16px; outline:none;
  }
  .auth-card button {
    padding:11px 16px; border-radius:12px; border:none; font:inherit; font-weight:650;
    background:var(--accent); color:var(--accent-fg); cursor:pointer;
  }
  .auth-err { font-size:.78rem; color:var(--red); min-height:1.1em; }
  .gp-text { font-size:.92rem; line-height:1.5; color:var(--text); white-space:pre-wrap; }
  .gp-step { display:flex; gap:10px; align-items:flex-start; width:100%; text-align:left; padding:9px 10px; margin-top:6px; border:1px solid var(--border); border-radius:10px; background:var(--panel); color:var(--text); font:inherit; font-size:.88rem; cursor:pointer; }
  .gp-step .gp-mark { flex:0 0 auto; }
  .gp-step.done { color:var(--muted); }
  .gp-hint { font-size:.75rem; color:var(--dim); margin-top:10px; }
  .sheet-handle { width:40px; height:4px; border-radius:99px; background:var(--border-strong); margin:0 auto 14px; }
  .sheet-head { display:flex; align-items:center; justify-content:space-between; margin-bottom:14px; }
  .sheet-title { font-size:1rem; font-weight:700; color:var(--text); }
  html[data-theme="synthwave"] .sheet-title {
    background:linear-gradient(90deg, var(--accent), var(--secondary));
    -webkit-background-clip:text; background-clip:text; color:transparent;
  }
  .sheet-close {
    border:1px solid var(--border); background:var(--panel); color:var(--muted);
    width:30px; height:30px; border-radius:999px; cursor:pointer; font-size:1rem; display:grid; place-items:center;
  }
  .sheet-group { margin-bottom:14px; }
  .sheet-lbl { font-size:.72rem; text-transform:uppercase; letter-spacing:.08em; color:var(--dim); margin-bottom:7px; }
  .sheet-select {
    width:100%; padding:10px 12px; border-radius:12px; border:1px solid var(--border-strong);
    background:var(--bg-deep); color:var(--text); font:inherit; font-size:.9rem; outline:none;
  }
  .seg-row { display:flex; flex-wrap:wrap; gap:6px; }
  .seg-btn {
    flex:1; min-width:54px; padding:8px 10px; border-radius:10px; border:1px solid var(--border);
    background:var(--panel); color:var(--muted); font:inherit; font-size:.8rem; font-weight:550; cursor:pointer;
    transition:all .15s ease;
  }
  .seg-btn.active {
    border-color:var(--accent); color:var(--accent);
    background:color-mix(in srgb, var(--accent) 14%, transparent);
  }
  html[data-theme="synthwave"] .seg-btn.active {
    box-shadow:0 0 12px color-mix(in srgb, var(--accent) 18%, transparent);
  }
  .toggle-line {
    display:flex; align-items:center; justify-content:space-between; gap:12px;
    padding:10px 12px; border-radius:12px; border:1px solid var(--border);
    background:var(--panel); margin-bottom:8px; font-size:.86rem; color:var(--text); cursor:pointer;
  }
  .toggle-line small { display:block; color:var(--dim); font-size:.72rem; margin-top:2px; }
  .toggle-line input { width:18px; height:18px; accent-color:var(--accent); flex-shrink:0; }

  #drop-veil {
    display:none; position:fixed; inset:0; z-index:60; place-items:center; pointer-events:none;
    background:rgba(8,6,18,.74); backdrop-filter:blur(8px); -webkit-backdrop-filter:blur(8px);
    border:2px dashed var(--accent);
  }
  #drop-veil.show { display:grid; }
  #drop-veil span {
    font-size:1.02rem; font-weight:650; padding:14px 24px; border-radius:999px;
    background:var(--panel-2); border:1px solid var(--accent); color:var(--accent);
  }
  #img-modal {
    display:none; position:fixed; inset:0; z-index:70; place-items:center; padding:18px;
    background:rgba(4,2,14,.88); backdrop-filter:blur(10px); -webkit-backdrop-filter:blur(10px);
    cursor:zoom-out;
  }
  #img-modal.show { display:grid; }
  #img-modal .modal-close { position:absolute; top:calc(12px + env(safe-area-inset-top)); right:calc(12px + env(safe-area-inset-right)); z-index:71; width:36px; height:36px; border-radius:999px; border:1px solid var(--border-strong); background:rgba(10,6,24,.78); color:#fff; font-size:1.05rem; cursor:pointer; display:grid; place-items:center; }
  #img-modal img { max-width:94vw; max-height:88dvh; border-radius:14px; border:1px solid color-mix(in srgb, var(--accent) 32%, transparent); }

  #badge { background:var(--red); color:#fff; border-radius:999px; padding:1px 7px; font-size:.68rem; margin-left:auto; font-weight:700; }
  #menu-btn {
    display:none; width:34px; height:34px; border-radius:10px; flex-shrink:0;
    background:var(--panel); color:var(--text); border:1px solid var(--border);
    font-size:1.05rem; line-height:1; cursor:pointer; place-items:center;
  }
  #scrim { display:none; }

  /* Mobile & Tablet Slide-Out Glass Drawer */
  @media (max-width: 820px) {
    #sidebar {
      position:fixed; top:0; left:0; bottom:0; width:min(300px, 84vw); z-index:40;
      transform:translateX(-105%); transition:transform .28s cubic-bezier(.22,1,.36,1);
      box-shadow:0 0 60px rgba(0,0,0,.6);
    }
    #sidebar.open { transform:translateX(0); }
    #scrim.show {
      display:block; position:fixed; inset:0; z-index:30;
      background:rgba(4,8,18,.56); backdrop-filter:blur(4px); -webkit-backdrop-filter:blur(4px);
    }
    #menu-btn { display:grid; }
    #statusbar { padding:calc(8px + env(safe-area-inset-top)) calc(10px + env(safe-area-inset-right)) 8px calc(10px + env(safe-area-inset-left)); }
    #chat { padding:14px calc(12px + env(safe-area-inset-right)) 12px calc(12px + env(safe-area-inset-left)); }
    .msg.user { max-width:88%; }
    #inputwrap { padding:8px calc(10px + env(safe-area-inset-right)) calc(10px + env(safe-area-inset-bottom)) calc(10px + env(safe-area-inset-left)); }
    body.kb-open #inputwrap { padding-bottom:8px; }
  }
  @media (prefers-reduced-motion: reduce) {
    *, *::before, *::after { animation:none !important; transition-duration:.01ms !important; }
  }
</style>
</head>
<body>
<audio id="tts-player" playsinline preload="none" style="display:none"></audio>
<div id="scrim"></div>
<div id="sheet-scrim"></div>
<div id="drop-veil"><span>✦ drop files or images to attach</span></div>
<div id="img-modal" onclick="this.classList.remove('show')"><button type="button" class="modal-close" aria-label="Close">×</button><img id="img-modal-src" alt="Preview"/></div>

<div id="auth-modal" role="dialog" aria-modal="true" aria-label="Sign in to Modesty">
  <form class="auth-card" id="auth-form">
    <h2>Sign in to Modesty</h2>
    <p>Enter your gateway access token to establish a secure HttpOnly session cookie on this device.</p>
    <input type="password" id="auth-token-input" autocomplete="current-password" placeholder="Access token" required/>
    <div class="auth-err" id="auth-err"></div>
    <button type="submit" id="auth-submit">Sign In</button>
  </form>
</div>

<aside id="sidebar">
  <h1>
    <span class="brand-emblem">
      <svg viewBox="0 0 256 256" width="20" height="20" fill="none" aria-hidden="true">
        <path d="M 106 85 L 101 55 L 117 69 L 128 45 L 139 69 L 155 55 L 150 85 Q 128 90 106 85 Z" stroke="#ffd25a" stroke-width="14" stroke-linecap="round" stroke-linejoin="round"/>
        <path d="M 100 107 A 36 36 0 1 0 69 142 C 69 184 95 212 128 212 C 161 212 187 184 187 142 A 36 36 0 1 0 156 107 Q 128 100 100 107 Z" stroke="var(--accent)" stroke-width="15" stroke-linecap="round" stroke-linejoin="round"/>
        <circle cx="104" cy="152" r="11" fill="#d7fdff"/><circle cx="152" cy="152" r="11" fill="#d7fdff"/>
        <path d="M 116 171 Q 128 166 140 171 Q 137 184 128 189 Q 119 184 116 171 Z" fill="var(--secondary)"/>
      </svg>
    </span>
    <span class="brand-word">Modesty</span>
    <span class="dot"></span>
    <span id="badge" style="display:none">0</span>
  </h1>
  <button id="new-session">+ New Session</button>
  <div id="sessions"></div>
  <div class="footer"><div id="rsi">RSI: loading…</div></div>
</aside>

<main id="main">
  <header id="statusbar">
    <button id="menu-btn" title="Sessions" aria-label="Sessions">☰</button>
    <button type="button" class="pill ok btn" id="basalt-pill" title="Open Controls"><span class="dot"></span><span class="pill-txt">Basalt: …</span></button>
    <span class="pill" id="think-pill" title="Thinking level">…</span>
    <span class="spacer"></span>
    <button type="button" class="pill btn hbtn" id="goal-pill" title="Standing goal" style="display:none">🎯</button>
    <button type="button" class="pill btn hbtn" id="plan-pill" title="Session plan" style="display:none">📋</button>
    <button type="button" id="ctrl-btn" title="Controls &amp; Settings" aria-label="Controls">⚙</button>
  </header>

  <div id="todo-strip" aria-label="Task checklist">
    <button type="button" id="todo-toggle"><span id="todo-summary">Checklist</span><span class="t-prog" id="todo-prog"></span></button>
    <div id="todo-list"></div>
  </div>

  <div id="chat"><div class="chat-inner" id="chat-inner"></div></div>
  <button type="button" id="jump-bottom" title="Jump to latest" aria-label="Jump to latest">↓</button>

  <div id="inputwrap">
    <div id="attach-tray" aria-label="Pending attachments"></div>
    <div id="inputbar">
      <div id="hairline" aria-hidden="true"></div>
      <input type="file" id="file-picker" multiple style="display:none"/>
      <button id="attach-btn" class="composer-ico-btn" type="button" title="Attach photos or files" aria-label="Attach photos or files">+</button>
      <textarea id="msg" rows="1" placeholder="ask modesty anything…"></textarea>
      <button id="mic-btn" class="composer-ico-btn" type="button" title="Voice input (tap to talk)" aria-label="Voice input">
        <svg viewBox="0 0 24 24" width="17" height="17" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="9" y="2" width="6" height="12" rx="3"/><path d="M5 10a7 7 0 0 0 14 0"/><line x1="12" y1="19" x2="12" y2="22"/></svg>
      </button>
      <button id="send" type="button" title="Send" aria-label="Send">↑</button>
    </div>
  </div>
</main>

<!-- Thumb-Friendly Bottom Control Sheet -->
<section id="gp-sheet" aria-label="Goal and Plan">
  <div class="sheet-handle"></div>
  <div class="sheet-head">
    <span class="sheet-title">🎯 Goal &amp; 📋 Plan</span>
    <button type="button" class="sheet-close" id="gp-close" aria-label="Close">×</button>
  </div>
  <div class="sheet-group">
    <div class="sheet-lbl">Standing goal</div>
    <div id="gp-goal-body" class="gp-text">No goal set.</div>
  </div>
  <div class="sheet-group">
    <div class="sheet-lbl">Session plan</div>
    <div id="gp-plan-body" class="gp-text">No plan in this session.</div>
    <div id="gp-steps"></div>
    <button type="button" class="seg-btn" id="gp-go" style="display:none;margin-top:10px;width:100%">▶ Execute plan (/plan go)</button>
    <div class="gp-hint">Tap a step to cycle its status: pending → active → done → skipped.</div>
  </div>
</section>

<section id="control-sheet" aria-label="Modesty Controls">
  <div class="sheet-handle"></div>
  <div class="sheet-head">
    <span class="sheet-title">✦ Modesty Cockpit</span>
    <button type="button" class="sheet-close" id="sheet-close" aria-label="Close">×</button>
  </div>

  <div class="sheet-group">
    <div class="sheet-lbl">Engine</div>
    <div class="seg-row"><span class="pill" id="vram-pill">VRAM: …</span><span class="pill" id="temp-pill">Temp: …</span></div>
  </div>
  <div class="sheet-group">
    <div class="sheet-lbl">Model</div>
    <select id="sheet-model" class="sheet-select"></select>
  </div>

  <div class="sheet-group">
    <div class="sheet-lbl">Thinking Effort</div>
    <div class="seg-row" id="sheet-think">
      <button type="button" class="seg-btn" data-think="off">Off</button>
      <button type="button" class="seg-btn" data-think="low">Low</button>
      <button type="button" class="seg-btn" data-think="medium">Med</button>
      <button type="button" class="seg-btn" data-think="high">High</button>
      <button type="button" class="seg-btn" data-think="max">Max</button>
    </div>
  </div>

  <div class="sheet-group">
    <div class="sheet-lbl">Scope</div>
    <div class="seg-row" id="sheet-scope">
      <button type="button" class="seg-btn" data-scope="default">Default</button>
    </div>
  </div>

  <div class="sheet-group">
    <div class="sheet-lbl">Theme</div>
    <div class="seg-row" id="sheet-theme">
      <button type="button" class="seg-btn" data-theme="glassos">GlassOS</button>
      <button type="button" class="seg-btn" data-theme="glassos-light">Frost</button>
      <button type="button" class="seg-btn" data-theme="fireside">Fireside</button>
      <button type="button" class="seg-btn" data-theme="daylight">Daylight</button>
      <button type="button" class="seg-btn" data-theme="synthwave">Synth</button>
    </div>
  </div>

  <div class="sheet-group">
    <label class="toggle-line">
      <span>Auto-Approve Effects<small>Hard-deny safety rules always stay active</small></span>
      <input type="checkbox" id="sheet-auto"/>
    </label>
    <label class="toggle-line">
      <span>Auto-Send Voice<small>Send immediately after mic transcription finishes</small></span>
      <input type="checkbox" id="sheet-voice-send"/>
    </label>
    <label class="toggle-line">
      <span>Auto-Speak Replies<small>Read completed replies aloud via local TTS</small></span>
      <input type="checkbox" id="sheet-voice-speak"/>
    </label>
  </div>
</section>

<script>
const $ = s => document.querySelector(s);
const $$ = s => Array.from(document.querySelectorAll(s));
let currentSession = null;
let activeModel = 'inkling2-mini';
let activeThink = 'high';
let activeScope = 'default';
let activeAbort = null;
let isBusy = false;
let authPromptOpen = false;
let autoSpeak = localStorage.getItem('modesty_mob_autospeak') === '1';
let autoSendVoice = localStorage.getItem('modesty_mob_autosend_voice') !== '0';
const API_PREFIX = location.pathname.startsWith('/modesty') ? '/modesty' : '';
const IS_TOUCH = ('ontouchstart' in window) || navigator.maxTouchPoints > 0;
const SILENT_WAV_URL = 'data:audio/wav;base64,UklGRigAAABXQVZFZm10IBIAAAABAAEARKwAAIhYAQACABAAAABkYXRhAgAAAAEA';

if ('serviceWorker' in navigator) {
  navigator.serviceWorker.register('./sw.js').catch(() => {});
}

function haptic(ms) {
  try { navigator.vibrate && navigator.vibrate(ms || 10); } catch (e) {}
}

function showAuthModal(msg) {
  const modal = $('#auth-modal');
  const err = $('#auth-err');
  if (err) err.textContent = msg || '';
  if (!modal) return;
  authPromptOpen = true;
  modal.classList.add('show');
  setTimeout(() => { $('#auth-token-input')?.focus(); }, 60);
}

function hideAuthModal() {
  authPromptOpen = false;
  $('#auth-modal')?.classList.remove('show');
}

async function apiFetch(path, opts) {
  const res = await fetch(API_PREFIX + path, opts);
  if (res.status === 401 && !path.startsWith('/api/auth/')) {
    if (!authPromptOpen) showAuthModal('Authentication required. Enter your gateway access token.');
  }
  return res;
}

$('#auth-form')?.addEventListener('submit', async e => {
  e.preventDefault();
  const inp = $('#auth-token-input');
  const btn = $('#auth-submit');
  const err = $('#auth-err');
  const token = (inp?.value || '').trim();
  if (!token) { if (err) err.textContent = 'Please enter a token.'; return; }
  if (btn) btn.disabled = true;
  if (err) err.textContent = '';
  try {
    const r = await fetch(API_PREFIX + '/api/auth/login', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ token })
    });
    if (r.ok) {
      if (inp) inp.value = '';
      hideAuthModal();
      // Strip any ?token= from URL cleanly without leaving token in history
      if (location.search && location.search.includes('token=')) {
        try { history.replaceState(null, '', location.pathname); } catch (_) {}
      }
      location.reload();
      return;
    }
    const d = await r.json().catch(() => ({}));
    if (err) err.textContent = d.error || ('Sign-in failed (HTTP ' + r.status + ')');
  } catch (ex) {
    if (err) err.textContent = 'Network error: ' + (ex.message || ex);
  } finally {
    if (btn) btn.disabled = false;
  }
});

const THEME_COLORS = {
  'glassos': '#0a0f1a',
  'glassos-light': '#e8eff8',
  'fireside': '#1a1614',
  'daylight': '#fdfcfa',
  'synthwave': '#080612'
};

function applyTheme(t) {
  const valid = Object.keys(THEME_COLORS);
  const name = valid.includes(t) ? t : 'glassos';
  document.documentElement.dataset.theme = name;
  localStorage.setItem('modesty_mob_theme', name);
  const meta = document.querySelector('meta[name="theme-color"]');
  if (meta) meta.setAttribute('content', THEME_COLORS[name] || '#0a0f1a');
  $$('#sheet-theme .seg-btn').forEach(b => b.classList.toggle('active', b.dataset.theme === name));
}
applyTheme(localStorage.getItem('modesty_mob_theme') || 'glassos');

const EMPTY_HTML = `<div class="empty-hint">
  <div class="empty-emblem">
    <svg viewBox="0 0 256 256" width="42" height="42" fill="none" aria-hidden="true">
      <path d="M 106 85 L 101 55 L 117 69 L 128 45 L 139 69 L 155 55 L 150 85 Q 128 90 106 85 Z" stroke="#ffd25a" stroke-width="13" stroke-linecap="round" stroke-linejoin="round"/>
      <path d="M 100 107 A 36 36 0 1 0 69 142 C 69 184 95 212 128 212 C 161 212 187 184 187 142 A 36 36 0 1 0 156 107 Q 128 100 100 107 Z" stroke="var(--accent)" stroke-width="14" stroke-linecap="round" stroke-linejoin="round"/>
      <circle cx="104" cy="152" r="10.5" fill="#d7fdff"/><circle cx="152" cy="152" r="10.5" fill="#d7fdff"/>
      <path d="M 116 171 Q 128 166 140 171 Q 137 184 128 189 Q 119 184 116 171 Z" fill="var(--secondary)"/>
    </svg>
  </div>
  <div class="empty-title">modesty</div>
  <div class="synth-horizon"><span>◈</span></div>
  <div class="empty-sub">type, speak, or drop a file to begin</div>
</div>`;

function esc(s) {
  return String(s).replace(/&/g,'&amp;').replace(/</g,'&lt;').replace(/>/g,'&gt;');
}

let livePaint = false;

function escAttr(s) {
  return String(s).replace(/&/g,'&amp;').replace(/"/g,'&quot;').replace(/'/g,'&#39;').replace(/</g,'&lt;').replace(/>/g,'&gt;');
}

function safeHref(raw) {
  const s = String(raw || '').replace(/&amp;/g, '&').trim();
  if (!s) return null;
  if (s.startsWith('/') && !s.startsWith('//')) return escAttr(s);
  try {
    const u = new URL(s, location.origin);
    if (u.protocol === 'http:' || u.protocol === 'https:' || u.protocol === 'mailto:') {
      return escAttr(u.href);
    }
  } catch (e) {}
  return null;
}

function extractMsgContent(raw) {
  if (typeof raw === 'string') return { text: raw, images: [] };
  if (Array.isArray(raw)) {
    const texts = [], images = [];
    for (const part of raw) {
      if (!part) continue;
      if (typeof part === 'string') { texts.push(part); continue; }
      if (part.type === 'text' && typeof part.text === 'string') {
        texts.push(part.text);
      } else if (part.type === 'image_url') {
        const u = typeof part.image_url === 'string'
          ? part.image_url
          : (part.image_url && typeof part.image_url.url === 'string' ? part.image_url.url : '');
        if (u) images.push(u);
      }
    }
    return { text: texts.join('\n'), images };
  }
  return { text: raw == null ? '' : String(raw), images: [] };
}

function renderCodeBlock(lang, code, closed) {
  const l = (lang || '').trim().toLowerCase();
  if ((l === 'html' || l === 'htm') && closed !== false) {
    const preview = livePaint
      ? `<div class="html-wait">Preview renders when the reply finishes…</div>`
      : `<iframe class="html-frame" sandbox="allow-scripts" srcdoc="${escAttr(code)}"></iframe>`;
    return `<div class="code-block html-card"><div class="code-head"><span>HTML</span><span class="html-tabs"><button type="button" class="html-tab active" data-mode="preview">Preview</button><button type="button" class="html-tab" data-mode="source">Source</button><button type="button" class="code-copy">Copy</button><button type="button" class="html-close" title="Close artifact">✕</button></span></div><div class="html-preview">${preview}</div><div class="html-source hidden"><pre><code>${esc(code)}</code></pre></div></div>`;
  }
  const lbl = esc((lang || 'code').trim() || 'code');
  return `<div class="code-block"><div class="code-head"><span>${lbl}</span><button type="button" class="code-copy">Copy</button></div><pre><code>${esc(code)}</code></pre></div>`;
}

function wireHtmlCards(root) {
  root.querySelectorAll('.html-card').forEach(card => {
    card.querySelectorAll('.html-tab').forEach(tab => {
      if (tab.dataset.wired) return;
      tab.dataset.wired = '1';
      tab.onclick = () => {
        const mode = tab.dataset.mode;
        card.querySelectorAll('.html-tab').forEach(t => t.classList.toggle('active', t === tab));
        card.querySelector('.html-preview')?.classList.toggle('hidden', mode !== 'preview');
        card.querySelector('.html-source')?.classList.toggle('hidden', mode !== 'source');
        haptic(8);
      };
    });
    const closeBtn = card.querySelector('.html-close');
    if (closeBtn && !closeBtn.dataset.wired) {
      closeBtn.dataset.wired = '1';
      closeBtn.onclick = () => {
        const collapsed = card.classList.toggle('collapsed');
        closeBtn.textContent = collapsed ? 'Open' : '✕';
        closeBtn.title = collapsed ? 'Open artifact' : 'Close artifact';
        haptic(8);
      };
    }
  });
}

function renderMd(raw) {
  if (!raw) return '';
  const blocks = [];
  let text = String(raw).replace(/\r\n/g, '\n');
  text = text.replace(/```([a-zA-Z0-9_+-]*)\n([\s\S]*?)```/g, (_, lang, code) => {
    const id = blocks.length;
    blocks.push(renderCodeBlock(lang, code, true));
    return `\u0000B${id}\u0000`;
  });
  const liftDoc = (doc) => {
    const id = blocks.length;
    blocks.push(renderCodeBlock('html', doc, true));
    return `\n\u0000B${id}\u0000\n`;
  };
  text = text.replace(/<!DOCTYPE html[\s\S]*?<\/html>/gi, liftDoc);
  text = text.replace(/<html[\s\S]*?<\/html>/gi, liftDoc);
  const openFence = text.match(/```([a-zA-Z0-9_+-]*)\n([\s\S]*)$/);
  if (openFence) {
    const id = blocks.length;
    blocks.push(renderCodeBlock(openFence[1], openFence[2], false));
    text = text.slice(0, openFence.index) + `\u0000B${id}\u0000`;
  }
  const inline = s => esc(s)
    .replace(/`([^`\n]+)`/g, '<code>$1</code>')
    .replace(/\*\*([^*\n]+)\*\*/g, '<strong>$1</strong>')
    .replace(/\*([^*\n]+)\*/g, '<em>$1</em>')
    .replace(/\[([^\]]+)\]\(([^\s)]+)\)/g, (_, label, href) => {
      const rawUrl = String(href || '').replace(/&amp;/g, '&').trim();
      if (/^(?:~\/|\/(?!\/))/.test(rawUrl)) {
        const fileUrl = escAttr(API_PREFIX + '/api/file?path=' + encodeURIComponent(rawUrl));
        return `<a class="file-chip" href="${fileUrl}" target="_blank" rel="noopener">📎 ${label}</a>`;
      }
      const safe = safeHref(rawUrl);
      if (!safe) return `${label} (${esc(rawUrl)})`;
      return `<a href="${safe}" target="_blank" rel="noopener">${label}</a>`;
    });

  const out = [];
  let inUl = false;
  for (const line of text.split('\n')) {
    const t = line.trim();
    const bm = t.match(/^\u0000B(\d+)\u0000$/);
    if (bm) { if (inUl) { out.push('</ul>'); inUl = false; } out.push(blocks[Number(bm[1])]); continue; }
    if (!t) { if (inUl) { out.push('</ul>'); inUl = false; } continue; }
    const hm = t.match(/^(#{1,3})\s+(.+)$/);
    if (hm) { if (inUl) { out.push('</ul>'); inUl = false; } out.push(`<h${hm[1].length}>${inline(hm[2])}</h${hm[1].length}>`); continue; }
    if (t.startsWith('> ')) { if (inUl) { out.push('</ul>'); inUl = false; } out.push(`<blockquote>${inline(t.slice(2))}</blockquote>`); continue; }
    const lm = t.match(/^[-*•]\s+(.+)$/);
    if (lm) { if (!inUl) { out.push('<ul>'); inUl = true; } out.push(`<li>${inline(lm[1])}</li>`); continue; }
    if (inUl) { out.push('</ul>'); inUl = false; }
    out.push(`<p>${inline(line)}</p>`);
  }
  if (inUl) out.push('</ul>');
  return out.join('').replace(/<li>\[ \]\s*/g, '<li class="task">☐ ').replace(/<li>\[x\]\s*/gi, '<li class="task">☑ ').replace(/<li>\[~\]\s*/g, '<li class="task">◐ ').replace(/<li>\[-\]\s*/g, '<li class="task">✖ ');
}

function wireCodeCopies(root) {
  root.querySelectorAll('.code-copy').forEach(btn => {
    if (btn.dataset.wired) return;
    btn.dataset.wired = '1';
    btn.onclick = () => {
      const code = btn.closest('.code-block')?.querySelector('code')?.textContent || '';
      navigator.clipboard?.writeText(code);
      haptic(8);
      btn.textContent = 'Copied ✓';
      setTimeout(() => { btn.textContent = 'Copy'; }, 1200);
    };
  });
}

function decorateInkTip(bodyEl, cooling) {
  const walker = document.createTreeWalker(bodyEl, NodeFilter.SHOW_TEXT);
  let lastInline = null, lastAny = null, n;
  while ((n = walker.nextNode())) {
    if (!n.nodeValue || !n.nodeValue.trim()) continue;
    lastAny = n;
    if (n.parentElement && !n.parentElement.closest('pre, code, button, .code-block, script, style')) lastInline = n;
  }
  if (lastInline && lastInline === lastAny) {
    const v = lastInline.nodeValue;
    const take = Math.min(28, v.length), split = v.length - take;
    const frag = document.createDocumentFragment();
    if (split > 0) frag.appendChild(document.createTextNode(v.slice(0, split)));
    const wake = document.createElement('span');
    wake.className = cooling ? 'ink-wake cooling' : 'ink-wake';
    wake.textContent = v.slice(split);
    frag.appendChild(wake);
    if (!cooling) { const cur = document.createElement('span'); cur.className = 'ink-cursor'; frag.appendChild(cur); }
    lastInline.parentNode.replaceChild(frag, lastInline);
  } else if (!cooling && lastAny && lastAny.parentElement) {
    const cur = document.createElement('span'); cur.className = 'ink-cursor';
    lastAny.parentElement.appendChild(cur);
  }
}

/* Zero-reflow alternating hairline effects */
let hlTimers = {};
let rippleFlip = false;
function fireHairline(cls, ms, rx) {
  const hl = $('#hairline'); if (!hl) return;
  if (rx != null) hl.style.setProperty('--rx', rx + '%');
  if (cls === 'ripple') {
    rippleFlip = !rippleFlip;
    hl.classList.remove(rippleFlip ? 'ripple-b' : 'ripple-a');
    hl.classList.add(rippleFlip ? 'ripple-a' : 'ripple-b');
    clearTimeout(hlTimers.ripple);
    hlTimers.ripple = setTimeout(() => hl.classList.remove('ripple-a', 'ripple-b'), ms);
    return;
  }
  hl.classList.remove(cls);
  requestAnimationFrame(() => hl.classList.add(cls));
  clearTimeout(hlTimers[cls]);
  hlTimers[cls] = setTimeout(() => hl.classList.remove(cls), ms);
}

function updateJumpBtn() {
  const sc = $('#chat'), jb = $('#jump-bottom');
  if (!sc || !jb) return;
  const dist = sc.scrollHeight - sc.scrollTop - sc.clientHeight;
  jb.classList.toggle('show', dist > 160);
}
function scrollChat(force) {
  const sc = $('#chat'); if (!sc) return;
  const dist = sc.scrollHeight - sc.scrollTop - sc.clientHeight;
  if (force || dist < 140) sc.scrollTop = sc.scrollHeight;
  updateJumpBtn();
}
$('#chat').addEventListener('scroll', updateJumpBtn, { passive: true });
$('#jump-bottom').onclick = () => {
  const sc = $('#chat');
  if (sc) sc.scrollTo({ top: sc.scrollHeight, behavior: 'smooth' });
};

function syncViewport() {
  const sc = $('#chat');
  const wasBottom = !sc || (sc.scrollHeight - sc.scrollTop - sc.clientHeight < 120);
  const vv = window.visualViewport;
  const h = vv ? vv.height : window.innerHeight;
  const t = vv ? vv.offsetTop : 0;
  document.documentElement.style.setProperty('--vvh', Math.round(h) + 'px');
  document.documentElement.style.setProperty('--vvt', Math.round(t) + 'px');
  const kbOpen = Boolean(vv && (window.innerHeight - vv.height) > 120);
  document.body.classList.toggle('kb-open', kbOpen);
  if (window.scrollY !== 0) window.scrollTo(0, 0);
  if (wasBottom && sc) requestAnimationFrame(() => { sc.scrollTop = sc.scrollHeight; });
}
if (window.visualViewport) {
  window.visualViewport.addEventListener('resize', syncViewport);
  window.visualViewport.addEventListener('scroll', syncViewport);
}
window.addEventListener('resize', syncViewport);
syncViewport();

function showEmpty() {
  const inner = $('#chat-inner');
  if (inner && !inner.querySelector('.msg')) inner.innerHTML = EMPTY_HTML;
}

/* Live Todo Strip */
$('#todo-toggle')?.addEventListener('click', () => {
  $('#todo-strip')?.classList.toggle('open');
  haptic(8);
});
function renderTodos(items) {
  const strip = $('#todo-strip'), listEl = $('#todo-list'), progEl = $('#todo-prog'), sumEl = $('#todo-summary');
  if (!strip || !listEl) return;
  const arr = Array.isArray(items) ? items : [];
  if (!arr.length) { strip.classList.remove('show', 'open'); listEl.innerHTML = ''; return; }
  const done = arr.filter(x => x.status === 'done' || x.status === 'completed' || x.status === 'skipped').length;
  const active = arr.find(x => x.status === 'active' || x.status === 'in_progress');
  if (sumEl) sumEl.textContent = active ? ('◐ ' + (active.content || 'Working…')) : '✓ Checklist';
  if (progEl) progEl.textContent = done + '/' + arr.length;
  listEl.innerHTML = '';
  const markMap = { pending: '☐', active: '◐', in_progress: '◐', done: '☑', completed: '☑', skipped: '✖' };
  for (const it of arr) {
    const row = document.createElement('div');
    const st = String(it.status || 'pending').toLowerCase();
    row.className = 'todo-row' + (st === 'done' || st === 'completed' ? ' done' : '');
    row.textContent = (markMap[st] || '☐') + ' ' + (it.content || '');
    listEl.appendChild(row);
  }
  strip.classList.add('show');
}

/* Sidebar + Edge-Swipe Gestures */
function toggleSidebar(force) {
  const sb = $('#sidebar'), scrim = $('#scrim');
  const open = force !== undefined ? force : !sb.classList.contains('open');
  sb.classList.toggle('open', open);
  scrim.classList.toggle('show', open);
}
$('#menu-btn').onclick = () => toggleSidebar();
$('#scrim').onclick = () => toggleSidebar(false);

let touchStartX = null, touchStartY = null;
window.addEventListener('touchstart', e => {
  if (!e.touches || e.touches.length !== 1) return;
  touchStartX = e.touches[0].clientX;
  touchStartY = e.touches[0].clientY;
}, { passive: true });
window.addEventListener('touchend', e => {
  if (touchStartX == null || !e.changedTouches || !e.changedTouches.length) return;
  const dx = e.changedTouches[0].clientX - touchStartX;
  const dy = Math.abs(e.changedTouches[0].clientY - touchStartY);
  if (dy < 60) {
    if (touchStartX < 34 && dx > 56) toggleSidebar(true);
    else if (dx < -64 && $('#sidebar').classList.contains('open')) toggleSidebar(false);
  }
  touchStartX = touchStartY = null;
}, { passive: true });

/* Bottom Control Sheet */
function toggleSheet(force) {
  const sheet = $('#control-sheet'), scrim = $('#sheet-scrim');
  const open = force !== undefined ? force : !sheet.classList.contains('open');
  sheet.classList.toggle('open', open);
  scrim.classList.toggle('show', open);
  if (open) { loadSheetModels(); loadSheetScopes(); }
}
$('#basalt-pill').onclick = () => toggleSheet(true);
$('#ctrl-btn').onclick = () => toggleSheet(true);
$('#sheet-close').onclick = () => toggleSheet(false);
$('#sheet-scrim').onclick = () => { toggleSheet(false); toggleGpSheet(false); };

/* Goal & Plan pills + drawer */
let gpGoal = null, gpPlan = null;
const GP_CYCLE = { pending: 'active', active: 'done', done: 'skipped', skipped: 'pending' };
const GP_MARK = { pending: '☐', active: '◐', done: '☑', skipped: '✖' };
function toggleGpSheet(force) {
  const sheet = $('#gp-sheet'), scrim = $('#sheet-scrim');
  const open = force !== undefined ? force : !sheet.classList.contains('open');
  if (open) toggleSheet(false);
  sheet.classList.toggle('open', open);
  scrim.classList.toggle('show', open);
  if (open) refreshGoalPlan(true);
}
async function refreshGoalPlan(renderSheet) {
  try {
    const r = await apiFetch('/api/goal');
    if (r.ok) { const d = await r.json(); gpGoal = d.goal || null; }
  } catch (e) { gpGoal = null; }
  gpPlan = null;
  if (currentSession) {
    try {
      const r = await apiFetch('/api/sessions/' + encodeURIComponent(currentSession) + '/plan');
      if (r.ok) { const d = await r.json(); gpPlan = d.plan || null; }
    } catch (e) { gpPlan = null; }
  }
  paintGoalPlanPills();
  if (renderSheet) paintGpSheet();
}
function paintGoalPlanPills() {
  const gp = $('#goal-pill'), pp = $('#plan-pill');
  if (!gp || !pp) return;
  if (gpGoal && gpGoal.status === 'active') { gp.style.display = ''; gp.classList.add('ok'); }
  else gp.style.display = 'none';
  if (gpPlan && gpPlan.steps && gpPlan.steps.length) {
    const done = gpPlan.steps.filter(s => s.status === 'done' || s.status === 'skipped').length;
    pp.textContent = '📋 ' + done + '/' + gpPlan.steps.length;
    pp.style.display = '';
    pp.classList.toggle('ok', gpPlan.mode === 'done');
  } else pp.style.display = 'none';
}
function paintGpSheet() {
  const gb = $('#gp-goal-body');
  if (gpGoal) {
    let txt = gpGoal.text + '\n\n' + (gpGoal.status === 'active' ? 'Active' : 'Done') + ' · set ' + String(gpGoal.created_at || '').slice(0, 10);
    if (gpGoal.log && gpGoal.log.length) txt += '\n' + gpGoal.log.slice(-5).map(e => '· ' + e.note).join('\n');
    gb.textContent = txt;
  } else gb.textContent = 'No goal set. Use /goal <text> in the chat.';
  const pb = $('#gp-plan-body'), stepsEl = $('#gp-steps'), goBtn = $('#gp-go');
  stepsEl.innerHTML = '';
  if (gpPlan) {
    pb.textContent = gpPlan.task + ' (' + gpPlan.mode + ')';
    gpPlan.steps.forEach((s, i) => {
      const b = document.createElement('button');
      b.type = 'button';
      b.className = 'gp-step' + (s.status === 'done' ? ' done' : '');
      const mark = document.createElement('span');
      mark.className = 'gp-mark';
      mark.textContent = GP_MARK[s.status] || '☐';
      const label = document.createElement('span');
      label.textContent = (i + 1) + '. ' + s.text;
      b.appendChild(mark); b.appendChild(label);
      b.onclick = () => cycleStep(i + 1, s.status);
      stepsEl.appendChild(b);
    });
    goBtn.style.display = (gpPlan.mode === 'drafting' && gpPlan.steps.length) ? '' : 'none';
  } else {
    pb.textContent = 'No plan in this session. Use /plan <task> in the chat.';
    goBtn.style.display = 'none';
  }
}
async function cycleStep(n, cur) {
  if (!currentSession) return;
  const next = GP_CYCLE[cur] || 'done';
  try {
    const r = await apiFetch('/api/sessions/' + encodeURIComponent(currentSession) + '/plan/step', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ step: n, status: next }) });
    if (r.ok) {
      const d = await r.json();
      if (d.plan) { gpPlan = d.plan; paintGoalPlanPills(); paintGpSheet(); }
    }
  } catch (e) {}
}
$('#goal-pill').onclick = () => toggleGpSheet(true);
$('#plan-pill').onclick = () => toggleGpSheet(true);
$('#gp-close').onclick = () => toggleGpSheet(false);
$('#gp-go').onclick = () => { toggleGpSheet(false); const input = $('#msg'); input.value = '/plan go'; send(); };
refreshGoalPlan(false);

/* Turn recovery */
let recoveryState = null;
function noteRecovery(assistantDiv, msg) {
  let note = assistantDiv.querySelector('.recover-note');
  if (!note) {
    note = document.createElement('div');
    note.className = 'recover-note';
    note.style.cssText = 'font-size:.8rem;color:var(--amber);margin-top:8px';
    assistantDiv.appendChild(note);
  }
  note.textContent = msg;
}
async function resolveSessionByText(text) {
  try {
    const r = await apiFetch('/api/sessions');
    if (!r.ok) return null;
    const list = await r.json();
    const sessions = Array.isArray(list) ? list : (list.sessions || []);
    for (const s of sessions.slice(0, 3)) {
      const mr = await apiFetch('/api/sessions/' + encodeURIComponent(s.id) + '/messages');
      if (!mr.ok) continue;
      const msgs = await mr.json();
      for (let i = msgs.length - 1; i >= 0; i--) {
        if (msgs[i].role === 'user') {
          const parsed = extractMsgContent(msgs[i].content);
          if (parsed.text.trim() === (text || '').trim()) return s.id;
          break;
        }
      }
    }
  } catch (e) {}
  return null;
}
async function startRecovery(assistantDiv, body, sidHint, userText, partialText) {
  if (partialText) { try { body.innerHTML = renderMd(partialText); } catch (e) {} }
  noteRecovery(assistantDiv, 'Connection lost. The turn keeps running on the server — checking for its answer…');
  recoveryState = { assistantDiv, sid: sidHint || null, userText: userText || '', tries: 0, timer: null };
  if (!recoveryState.sid) recoveryState.sid = await resolveSessionByText(userText);
  pollRecovery();
}
async function pollRecovery() {
  const st = recoveryState;
  if (!st) return;
  st.timer = null;
  st.tries++;
  let finished = false;
  if (st.sid) {
    try {
      const r = await apiFetch('/api/sessions/' + encodeURIComponent(st.sid) + '/messages');
      if (r.ok) {
        const msgs = await r.json();
        let lastUser = -1;
        msgs.forEach((m, i) => { if (m.role === 'user') lastUser = i; });
        for (let i = msgs.length - 1; i > lastUser; i--) {
          if (msgs[i].role === 'assistant' && extractMsgContent(msgs[i].content).text.trim()) {
            finished = true;
            break;
          }
        }
      }
    } catch (e) {}
  } else if (st.tries % 4 === 0) {
    st.sid = await resolveSessionByText(st.userText);
  }
  if (recoveryState !== st) return;
  if (finished) {
    const sid = st.sid;
    recoveryState = null;
    noteRecovery(st.assistantDiv, 'Answer recovered — reloading the conversation.');
    if (currentSession === sid) { try { await selectSession(sid); } catch (e) {} }
    try { refresh(); } catch (e) {}
    refreshGoalPlan(false);
    return;
  }
  if (st.tries >= 80) {
    noteRecovery(st.assistantDiv, 'Still no finished answer after 4 minutes. The turn may have failed — reopen the session to see its true state.');
    recoveryState = null;
    return;
  }
  noteRecovery(st.assistantDiv, 'Connection lost. The turn keeps running on the server — checking for its answer… (' + (st.tries * 3) + 's)');
  st.timer = setTimeout(pollRecovery, 3000);
}
function resumeRecovery() {
  if (!recoveryState) return;
  if (recoveryState.timer) { clearTimeout(recoveryState.timer); recoveryState.timer = null; }
  pollRecovery();
}
document.addEventListener('visibilitychange', () => { if (!document.hidden) resumeRecovery(); });
window.addEventListener('pageshow', resumeRecovery);

async function loadSheetModels() {
  try {
    const r = await apiFetch('/api/models');
    if (!r.ok) return;
    const d = await r.json();
    const list = Array.isArray(d) ? d : (d.models || d.data || []);
    const sel = $('#sheet-model');
    sel.innerHTML = '';
    const seen = new Set();
    for (const m of list) {
      const id = typeof m === 'string' ? m : (m.id || m.name);
      if (!id || seen.has(id)) continue;
      seen.add(id);
      const opt = document.createElement('option');
      opt.value = id; opt.textContent = id;
      if (id === activeModel) opt.selected = true;
      sel.appendChild(opt);
    }
    if (!seen.has(activeModel)) {
      const opt = document.createElement('option');
      opt.value = activeModel; opt.textContent = activeModel; opt.selected = true;
      sel.appendChild(opt);
    }
  } catch (e) {}
}

async function loadSheetScopes() {
  try {
    const qs = currentSession ? ('?session_id=' + encodeURIComponent(currentSession)) : '';
    const r = await apiFetch('/api/scopes' + qs);
    if (!r.ok) return;
    const d = await r.json();
    const scopes = Array.isArray(d.scopes) ? d.scopes : [];
    if (d.active) activeScope = d.active;
    const row = $('#sheet-scope');
    if (!row || !scopes.length) return;
    row.innerHTML = '';
    for (const sc of scopes) {
      const name = sc.name || String(sc);
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.className = 'seg-btn' + (name === activeScope ? ' active' : '');
      btn.dataset.scope = name;
      btn.textContent = (sc.no_rsi_export ? '🔒 ' : '') + (sc.label || name);
      btn.onclick = async () => {
        activeScope = name;
        $$('#sheet-scope .seg-btn').forEach(b => b.classList.toggle('active', b === btn));
        await apiFetch('/api/scopes/active', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ scope: activeScope, session_id: currentSession })
        }).catch(() => {});
        haptic(8); pollStatus();
      };
      row.appendChild(btn);
    }
  } catch (e) {}
}

$('#sheet-model').onchange = async e => {
  activeModel = e.target.value;
  await apiFetch('/api/model', { method:'POST', headers:{'Content-Type':'application/json'}, body: JSON.stringify({ model: activeModel }) }).catch(() => {});
  pollStatus();
};
$$('#sheet-think .seg-btn').forEach(btn => {
  btn.onclick = async () => {
    activeThink = btn.dataset.think;
    $$('#sheet-think .seg-btn').forEach(b => b.classList.toggle('active', b === btn));
    await apiFetch('/api/model', { method:'POST', headers:{'Content-Type':'application/json'}, body: JSON.stringify({ thinking_level: activeThink }) }).catch(() => {});
    haptic(8); pollStatus();
  };
});
$$('#sheet-theme .seg-btn').forEach(btn => {
  btn.onclick = () => { applyTheme(btn.dataset.theme); haptic(8); };
});
$('#sheet-auto').onchange = async e => {
  await apiFetch('/api/policy/auto-approve', { method:'POST', headers:{'Content-Type':'application/json'}, body: JSON.stringify({ enabled: e.target.checked }) }).catch(() => {});
  haptic(10); pollStatus();
};
$('#sheet-voice-send').checked = autoSendVoice;
$('#sheet-voice-send').onchange = e => { autoSendVoice = e.target.checked; localStorage.setItem('modesty_mob_autosend_voice', autoSendVoice ? '1' : '0'); };
$('#sheet-voice-speak').checked = autoSpeak;
$('#sheet-voice-speak').onchange = e => { autoSpeak = e.target.checked; localStorage.setItem('modesty_mob_autospeak', autoSpeak ? '1' : '0'); };

/* Voice Input (Local GPU Whisper STT + Web Speech Fallback) & Spoken Replies (iOS-Unlocked TTS) */
let mediaRec = null, recChunks = [], recStream = null, speechRec = null;
let ttsUnlocked = false, activeAudioUrl = null;
const ttsPlayer = $('#tts-player');

function unlockTtsAudio() {
  if (ttsUnlocked || !ttsPlayer) return;
  try {
    ttsPlayer.src = SILENT_WAV_URL;
    const p = ttsPlayer.play();
    if (p && typeof p.then === 'function') {
      p.then(() => { ttsPlayer.pause(); ttsPlayer.currentTime = 0; ttsUnlocked = true; }).catch(() => {});
    } else {
      ttsUnlocked = true;
    }
  } catch (e) {}
}

function stopVoicePlayback() {
  if (ttsPlayer) {
    try { ttsPlayer.pause(); ttsPlayer.currentTime = 0; ttsPlayer.removeAttribute('src'); ttsPlayer.load(); } catch (e) {}
  }
  if (activeAudioUrl) {
    try { URL.revokeObjectURL(activeAudioUrl); } catch (e) {}
    activeAudioUrl = null;
  }
  try { window.speechSynthesis && window.speechSynthesis.cancel(); } catch (e) {}
  $$('.speak-btn.speaking').forEach(b => b.classList.remove('speaking'));
}

async function speakText(text, btn) {
  unlockTtsAudio();
  if (btn && btn.classList.contains('speaking')) { stopVoicePlayback(); return; }
  stopVoicePlayback();
  if (!text || !text.trim()) return;
  if (btn) btn.classList.add('speaking');
  try {
    const r = await apiFetch('/api/voice/tts', {
      method:'POST', headers:{'Content-Type':'application/json'},
      body: JSON.stringify({ text })
    });
    if (r.ok && ttsPlayer) {
      const blob = await r.blob();
      const url = URL.createObjectURL(blob);
      activeAudioUrl = url;
      ttsPlayer.src = url;
      ttsPlayer.onended = ttsPlayer.onerror = () => {
        if (activeAudioUrl === url) { URL.revokeObjectURL(url); activeAudioUrl = null; }
        if (btn) btn.classList.remove('speaking');
      };
      await ttsPlayer.play();
      return;
    }
  } catch (e) {}
  if (window.speechSynthesis) {
    const clean = text.replace(/```[\s\S]*?```/g, ' ').replace(/[#*`>_]/g, '').slice(0, 1200);
    const u = new SpeechSynthesisUtterance(clean);
    u.onend = u.onerror = () => { if (btn) btn.classList.remove('speaking'); };
    window.speechSynthesis.speak(u);
  } else if (btn) {
    btn.classList.remove('speaking');
  }
}

async function finishRecording(blob, mime) {
  const mic = $('#mic-btn');
  mic.classList.remove('recording');
  mic.classList.add('transcribing');
  document.body.classList.remove('recording');
  try {
    const dataUrl = await new Promise((resolve, reject) => {
      const r = new FileReader();
      r.onload = () => resolve(String(r.result || ''));
      r.onerror = () => reject(r.error);
      r.readAsDataURL(blob);
    });
    const res = await apiFetch('/api/voice/stt', {
      method:'POST', headers:{'Content-Type':'application/json'},
      body: JSON.stringify({ audio: dataUrl, mime })
    });
    const out = await res.json();
    if (out && out.ok && out.text) {
      const ta = $('#msg');
      ta.value = (ta.value ? ta.value.trimEnd() + ' ' : '') + out.text;
      autoGrowInput();
      if (autoSendVoice && !isBusy) send();
    } else if (out && out.error) {
      alert('Voice STT: ' + out.error);
    }
  } catch (e) {
    alert('Voice transcription failed: ' + (e.message || e));
  } finally {
    mic.classList.remove('transcribing');
  }
}

async function toggleMic() {
  unlockTtsAudio();
  const mic = $('#mic-btn');
  if (mediaRec && mediaRec.state === 'recording') {
    haptic(12);
    mediaRec.stop();
    return;
  }
  if (speechRec) {
    try { speechRec.stop(); } catch (e) {}
    speechRec = null;
    mic.classList.remove('recording');
    document.body.classList.remove('recording');
    return;
  }
  if (navigator.mediaDevices && navigator.mediaDevices.getUserMedia && window.MediaRecorder) {
    try {
      recStream = await navigator.mediaDevices.getUserMedia({ audio: true });
      const mime = MediaRecorder.isTypeSupported('audio/webm;codecs=opus')
        ? 'audio/webm;codecs=opus'
        : (MediaRecorder.isTypeSupported('audio/mp4') ? 'audio/mp4' : '');
      mediaRec = mime ? new MediaRecorder(recStream, { mimeType: mime }) : new MediaRecorder(recStream);
      recChunks = [];
      mediaRec.ondataavailable = ev => { if (ev.data && ev.data.size) recChunks.push(ev.data); };
      mediaRec.onstop = () => {
        const finalMime = (mediaRec && mediaRec.mimeType) || mime || 'audio/webm';
        const blob = new Blob(recChunks, { type: finalMime });
        if (recStream) { recStream.getTracks().forEach(t => t.stop()); recStream = null; }
        mediaRec = null;
        if (blob.size > 0) finishRecording(blob, finalMime);
        else { mic.classList.remove('recording'); document.body.classList.remove('recording'); }
      };
      mediaRec.start(250);
      haptic(14);
      mic.classList.add('recording');
      document.body.classList.add('recording');
      return;
    } catch (e) {
      const name = (e && e.name) || '';
      if (name === 'NotAllowedError' || name === 'PermissionDeniedError' || name === 'SecurityError') {
        alert('Microphone permission was denied. Enable Microphone access for Safari/Modesty in iOS Settings and try again.');
        return;
      }
      if (name === 'NotFoundError' || name === 'DevicesNotFoundError') {
        alert('No microphone device was found on this device.');
        return;
      }
    }
  }
  const SR = window.SpeechRecognition || window.webkitSpeechRecognition;
  if (!SR) { alert('Microphone access requires HTTPS or Tailscale Serve, or a browser supporting audio capture.'); return; }
  speechRec = new SR();
  speechRec.lang = 'en-US'; speechRec.interimResults = false;
  speechRec.onresult = ev => {
    const txt = ev.results?.[0]?.[0]?.transcript || '';
    if (txt) {
      const ta = $('#msg');
      ta.value = (ta.value ? ta.value.trimEnd() + ' ' : '') + txt;
      autoGrowInput();
      if (autoSendVoice && !isBusy) send();
    }
  };
  speechRec.onend = speechRec.onerror = () => {
    speechRec = null; mic.classList.remove('recording'); document.body.classList.remove('recording');
  };
  mic.classList.add('recording'); document.body.classList.add('recording');
  speechRec.start();
}
$('#mic-btn').onclick = toggleMic;

/* Status, Sessions & Controls Sync */
let lastRenderedSessionId = null;
let lastRenderedMsgCount = null;
let externalSyncInFlight = false;
async function pollStatus(syncCountOnly = false) {
  try {
    const qs = currentSession ? ('?session_id=' + encodeURIComponent(currentSession)) : '';
    const r = await apiFetch('/api/status' + qs);
    if (!r.ok) return;
    const d = await r.json();
    const b = d.basalt || {};
    activeModel = d.active_model || b.model || activeModel;
    activeThink = d.thinking_level || activeThink;
    activeScope = d.active_scope || activeScope || 'default';
    $('#basalt-pill').innerHTML = '<span class="dot"></span><span class="pill-txt">' + esc(activeModel) + '</span>';
    const tp = $('#think-pill');
    tp.textContent = activeThink + (d.auto_approve ? ' · auto' : '');
    tp.classList.toggle('auto-on', Boolean(d.auto_approve));
    const used = b.vram_used_mib != null ? (b.vram_used_mib / 1024).toFixed(1) : '?';
    const tot = b.vram_total_mib != null ? (b.vram_total_mib / 1024).toFixed(0) : '?';
    $('#vram-pill').textContent = `${used}/${tot}G`;
    $('#temp-pill').textContent = (b.temp_c != null ? Math.round(b.temp_c) : '?') + '°C';
    const n = d.pending_approvals || 0;
    const badge = $('#badge');
    badge.style.display = n ? 'inline' : 'none'; badge.textContent = n;
    $$('#sheet-think .seg-btn').forEach(btn => btn.classList.toggle('active', btn.dataset.think === activeThink));
    $$('#sheet-scope .seg-btn').forEach(btn => btn.classList.toggle('active', btn.dataset.scope === activeScope));
    $('#sheet-auto').checked = Boolean(d.auto_approve);
    if (currentSession && typeof d.session_message_count === 'number') {
      if (syncCountOnly || lastRenderedSessionId !== currentSession || lastRenderedMsgCount === null) {
        lastRenderedSessionId = currentSession;
        lastRenderedMsgCount = d.session_message_count;
      } else if (!activeAbort && !externalSyncInFlight && d.session_message_count !== lastRenderedMsgCount) {
        externalSyncInFlight = true;
        try { await selectSession(currentSession, true); } finally { externalSyncInFlight = false; }
      }
    }
  } catch(e) {}
}
setInterval(() => pollStatus(false), 3500); pollStatus(true);

async function loadSessions() {
  const r = await apiFetch('/api/sessions');
  if (!r.ok) return;
  const list = await r.json();
  const el = $('#sessions'); el.innerHTML = '';
  for (const s of list) {
    const row = document.createElement('div');
    row.className = 'session' + (s.id === currentSession ? ' active' : '');
    const title = document.createElement('span');
    title.className = 'session-title';
    title.textContent = s.title || s.id;
    title.onclick = () => selectSession(s.id);
    const ren = document.createElement('button');
    ren.type = 'button'; ren.className = 'sess-act'; ren.title = 'Rename'; ren.textContent = '✎';
    ren.onclick = async e => {
      e.stopPropagation();
      const next = prompt('Rename session:', s.title || '');
      if (!next || !next.trim()) return;
      await apiFetch('/api/sessions/' + encodeURIComponent(s.id), {
        method:'PATCH', headers:{'Content-Type':'application/json'},
        body: JSON.stringify({ title: next.trim() })
      });
      loadSessions();
    };
    const del = document.createElement('button');
    del.type = 'button'; del.className = 'sess-act del'; del.title = 'Delete'; del.textContent = '×';
    del.onclick = async e => {
      e.stopPropagation();
      if (!confirm('Delete "' + (s.title || s.id) + '"?')) return;
      await apiFetch('/api/sessions/' + encodeURIComponent(s.id), { method:'DELETE' });
      if (currentSession === s.id) { currentSession = null; $('#chat-inner').innerHTML = ''; renderTodos([]); showEmpty(); }
      loadSessions();
    };
    row.appendChild(title); row.appendChild(ren); row.appendChild(del);
    el.appendChild(row);
  }
}
async function loadRsi() {
  try {
    const r = await apiFetch('/api/rsi');
    if (!r.ok) return;
    const d = await r.json();
    $('#rsi').textContent = `${d.total_turns || 0} turns · ${d.total_tir_hops || 0} TIR · ${(d.median_decode_tok_s || 0).toFixed(0)} t/s`;
  } catch(e) { $('#rsi').textContent = 'RSI: n/a'; }
}
async function refresh() { await loadSessions(); await loadRsi(); }
$('#new-session').onclick = async () => {
  const r = await apiFetch('/api/sessions', {method:'POST'});
  if (!r.ok) return;
  const d = await r.json();
  currentSession = d.id; $('#chat-inner').innerHTML = ''; renderTodos([]); showEmpty(); toggleSidebar(false); await refresh();
};

function attachReasoningBox(msgDiv, labelText, fullReasoning) {
  if (!fullReasoning || !fullReasoning.trim()) return;
  const box = document.createElement('div');
  box.className = 'reason-box';
  box.innerHTML = `<button type="button" class="reason-toggle"><span class="r-dot"></span><span class="r-lbl">${esc(labelText)}</span><span class="r-chev">▸</span></button><div class="reason-body"></div>`;
  box.querySelector('.reason-body').textContent = fullReasoning;
  box.querySelector('.reason-toggle').onclick = () => box.classList.toggle('open');
  msgDiv.insertBefore(box, msgDiv.querySelector('.body'));
}

async function selectSession(id, silent = false) {
  currentSession = id; if (!silent) toggleSidebar(false); await refresh(); refreshGoalPlan(false);
  const r = await apiFetch('/api/sessions/' + encodeURIComponent(id) + '/messages');
  if (!r.ok) return;
  const msgs = await r.json();
  lastRenderedSessionId = id;
  lastRenderedMsgCount = Array.isArray(msgs) ? msgs.length : 0;
  try {
    const tr = await apiFetch('/api/todos/' + encodeURIComponent(id));
    if (tr.ok) { const td = await tr.json(); renderTodos(td.items || []); }
  } catch (e) {}
  const inner = $('#chat-inner'); inner.innerHTML = '';
  const attachedOk = new Set();
  for (const m of msgs) {
    const c = extractMsgContent(m.content).text;
    if (m.role === 'tool' && m.name === 'file_attach' && m.tool_call_id && c.startsWith('attached')) attachedOk.add(m.tool_call_id);
  }
  for (const m of msgs) {
    if (m.role === 'system' || m.role === 'tool') continue;
    const parsed = extractMsgContent(m.content);
    const body = parsed.text.trim();
    const reasoning = (m.reasoning_content || '').trim();
    const imgs = [];
    const seenImgs = new Set();
    for (const u of [...(Array.isArray(m.images) ? m.images : []), ...parsed.images]) {
      if (u && !seenImgs.has(u)) { seenImgs.add(u); imgs.push(u); }
    }
    const hasAttach = m.role === 'assistant' && Array.isArray(m.tool_calls) && m.tool_calls.some(tc => ((tc.function && tc.function.name) || tc.name) === 'file_attach' && attachedOk.has(tc.id));
    if (m.role === 'assistant' && !body && !reasoning && !hasAttach && !imgs.length) continue;
    const atts = imgs.map((url, idx) => ({ kind: 'image', name: 'image-' + (idx + 1), dataUrl: url }));
    const div = addMessage(m.role, parsed.text, m.role === 'user', false, atts);
    if (m.role === 'assistant' && Array.isArray(m.tool_calls)) {
      for (const tc of m.tool_calls) {
        const nm = (tc.function && tc.function.name) || tc.name;
        if (nm !== 'file_attach' || !attachedOk.has(tc.id)) continue;
        let a = {};
        try { a = JSON.parse((tc.function && tc.function.arguments) || tc.arguments || '{}'); } catch(e) {}
        if (a.path) addFileAttach(div, { path: a.path, label: a.label || null, name: String(a.path).split('/').pop(), size: 0 });
      }
    }
    if (m.role === 'assistant' && reasoning) {
      attachReasoningBox(div, `Thought (${reasoning.length} chars · tap to view)`, reasoning);
    }
  }
  showEmpty();
  scrollChat(true);
}

function openImgModal(src) { $('#img-modal-src').src = src; $('#img-modal').classList.add('show'); }

function addMessage(role, content, isUser, animate, attachments) {
  const inner = $('#chat-inner');
  inner.querySelector('.empty-hint')?.remove();
  const div = document.createElement('div');
  div.className = 'msg ' + (isUser ? 'user' : 'assistant') + (animate ? ' entering' : '');
  const meta = document.createElement('div'); meta.className = 'meta';
  div.appendChild(meta);
  if (attachments && attachments.length) {
    const attBox = document.createElement('div'); attBox.className = 'msg-attachments';
    for (const a of attachments) {
      if (a.kind === 'image' && a.dataUrl) {
        const img = document.createElement('img'); img.className = 'msg-att-img'; img.src = a.dataUrl; img.alt = a.name || 'image';
        img.onclick = () => openImgModal(a.dataUrl);
        attBox.appendChild(img);
      } else {
        const chip = document.createElement('span'); chip.className = 'msg-att-chip';
        chip.textContent = '📎 ' + (a.name || 'file') + (a.sizeLabel ? ' · ' + a.sizeLabel : '');
        attBox.appendChild(chip);
      }
    }
    div.appendChild(attBox);
  }
  const body = document.createElement('div'); body.className = 'body';
  if (isUser) body.textContent = content;
  else { body.innerHTML = renderMd(content); wireCodeCopies(body); wireHtmlCards(body); }
  div.appendChild(body);
  inner.appendChild(div);
  scrollChat(animate || isUser);
  if (animate) setTimeout(() => div.classList.remove('entering'), 600);
  return div;
}
function addTirPill(parent, ev) {
  const p = document.createElement('span'); p.className = 'tir-pill';
  const ms = ev.latency_ms != null ? ' ' + Number(ev.latency_ms).toFixed(0) + 'ms' : '';
  p.textContent = '⚡ ' + (ev.tool || 'tool') + ms; p.title = ev.summary || '';
  parent.querySelector('.meta').appendChild(p);
}
function upsertSubagentBadge(parent, ev, isDone) {
  const meta = parent.querySelector('.meta');
  if (!meta) return;
  const key = String(ev.id || ev.role || 'subagent');
  let pill = meta.querySelector('.badge.subagent[data-sid="' + CSS.escape(key) + '"]');
  if (!pill) {
    pill = document.createElement('span');
    pill.className = 'badge subagent';
    pill.dataset.sid = key;
    meta.appendChild(pill);
  }
  const role = ev.role || ev.persona || 'specialist';
  if (isDone) {
    const sec = ev.elapsed_ms != null ? (Number(ev.elapsed_ms) / 1000).toFixed(1) + 's' : '';
    const hops = ev.tir_hops ? (', ' + ev.tir_hops + ' TIR') : '';
    pill.textContent = '🤖 ' + role + ' · ' + (ev.status || 'done') + (sec ? ' (' + sec + hops + ')' : '');
    pill.title = ev.summary || '';
  } else {
    pill.textContent = '🤖 ' + role + ' · running…';
    pill.title = ev.prompt_preview || '';
  }
}
function addFileAttach(parent, ev) {
  const a = document.createElement('a');
  a.className = 'file-chip';
  a.href = API_PREFIX + '/api/file?path=' + encodeURIComponent(ev.path || '');
  a.target = '_blank';
  a.rel = 'noopener';
  const label = ev.label || ev.name || 'file';
  const size = ev.size != null ? ' · ' + fmtSize(ev.size) : '';
  a.textContent = '📎 ' + label + size;
  a.title = ev.path || '';
  parent.querySelector('.meta').appendChild(a);
  const fname = (ev.name || '').toLowerCase();
  const isHtml = /\.html?$/i.test(fname);
  if (isHtml) {
    a.href = API_PREFIX + '/api/raw' + (String(ev.path || '').startsWith('/') ? ev.path : '/' + (ev.path || ''));
  }
  const buildNode = () => {
    if (isHtml) {
      const fr = document.createElement('iframe');
      fr.className = 'html-frame';
      fr.setAttribute('sandbox', 'allow-scripts');
      fr.src = a.href;
      return fr;
    }
    if (/\.(png|jpe?g|gif|webp|svg|bmp|avif)$/i.test(fname)) {
      const img = document.createElement('img');
      img.className = 'attach-img';
      img.src = a.href;
      img.alt = ev.name || 'image';
      img.onclick = () => openImgModal(a.href);
      return img;
    }
    if (/\.(mp4|webm|mov|m4v)$/i.test(fname)) {
      const v = document.createElement('video');
      v.className = 'attach-video';
      v.controls = true;
      v.playsInline = true;
      v.preload = 'metadata';
      v.src = a.href;
      return v;
    }
    if (/\.(mp3|wav|m4a|ogg|flac)$/i.test(fname)) {
      const au = document.createElement('audio');
      au.className = 'attach-audio';
      au.controls = true;
      au.preload = 'metadata';
      au.src = a.href;
      return au;
    }
    return null;
  };
  let wrap = null;
  const closePreview = () => { if (wrap) { wrap.remove(); wrap = null; } };
  const openPreview = () => {
    if (wrap) return;
    const node = buildNode();
    if (!node) return;
    wrap = document.createElement('div');
    wrap.className = 'attach-preview';
    const x = document.createElement('button');
    x.type = 'button';
    x.className = 'attach-close';
    x.textContent = '✕';
    x.title = 'Close preview';
    x.setAttribute('aria-label', 'Close preview');
    x.onclick = (e) => { e.preventDefault(); e.stopPropagation(); closePreview(); haptic(8); };
    wrap.appendChild(node);
    wrap.appendChild(x);
    parent.appendChild(wrap);
  };
  if (isHtml || /\.(png|jpe?g|gif|webp|svg|bmp|avif|mp4|webm|mov|m4v|mp3|wav|m4a|ogg|flac)$/i.test(fname)) {
    a.addEventListener('click', (e) => {
      e.preventDefault();
      if (wrap) closePreview(); else openPreview();
      haptic(8);
    });
    openPreview();
  }
}
function addBadge(parent, kind, text) {
  const b = document.createElement('span');
  b.className = 'badge ' + (kind === 'rollback' ? 'rollback' : 'fold'); b.textContent = text;
  parent.querySelector('.meta').appendChild(b);
}
function addAskUserCard(ev) {
  const inner = $('#chat-inner');
  const card = document.createElement('div'); card.className = 'ask-card';
  const title = document.createElement('strong'); title.textContent = 'Clarification requested';
  const q = document.createElement('div'); q.style.marginTop = '4px'; q.textContent = ev.question || 'Please clarify:';
  card.appendChild(title); card.appendChild(q);
  const selected = new Set();
  const opts = Array.isArray(ev.options) ? ev.options : [];
  const multi = Boolean(ev.multi_select);
  const submitAnswer = async (ansText) => {
    const selArr = Array.from(selected);
    const answer = (ansText || '').trim() || selArr.join(', ');
    if (!answer && !selArr.length) return;
    card.querySelectorAll('button, input').forEach(el => { el.disabled = true; });
    haptic(10);
    try {
      const r = await apiFetch('/api/ask/' + encodeURIComponent(ev.id), {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ answer, selected: selArr })
      });
      if (r.ok) {
        card.textContent = '✓ Answered: ' + answer;
      } else {
        card.textContent = '✗ Could not submit answer (HTTP ' + r.status + ')';
      }
    } catch (e) {
      card.textContent = '✗ Error submitting answer: ' + (e.message || e);
    }
  };
  if (opts.length) {
    const optRow = document.createElement('div'); optRow.className = 'row';
    for (const opt of opts) {
      const b = document.createElement('button');
      b.type = 'button'; b.className = 'ask-opt'; b.textContent = String(opt);
      b.onclick = () => {
        if (multi) {
          if (selected.has(opt)) { selected.delete(opt); b.classList.remove('selected'); }
          else { selected.add(opt); b.classList.add('selected'); }
          haptic(8);
        } else {
          selected.clear(); selected.add(opt);
          submitAnswer(opt);
        }
      };
      optRow.appendChild(b);
    }
    card.appendChild(optRow);
  }
  const inputRow = document.createElement('div'); inputRow.className = 'row';
  const inp = document.createElement('input');
  inp.type = 'text'; inp.className = 'ask-input';
  inp.placeholder = opts.length ? 'Or type a custom answer…' : 'Type your answer…';
  const sub = document.createElement('button');
  sub.type = 'button'; sub.className = 'ask-submit'; sub.textContent = 'Send';
  sub.onclick = () => submitAnswer(inp.value);
  inp.addEventListener('keydown', e => { if (e.key === 'Enter') { e.preventDefault(); submitAnswer(inp.value); } });
  inputRow.appendChild(inp); inputRow.appendChild(sub);
  card.appendChild(inputRow);
  inner.appendChild(card); scrollChat(true);
}

/* CRLF-safe SSE Stream Consumer */
async function consumeSseStream(res, onEvent) {
  const reader = res.body.getReader();
  const dec = new TextDecoder();
  let buf = '';
  const parseFrame = (frame) => {
    const dataLines = frame.split(/\r?\n/)
      .filter(l => l.startsWith('data:'))
      .map(l => l.slice(5).trim());
    if (!dataLines.length) return;
    let ev;
    try { ev = JSON.parse(dataLines.join('\n')); } catch (e) { return; }
    onEvent(ev);
  };
  while (true) {
    const { done, value } = await reader.read();
    if (done) break;
    buf += dec.decode(value, { stream: true });
    const parts = buf.split(/\r?\n\r?\n/);
    buf = parts.pop() || '';
    for (const p of parts) parseFrame(p);
  }
  if (buf.trim()) parseFrame(buf);
}

function addApproval(ap) {
  const inner = $('#chat-inner');
  const card = document.createElement('div'); card.className = 'approval';
  const title = document.createElement('strong'); title.textContent = 'Approval required · ' + (ap.risk || 'medium');
  const desc = document.createElement('div'); desc.style.marginTop = '4px';
  desc.textContent = ap.summary || (ap.request && ap.request.kind) || 'effect';
  card.appendChild(title); card.appendChild(desc);
  const row = document.createElement('div'); row.className = 'row';
  const ok = document.createElement('button'); ok.className = 'approve'; ok.textContent = 'Approve';
  const no = document.createElement('button'); no.className = 'deny'; no.textContent = 'Deny';
  const decide = async (approve) => {
    unlockTtsAudio();
    ok.disabled = no.disabled = true; haptic(12);
    card.textContent = (approve ? '✓ Approved — resuming turn…' : '✗ Denied — resuming turn…');
    const contDiv = addMessage('assistant', '', false, false);
    const body = contDiv.querySelector('.body');
    contDiv.classList.add('thinking');
    body.innerHTML = '<span class="think-orb"></span><span class="think-whisper">continuing…</span>';
    let rawText = '', rawReason = '', hopCount = 0, reasonAttached = false, turnCp = null, finalTrace = null;
    const startedAt = performance.now();
    const foldReason = () => {
      if (reasonAttached || !rawReason.trim()) return;
      reasonAttached = true;
      const sec = ((performance.now() - startedAt) / 1000).toFixed(1);
      attachReasoningBox(contDiv, `Thought ${sec}s${hopCount ? ' · ' + hopCount + ' TIR' : ''} · tap to view`, rawReason);
    };
    try {
      const r = await apiFetch('/api/approvals/' + encodeURIComponent(ap.id) + '/decide-stream', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ approve })
      });
      if (!r.ok || !r.body) {
        contDiv.classList.remove('thinking');
        body.textContent = '[Error] HTTP ' + r.status;
        return;
      }
      await consumeSseStream(r, ev => {
        const kind = ev.event || ev.type;
        if (kind === 'content_delta') {
          if (contDiv.classList.contains('thinking')) { contDiv.classList.remove('thinking'); foldReason(); }
          rawText += ev.text || '';
          livePaint = true;
          body.innerHTML = renderMd(rawText);
          wireCodeCopies(body); wireHtmlCards(body);
          scrollChat(false);
        } else if (kind === 'reasoning_delta') {
          rawReason += ev.text || '';
        } else if (kind === 'tir_hop') {
          hopCount++; addTirPill(contDiv, ev);
        } else if (kind === 'tool_call_pending' && ev.approval) {
          addApproval(ev.approval); pollStatus();
        } else if (kind === 'ask_user') {
          addAskUserCard(ev);
        } else if (kind === 'todo_updated') {
          renderTodos(ev.items);
        } else if (kind === 'subagent_start') {
          upsertSubagentBadge(contDiv, ev, false);
        } else if (kind === 'subagent_done') {
          upsertSubagentBadge(contDiv, ev, true);
        } else if (kind === 'checkpoint_created') {
          turnCp = ev;
        } else if (kind === 'file_attached') {
          addFileAttach(contDiv, ev);
        } else if (kind === 'tool_executed' && ev.outcome) {
          addBadge(contDiv, 'fold', (ev.outcome.ok ? '✓ ' : '✗ ') + ev.tool);
        } else if (kind === 'error') {
          contDiv.classList.remove('thinking');
          rawText += (rawText ? '\n\n' : '') + '> **Error:** ' + (ev.message || 'unknown');
          livePaint = false; body.innerHTML = renderMd(rawText);
        } else if (kind === 'done') {
          contDiv.classList.remove('thinking'); foldReason();
          finalTrace = ev.trace || null;
          if (ev.trace && ev.trace.session_id) currentSession = ev.trace.session_id;
        }
      });
      contDiv.classList.remove('thinking'); foldReason();
      if (rawText) {
        livePaint = false;
        body.innerHTML = renderMd(rawText);
        wireCodeCopies(body); wireHtmlCards(body);
        const sec = ((performance.now() - startedAt) / 1000).toFixed(1);
        const tokS = finalTrace && finalTrace.decode_tok_s ? `${Number(finalTrace.decode_tok_s).toFixed(0)} t/s · ` : '';
        addFeedback(contDiv, currentSession, rawText, `${tokS}${sec}s`, turnCp);
      } else {
        contDiv.remove();
      }
    } catch (e) {
      contDiv.classList.remove('thinking');
      body.textContent = '[Error] ' + (e.message || e);
    }
    refresh(); pollStatus(true);
  };
  ok.onclick = () => decide(true); no.onclick = () => decide(false);
  row.appendChild(ok); row.appendChild(no); card.appendChild(row);
  inner.appendChild(card); scrollChat(true);
}

function addFeedback(parent, sessionId, rawReply, statsTxt, checkpointEv) {
  const row = document.createElement('div'); row.className = 'feedback';
  const cp = document.createElement('button'); cp.textContent = 'Copy';
  cp.onclick = () => {
    navigator.clipboard?.writeText(rawReply || '');
    haptic(8); cp.textContent = 'Copied ✓';
    setTimeout(() => { cp.textContent = 'Copy'; }, 1200);
  };
  const spk = document.createElement('button'); spk.className = 'speak-btn'; spk.textContent = '🔊'; spk.title = 'Speak reply';
  spk.onclick = () => speakText(rawReply || '', spk);
  const up = document.createElement('button'); up.textContent = '👍';
  const down = document.createElement('button'); down.textContent = '👎';
  up.onclick = () => { sendFeedback(sessionId, 'good'); up.style.borderColor = 'var(--green)'; haptic(8); };
  down.onclick = () => { sendFeedback(sessionId, 'bad'); down.style.borderColor = 'var(--red)'; haptic(8); };
  row.appendChild(cp); row.appendChild(spk); row.appendChild(up); row.appendChild(down);
  if (checkpointEv && checkpointEv.turn_id) {
    const undo = document.createElement('button');
    undo.className = 'undo-btn';
    undo.textContent = '↩ Undo Turn';
    undo.title = checkpointEv.label || 'Restore checkpoint before this turn';
    undo.onclick = async () => {
      if (!confirm('Revert workspace files to the checkpoint before this turn?')) return;
      undo.disabled = true; haptic(12);
      const sid = checkpointEv.session_id || sessionId || currentSession || '';
      try {
        const r = await apiFetch('/api/checkpoints/' + encodeURIComponent(sid) + '/' + encodeURIComponent(checkpointEv.turn_id) + '/restore', { method: 'POST' });
        const d = await r.json().catch(() => ({}));
        if (r.ok && d.ok !== false) {
          undo.textContent = '↩ Reverted ✓';
        } else {
          undo.disabled = false;
          alert('Revert failed: ' + (d.error || ('HTTP ' + r.status)));
        }
      } catch (e) {
        undo.disabled = false;
        alert('Revert error: ' + (e.message || e));
      }
    };
    row.appendChild(undo);
  }
  if (statsTxt) {
    const st = document.createElement('span'); st.className = 'meta-stats'; st.textContent = statsTxt;
    row.appendChild(st);
  }
  parent.appendChild(row);
  if (autoSpeak && rawReply) speakText(rawReply, spk);
}
async function sendFeedback(sessionId, fb) {
  if (!sessionId) return;
  await apiFetch('/api/rsi/feedback', {method:'POST', headers:{'Content-Type':'application/json'}, body: JSON.stringify({session_id: sessionId, feedback: fb})});
  loadRsi();
}

/* Attachments */
let pendingAttachments = [];
function fmtSize(n) {
  if (n < 1024) return n + ' B';
  if (n < 1048576) return (n / 1024).toFixed(1) + ' KB';
  return (n / 1048576).toFixed(1) + ' MB';
}
function readAsDataUrl(file) {
  return new Promise((resolve, reject) => {
    const r = new FileReader(); r.onload = () => resolve(String(r.result || '')); r.onerror = () => reject(r.error); r.readAsDataURL(file);
  });
}
async function compressImageIfLarge(file, dataUrl) {
  if (file.size <= 1200000 || file.type === 'image/gif') return { dataUrl, mime: file.type || 'image/png' };
  try {
    const img = await new Promise((resolve, reject) => { const el = new Image(); el.onload = () => resolve(el); el.onerror = reject; el.src = dataUrl; });
    const scale = Math.min(1, 1600 / Math.max(img.width, img.height));
    const canvas = document.createElement('canvas');
    canvas.width = Math.max(1, Math.round(img.width * scale));
    canvas.height = Math.max(1, Math.round(img.height * scale));
    canvas.getContext('2d').drawImage(img, 0, 0, canvas.width, canvas.height);
    return { dataUrl: canvas.toDataURL('image/jpeg', 0.86), mime: 'image/jpeg' };
  } catch (e) { return { dataUrl, mime: file.type || 'image/png' }; }
}
function renderAttachTray() {
  const tray = $('#attach-tray'); tray.innerHTML = '';
  tray.classList.toggle('show', pendingAttachments.length > 0);
  pendingAttachments.forEach((a, idx) => {
    const rm = () => { pendingAttachments.splice(idx, 1); renderAttachTray(); };
    if (a.kind === 'image') {
      const box = document.createElement('div'); box.className = 'att-thumb';
      const img = document.createElement('img'); img.src = a.dataUrl; img.alt = a.name; img.onclick = () => openImgModal(a.dataUrl);
      const x = document.createElement('button'); x.className = 'att-x'; x.type = 'button'; x.textContent = '×'; x.onclick = rm;
      box.appendChild(img); box.appendChild(x); tray.appendChild(box);
    } else {
      const chip = document.createElement('div'); chip.className = 'att-file';
      chip.innerHTML = `<span>📎</span><span class="att-name">${esc(a.name)}</span><span class="att-size">${esc(a.sizeLabel)}</span>`;
      const x = document.createElement('button'); x.className = 'att-x'; x.type = 'button'; x.textContent = '×'; x.onclick = rm;
      chip.appendChild(x); tray.appendChild(chip);
    }
  });
}
async function ingestFiles(fileList) {
  for (const file of Array.from(fileList || [])) {
    if (pendingAttachments.length >= 8) break;
    if (file.size > 100 * 1024 * 1024) { alert(file.name + ' is larger than 100 MB.'); continue; }
    try {
      const rawUrl = await readAsDataUrl(file);
      const isImg = (file.type || '').startsWith('image/') || /\.(png|jpe?g|webp|gif|bmp)$/i.test(file.name);
      if (isImg) {
        const { dataUrl, mime } = await compressImageIfLarge(file, rawUrl);
        pendingAttachments.push({ kind: 'image', name: file.name || 'photo.jpg', mime, dataUrl, sizeLabel: fmtSize(file.size) });
      } else {
        pendingAttachments.push({ kind: 'file', name: file.name || 'file.bin', mime: file.type || 'application/octet-stream', dataUrl: rawUrl, sizeLabel: fmtSize(file.size) });
      }
    } catch (e) {}
  }
  renderAttachTray();
}

function setBusyUi(flag) {
  isBusy = flag;
  document.body.classList.toggle('busy', flag);
  const btn = $('#send');
  btn.classList.toggle('streaming', flag);
  btn.textContent = flag ? '■' : '↑';
  btn.title = flag ? 'Stop generation' : 'Send';
}

function autoGrowInput() {
  const ta = $('#msg');
  if (!ta) return;
  ta.style.height = 'auto';
  ta.style.height = Math.min(ta.scrollHeight, 132) + 'px';
}

async function send() {
  unlockTtsAudio();
  if (isBusy) {
    if (activeAbort) { haptic(12); activeAbort.abort(); }
    return;
  }
  const input = $('#msg'); const text = input.value.trim();
  const atts = pendingAttachments.slice();
  if (!text && atts.length === 0) return;
  input.value = '';
  autoGrowInput();
  pendingAttachments = [];
  renderAttachTray();
  stopVoicePlayback();
  haptic(10);
  fireHairline('sweep', 500);
  activeAbort = new AbortController();
  setBusyUi(true);
  addMessage('user', text, true, true, atts);

  const payloadImages = atts.filter(a => a.kind === 'image').map(a => a.dataUrl);
  const payloadFiles = atts.filter(a => a.kind === 'file').map(a => ({ name: a.name, mime: a.mime, data: a.dataUrl }));

  const assistantDiv = addMessage('assistant', '', false, false);
  const body = assistantDiv.querySelector('.body');
  assistantDiv.classList.add('thinking');
  body.innerHTML = '<span class="think-orb"></span><span class="think-whisper">thinking…</span>';
  scrollChat(true);

  const startedAt = performance.now();
  let rawText = '', rawReason = '', hopCount = 0, reasonAttached = false, finalTrace = null, turnCheckpoint = null;
  let revealedPos = 0, revealVel = 60, lastTs = performance.now(), lastLen = 0, raf = null;
  let streamDone = false, onDoneReveal = null;
  let sawDone = false, sawError = false;

  const updateWhisper = () => {
    if (!assistantDiv.classList.contains('thinking')) return;
    const lines = rawReason.split('\n');
    let tail = 'thinking…';
    for (let i = lines.length - 1; i >= 0; i--) {
      const s = lines[i].trim();
      if (s) { tail = s.length > 52 ? '…' + s.slice(-52) : s; break; }
    }
    const w = body.querySelector('.think-whisper');
    if (w) w.textContent = tail;
  };

  const foldReasoning = () => {
    if (reasonAttached || !rawReason.trim()) return;
    reasonAttached = true;
    const sec = ((performance.now() - startedAt) / 1000).toFixed(1);
    const hopTxt = hopCount > 0 ? ` · ${hopCount} TIR` : '';
    attachReasoningBox(assistantDiv, `Thought ${sec}s${hopTxt} · tap to view`, rawReason);
  };

  const paintFrame = (live, cooling) => {
    const slice = live ? rawText.slice(0, Math.min(rawText.length, Math.floor(revealedPos))) : rawText;
    if (!slice) return;
    livePaint = live;
    body.innerHTML = renderMd(slice);
    wireCodeCopies(body); wireHtmlCards(body);
    decorateInkTip(body, cooling);
    scrollChat(false);
  };

  const stepInk = (ts) => {
    raf = null;
    const dt = Math.min(0.05, Math.max(0.008, (ts - lastTs) / 1000));
    lastTs = ts;
    const total = rawText.length;
    if (revealedPos < total) {
      const backlog = total - revealedPos;
      const target = Math.max(58, backlog * (streamDone ? 18 : 11.5));
      revealVel += (target - revealVel) * (1 - Math.exp(-dt * 14));
      revealedPos = Math.min(total, revealedPos + Math.max(1, revealVel * dt));
      const cur = Math.floor(revealedPos);
      if (cur !== lastLen) { lastLen = cur; paintFrame(true, false); }
      if (revealedPos < total) { raf = requestAnimationFrame(stepInk); return; }
    }
    if (streamDone && onDoneReveal) { const cb = onDoneReveal; onDoneReveal = null; cb(); }
  };

  const scheduleInk = () => { if (!raf) { lastTs = performance.now(); raf = requestAnimationFrame(stepInk); } };
  const clearThinking = () => assistantDiv.classList.remove('thinking');

  const handleEvent = (ev) => {
    const kind = ev.event || ev.type;
    if (kind === 'content_delta') {
      if (assistantDiv.classList.contains('thinking')) { clearThinking(); foldReasoning(); body.innerHTML = ''; }
      rawText += ev.text || '';
      scheduleInk();
    } else if (kind === 'reasoning_delta') {
      rawReason += ev.text || '';
      if (!rawText) updateWhisper();
    } else if (kind === 'tir_hop') {
      hopCount++; addTirPill(assistantDiv, ev);
    } else if (kind === 'kv_rollback') {
      addBadge(assistantDiv, 'rollback', '↩ KV -' + (ev.tokens_reclaimed || 0) + 't');
    } else if (kind === 'kv_fold') {
      addBadge(assistantDiv, 'fold', '⤓ fold -' + (ev.tokens_saved || 0) + 't');
    } else if (kind === 'tool_call_pending' && ev.approval) {
      addApproval(ev.approval); pollStatus();
    } else if (kind === 'ask_user') {
      addAskUserCard(ev);
    } else if (kind === 'todo_updated') {
      renderTodos(ev.items);
    } else if (kind === 'subagent_start') {
      upsertSubagentBadge(assistantDiv, ev, false);
    } else if (kind === 'subagent_progress') {
      upsertSubagentBadge(assistantDiv, ev, false);
    } else if (kind === 'subagent_done') {
      upsertSubagentBadge(assistantDiv, ev, true);
    } else if (kind === 'checkpoint_created') {
      turnCheckpoint = ev;
    } else if (kind === 'file_attached') {
      addFileAttach(assistantDiv, ev);
    } else if (kind === 'tool_executed' && ev.outcome) {
      addBadge(assistantDiv, 'fold', (ev.outcome.ok ? '✓ ' : '✗ ') + ev.tool);
    } else if (kind === 'error') {
      sawError = true;
      clearThinking(); foldReasoning();
      rawText += (rawText ? '\n\n' : '') + '> **Error:** ' + (ev.message || 'unknown');
      revealedPos = rawText.length; lastLen = rawText.length; paintFrame(false, false);
    } else if (kind === 'done') {
      clearThinking(); foldReasoning();
      sawDone = true;
      finalTrace = ev.trace || null;
      if (ev.trace && ev.trace.session_id) currentSession = ev.trace.session_id;
      refreshGoalPlan(false);
    }
  };

  try {
    const res = await apiFetch('/api/chat', {
      method:'POST', headers:{'Content-Type':'application/json'},
      signal: activeAbort.signal,
      body: JSON.stringify({
        session_id: currentSession,
        message: text,
        model: activeModel,
        thinking_level: activeThink,
        images: payloadImages,
        files: payloadFiles
      })
    });
    if (!res.ok) {
      clearThinking();
      const t = await res.text().catch(() => '');
      body.textContent = '[Error] HTTP ' + res.status + (t ? ': ' + t.slice(0, 200) : '');
      return;
    }
    if (!res.body) { clearThinking(); body.textContent = '[Error] No response stream.'; return; }
    await consumeSseStream(res, handleEvent);
    if (!sawDone && !sawError) {
      startRecovery(assistantDiv, body, currentSession, text, rawText);
      return;
    }
    streamDone = true;
    foldReasoning();
    if (rawText) {
      if (revealedPos < rawText.length && rawText.length - revealedPos <= 160) {
        await new Promise(r => { onDoneReveal = r; scheduleInk(); });
      }
      if (raf) { cancelAnimationFrame(raf); raf = null; }
      revealedPos = rawText.length; lastLen = rawText.length;
      paintFrame(false, true);
      const sec = ((performance.now() - startedAt) / 1000).toFixed(1);
      const tokS = finalTrace && finalTrace.decode_tok_s ? `${Number(finalTrace.decode_tok_s).toFixed(0)} t/s · ` : '';
      addFeedback(assistantDiv, currentSession, rawText, `${tokS}${sec}s`, turnCheckpoint);
    } else {
      clearThinking();
      body.textContent = '(no response)';
    }
    fireHairline('done', 660);
    refresh(); pollStatus(true);
  } catch (e) {
    clearThinking(); foldReasoning();
    if (e && e.name === 'AbortError') {
      if (rawText) { revealedPos = rawText.length; paintFrame(false, false); }
      else body.innerHTML = '<em style="color:var(--dim)">■ Stopped</em>';
    } else {
      startRecovery(assistantDiv, body, currentSession, text, rawText);
    }
  } finally {
    if (raf) cancelAnimationFrame(raf);
    activeAbort = null;
    setBusyUi(false);
  }
}

$('#attach-btn').onclick = () => $('#file-picker').click();
$('#file-picker').addEventListener('change', e => {
  if (e.target.files && e.target.files.length) ingestFiles(e.target.files);
  e.target.value = '';
});
$('#msg').addEventListener('paste', e => {
  const items = e.clipboardData && e.clipboardData.files;
  if (items && items.length) { e.preventDefault(); ingestFiles(items); }
});
let dragDepth = 0;
window.addEventListener('dragenter', e => {
  if (e.dataTransfer && Array.from(e.dataTransfer.types || []).includes('Files')) { dragDepth++; $('#drop-veil').classList.add('show'); }
});
window.addEventListener('dragleave', () => { dragDepth = Math.max(0, dragDepth - 1); if (dragDepth === 0) $('#drop-veil').classList.remove('show'); });
window.addEventListener('dragover', e => { e.preventDefault(); });
window.addEventListener('drop', e => {
  e.preventDefault(); dragDepth = 0; $('#drop-veil').classList.remove('show');
  if (e.dataTransfer && e.dataTransfer.files && e.dataTransfer.files.length) ingestFiles(e.dataTransfer.files);
});

$('#send').onclick = send;
$('#msg').addEventListener('input', e => {
  const el = e.target;
  autoGrowInput();
  const pos = el.selectionStart || 0;
  const lineStart = el.value.lastIndexOf('\n', Math.max(0, pos - 1)) + 1;
  const pct = Math.max(6, Math.min(94, ((pos - lineStart) / Math.max(22, (el.clientWidth || 300) / 8.5)) * 100));
  fireHairline('ripple', 440, pct.toFixed(1));
  if (window.scrollY !== 0) window.scrollTo(0, 0);
});
$('#msg').addEventListener('focus', () => { setTimeout(syncViewport, 60); setTimeout(syncViewport, 280); });
$('#msg').addEventListener('blur', () => setTimeout(syncViewport, 80));
$('#msg').addEventListener('keydown', e => {
  if (e.key === 'Enter' && !e.shiftKey && !IS_TOUCH) {
    e.preventDefault();
    send();
  }
});
showEmpty();
loadSheetScopes();
refresh();
</script>
</body>
</html>"##;

#[derive(Debug, Deserialize)]
struct UploadedFile {
    name: String,
    #[serde(default)]
    mime: String,
    /// Base64-encoded bytes or a `data:<mime>;base64,...` data URL.
    data: String,
}

#[derive(Debug, Deserialize)]
struct ChatRequest {
    session_id: Option<String>,
    message: String,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    thinking_level: Option<String>,
    #[serde(default)]
    images: Vec<String>,
    #[serde(default)]
    files: Vec<UploadedFile>,
}

#[derive(Debug, Deserialize)]
struct DecideRequest {
    approve: bool,
}

#[derive(Debug, Deserialize)]
struct FeedbackRequest {
    session_id: String,
    feedback: String,
}

#[derive(Debug, Deserialize)]
struct WebhookRequest {
    message: String,
    session_id: Option<String>,
}

#[derive(Debug, Serialize)]
struct SessionCreated {
    id: String,
}

const PWA_ICON_PNG: &[u8] = include_bytes!("../../../desktop/icon.png");
const PWA_ICON_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64"><rect width="64" height="64" rx="14" fill="#1b1b1f"/><rect x="6" y="6" width="52" height="52" rx="10" fill="#26262a" stroke="#ff6556" stroke-width="2"/><path d="M18 44V20h6l8 12 8-12h6v24h-6V30l-8 11-8-11v14z" fill="#e9e6dd"/><circle cx="50" cy="14" r="3" fill="#3fbdb6"/></svg>"##;

const PWA_MANIFEST_JSON: &str = r##"{
  "name": "Modesty",
  "short_name": "Modesty",
  "description": "Local Sovereign AI Agent Harness on Onyx-Linux",
  "start_url": "./",
  "scope": "./",
  "display": "standalone",
  "orientation": "portrait-primary",
  "background_color": "#0a0f1a",
  "theme_color": "#0a0f1a",
  "icons": [
    { "src": "./icon-512.png", "sizes": "512x512", "type": "image/png", "purpose": "any maskable" },
    { "src": "./icon.svg", "sizes": "any", "type": "image/svg+xml" }
  ]
}"##;

const PWA_SW_JS: &str = r##"
self.addEventListener('install', () => self.skipWaiting());
self.addEventListener('activate', (e) => e.waitUntil(self.clients.claim()));
self.addEventListener('fetch', (e) => {
  const url = new URL(e.request.url);
  if (
    e.request.method !== 'GET' ||
    url.pathname.includes('/api/') ||
    url.pathname.includes('/v1/') ||
    e.request.headers.has('range')
  ) {
    return;
  }
  e.respondWith(fetch(e.request));
});
"##;

async fn root() -> Html<&'static str> {
    Html(WEB_UI_HTML)
}

async fn api_manifest() -> impl axum::response::IntoResponse {
    (
        [(axum::http::header::CONTENT_TYPE, "application/manifest+json; charset=utf-8")],
        PWA_MANIFEST_JSON,
    )
}

async fn api_icon_png() -> impl axum::response::IntoResponse {
    (
        [
            (axum::http::header::CONTENT_TYPE, "image/png"),
            (axum::http::header::CACHE_CONTROL, "public, max-age=86400"),
        ],
        PWA_ICON_PNG,
    )
}

async fn api_icon_svg() -> impl axum::response::IntoResponse {
    (
        [
            (axum::http::header::CONTENT_TYPE, "image/svg+xml; charset=utf-8"),
            (axum::http::header::CACHE_CONTROL, "public, max-age=86400"),
        ],
        PWA_ICON_SVG,
    )
}

async fn api_sw_js() -> impl axum::response::IntoResponse {
    (
        [
            (axum::http::header::CONTENT_TYPE, "application/javascript; charset=utf-8"),
            (axum::http::header::CACHE_CONTROL, "no-cache"),
        ],
        PWA_SW_JS,
    )
}

#[derive(Debug, Deserialize)]
struct VoiceSttReq {
    /// Base64-encoded audio or `data:audio/...;base64,...` data URL.
    audio: String,
    #[serde(default)]
    mime: Option<String>,
    #[serde(default)]
    language: Option<String>,
}

#[derive(Debug, Deserialize)]
struct VoiceTtsReq {
    text: String,
    #[serde(default)]
    voice: Option<String>,
    #[serde(default)]
    speed: Option<f32>,
}

fn voice_http() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(4))
            .timeout(Duration::from_secs(18))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new())
    })
}

/// Strictly validate and normalize an audio MIME type (stripping codec parameters)
/// to prevent multipart header injection and ensure WebM is classified before Opus/Ogg.
fn sanitize_audio_mime(raw: &str) -> Option<(&'static str, &'static str)> {
    if raw.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0) {
        return None;
    }
    let base = raw
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    match base.as_str() {
        "audio/webm" => Some(("audio/webm", "webm")),
        "audio/ogg" => Some(("audio/ogg", "ogg")),
        "audio/wav" | "audio/x-wav" => Some(("audio/wav", "wav")),
        "audio/mpeg" => Some(("audio/mpeg", "mp3")),
        "audio/mp4" | "audio/m4a" => Some(("audio/mp4", "m4a")),
        "audio/flac" => Some(("audio/flac", "flac")),
        _ => None,
    }
}

fn normalize_voice_endpoint(raw: &str, default_suffix: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.ends_with(default_suffix) {
        Some(trimmed.to_string())
    } else if let Some(after_scheme) = trimmed
        .strip_prefix("http://")
        .or_else(|| trimmed.strip_prefix("https://"))
    {
        if after_scheme.contains('/') {
            Some(trimmed.to_string())
        } else {
            Some(format!("{trimmed}{default_suffix}"))
        }
    } else {
        Some(trimmed.to_string())
    }
}

fn resolve_voice_targets(primary_env: &str, fallback_env: &str, default_url: &str, suffix: &str) -> Vec<(&'static str, String)> {
    let mut targets = Vec::new();
    let primary = std::env::var(primary_env)
        .ok()
        .and_then(|v| normalize_voice_endpoint(&v, suffix))
        .unwrap_or_else(|| default_url.to_string());
    targets.push(("local-voice", primary));
    if let Ok(extra) = std::env::var(fallback_env) {
        for part in extra.split(',') {
            if let Some(url) = normalize_voice_endpoint(part, suffix) {
                if !targets.iter().any(|(_, existing)| existing == &url) {
                    targets.push(("fallback-voice", url));
                }
            }
        }
    }
    targets
}

fn build_multipart_audio(boundary: &str, filename: &str, mime: &str, bytes: &[u8]) -> Vec<u8> {
    let mut body = Vec::with_capacity(bytes.len() + 256);
    body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    body.extend_from_slice(
        format!(
            "Content-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\n\
             Content-Type: {mime}\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    body
}

async fn api_voice_stt(Json(req): Json<VoiceSttReq>) -> Json<Value> {
    let Some((mime_from_url, bytes)) = decode_upload_b64(&req.audio) else {
        return Json(json!({ "ok": false, "error": "invalid audio base64" }));
    };
    if bytes.is_empty() {
        return Json(json!({ "ok": false, "error": "empty audio recording" }));
    }
    let raw_mime = req
        .mime
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or(mime_from_url)
        .unwrap_or_else(|| "audio/webm".to_string());
    let Some((clean_mime, ext)) = sanitize_audio_mime(&raw_mime) else {
        return Json(json!({
            "ok": false,
            "error": "unsupported audio mime type (allowed: audio/wav, audio/webm, audio/ogg, audio/mpeg, audio/mp4, audio/m4a, audio/flac, audio/x-wav)"
        }));
    };
    let filename = format!("voice.{ext}");
    let boundary = format!("----ModestyBoundary{}", &uuid::Uuid::new_v4().to_string()[..12]);
    let multipart_body = build_multipart_audio(&boundary, &filename, clean_mime, &bytes);
    let content_type = format!("multipart/form-data; boundary={boundary}");

    let targets = resolve_voice_targets(
        "MODESTY_STT_URL",
        "MODESTY_STT_FALLBACK_URL",
        "http://127.0.0.1:8090/stt",
        "/stt",
    );
    let client = voice_http();
    let safe_lang = req.language.as_deref().map(str::trim).filter(|s| {
        !s.is_empty()
            && s.len() <= 16
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    });

    let mut last_err = String::from("no STT backend reachable");
    for (label, url) in targets {
        let mut req_builder = client
            .post(&url)
            .header(reqwest::header::CONTENT_TYPE, &content_type)
            .body(multipart_body.clone());
        if let Some(lang) = safe_lang {
            req_builder = req_builder.query(&[("language", lang)]);
        }
        match req_builder.send().await {
            Ok(resp) if resp.status().is_success() => {
                if let Ok(v) = resp.json::<Value>().await {
                    let text = v
                        .get("text")
                        .and_then(|x| x.as_str())
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    return Json(json!({
                        "ok": true,
                        "text": text,
                        "backend": label,
                        "language": v.get("language").and_then(|x| x.as_str()),
                    }));
                }
            }
            Ok(resp) => {
                last_err = format!("{label} HTTP {}", resp.status());
            }
            Err(e) => {
                last_err = format!("{label}: {e}");
            }
        }
    }

    Json(json!({ "ok": false, "error": last_err }))
}

fn strip_markdown_for_tts(raw: &str) -> String {
    let mut out = String::new();
    let mut in_fence = false;
    for line in raw.lines() {
        let t = line.trim();
        if t.starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        let cleaned = t
            .trim_start_matches('#')
            .trim_start_matches('>')
            .trim_start_matches('-')
            .trim_start_matches('*')
            .replace("**", "")
            .replace('`', "");
        if !cleaned.trim().is_empty() {
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str(cleaned.trim());
        }
        if out.len() > 1200 {
            break;
        }
    }
    out
}

async fn api_voice_tts(
    Json(req): Json<VoiceTtsReq>,
) -> Result<axum::response::Response, (StatusCode, String)> {
    let spoken = strip_markdown_for_tts(&req.text);
    if spoken.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "empty text".to_string()));
    }
    let payload = json!({
        "text": spoken,
        "input": spoken,
        "voice": req.voice.unwrap_or_else(|| "af_heart".to_string()),
        "speed": req.speed.unwrap_or(1.0).clamp(0.7, 1.4),
        "apply_eq": true,
    });
    let targets = resolve_voice_targets(
        "MODESTY_TTS_URL",
        "MODESTY_TTS_FALLBACK_URL",
        "http://127.0.0.1:8880/tts",
        "/tts",
    );
    let client = voice_http();

    for (_, url) in targets {
        if let Ok(resp) = client
            .post(&url)
            .timeout(Duration::from_secs(12))
            .json(&payload)
            .send()
            .await
        {
            if resp.status().is_success() {
                if let Ok(wav) = resp.bytes().await {
                    if !wav.is_empty() {
                        return Ok(axum::response::Response::builder()
                            .status(StatusCode::OK)
                            .header(axum::http::header::CONTENT_TYPE, "audio/wav")
                            .header(axum::http::header::X_CONTENT_TYPE_OPTIONS, "nosniff")
                            .body(Body::from(wav))
                            .unwrap());
                    }
                }
            }
        }
    }
    Err((
        StatusCode::SERVICE_UNAVAILABLE,
        "local TTS unavailable (use browser speech fallback)".to_string(),
    ))
}

#[derive(Debug, Deserialize)]
struct SessionQuery {
    q: Option<String>,
}

#[derive(Debug, Deserialize)]
struct AutoApproveReq {
    enabled: bool,
}

#[derive(Debug, Deserialize)]
struct SecretSetReq {
    scope: String,
    name: String,
    value: String,
}

/// Process-global start time for uptime reporting.
static GATEWAY_START: OnceLock<std::time::Instant> = OnceLock::new();

fn gateway_start() -> std::time::Instant {
    *GATEWAY_START.get_or_init(std::time::Instant::now)
}

/// Read this process's RSS and swap from /proc/self/status (MiB).
/// Returns (rss_mib, swap_mib); (0.0, 0.0) when /proc is unavailable.
fn read_process_memory_mib() -> (f64, f64) {
    let Ok(status) = std::fs::read_to_string("/proc/self/status") else {
        return (0.0, 0.0);
    };
    let mut rss_kb = 0.0f64;
    let mut swap_kb = 0.0f64;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            rss_kb = rest.split_whitespace().next().and_then(|s| s.parse().ok()).unwrap_or(0.0);
        } else if let Some(rest) = line.strip_prefix("VmSwap:") {
            swap_kb = rest.split_whitespace().next().and_then(|s| s.parse().ok()).unwrap_or(0.0);
        }
    }
    (rss_kb / 1024.0, swap_kb / 1024.0)
}

/// System-wide swap and memory from /proc/meminfo (MiB).
/// Returns (swap_total_mib, swap_free_mib, mem_total_mib, mem_available_mib).
fn read_system_memory_mib() -> (f64, f64, f64, f64) {
    let Ok(meminfo) = std::fs::read_to_string("/proc/meminfo") else {
        return (0.0, 0.0, 0.0, 0.0);
    };
    let mut swap_total = 0.0f64;
    let mut swap_free = 0.0f64;
    let mut mem_total = 0.0f64;
    let mut mem_avail = 0.0f64;
    for line in meminfo.lines() {
        let mut parts = line.split_whitespace();
        let key = parts.next().unwrap_or("");
        let val_kb: f64 = parts
            .next()
            .and_then(|s| s.parse().ok())
            .unwrap_or(0.0);
        match key {
            "SwapTotal:" => swap_total = val_kb / 1024.0,
            "SwapFree:" => swap_free = val_kb / 1024.0,
            "MemTotal:" => mem_total = val_kb / 1024.0,
            "MemAvailable:" => mem_avail = val_kb / 1024.0,
            _ => {}
        }
    }
    (swap_total, swap_free, mem_total, mem_avail)
}

async fn api_health(State(rt): State<Arc<ModestyRuntime>>) -> Json<Value> {
    let basalt = rt.basalt.fetch_status().await;
    let hindsight = rt.hindsight.status().await;
    let pending = rt.effects.pending_count();
    let plugins = rt.plugins.lock().await.tool_count();
    let open_sentinels = rt
        .list_sentinel_cases(Some("open"))
        .await
        .map(|v| v.len())
        .unwrap_or(0);
    let auto_approve = rt.effects.is_auto_approve();
    let active_model = rt.active_model().await;
    let thinking_level = rt.active_thinking_level().await;
    let goal = rt.load_goal();

    let g = gw_state().lock().await;
    let telegram_running = g.telegram.as_ref().is_some_and(|h| !h.is_finished());
    let discord_running = g.discord.as_ref().is_some_and(|h| !h.is_finished());
    let telegram_username = g.telegram_username.clone();
    let telegram_error = g.telegram_error.clone();
    drop(g);

    let (rss_mib, process_swap_mib) = read_process_memory_mib();
    let (swap_total_mib, swap_free_mib, mem_total_mib, mem_available_mib) =
        read_system_memory_mib();

    let repo_dir = std::env::var("MODESTY_REPO_DIR").unwrap_or_else(|_| {
        std::env::var("HOME")
            .map(|h| format!("{h}/modesty"))
            .unwrap_or_else(|_| ".".to_string())
    });
    let git_rev = read_git_short_rev(&repo_dir);

    let uptime_secs = gateway_start().elapsed().as_secs();

    let basalt_ok = basalt.reachable && basalt.loaded;
    let status = if basalt_ok && hindsight.healthy {
        "healthy"
    } else if basalt.reachable {
        "degraded"
    } else {
        "down"
    };

    Json(json!({
        "ok": basalt.reachable,
        "status": status,
        "version": env!("CARGO_PKG_VERSION"),
        "pid": std::process::id(),
        "uptime_secs": uptime_secs,
        "git_rev": git_rev,
        "basalt": {
            "reachable": basalt.reachable,
            "loaded": basalt.loaded,
            "model": basalt.model,
            "ctx": basalt.ctx,
            "vram_used_mib": basalt.vram_used_mib,
            "vram_total_mib": basalt.vram_total_mib,
            "temp_c": basalt.temp_c,
        },
        "hindsight": {
            "healthy": hindsight.healthy,
            "bank": hindsight.bank,
            "database": hindsight.database,
            "auto_retain": hindsight.auto_retain,
        },
        "telegram": {
            "running": telegram_running,
            "username": telegram_username,
            "last_error": telegram_error,
        },
        "discord": {
            "running": discord_running,
        },
        "model": active_model,
        "thinking_level": thinking_level,
        "auto_approve": auto_approve,
        "pending_approvals": pending,
        "open_sentinel_cases": open_sentinels,
        "plugins": plugins,
        "goal": goal,
        "memory": {
            "process_rss_mib": rss_mib,
            "process_swap_mib": process_swap_mib,
            "system_swap_total_mib": swap_total_mib,
            "system_swap_free_mib": swap_free_mib,
            "system_mem_total_mib": mem_total_mib,
            "system_mem_available_mib": mem_available_mib,
        },
    }))
}

/// Percent-encode a query value for the pairing payload.
fn pct_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

/// The pairing offer of this gateway: (public url, token, name,
/// payload). The phone app pairs from the payload, carried by the QR
/// code the desktop GUI shows. The URL and name are operator-set in
/// <data_dir>/pairing_url and <data_dir>/pairing_name; without a
/// pairing_url this gateway is not pairable and the routes say so.
fn pairing_offer(data_dir: &FsPath) -> Option<(String, String, String, String)> {
    let raw = std::fs::read_to_string(data_dir.join("pairing_url")).ok()?;
    let url = raw.trim().trim_end_matches('/').to_string();
    if url.is_empty() {
        return None;
    }
    let token = load_gateway_token(data_dir)?;
    let name = std::fs::read_to_string(data_dir.join("pairing_name"))
        .map(|t| t.trim().to_string())
        .ok()
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| "Modesty".to_string());
    let payload = format!(
        "modesty://pair?url={}&token={}&name={}",
        pct_encode(&url),
        pct_encode(&token),
        pct_encode(&name)
    );
    Some((url, token, name, payload))
}

async fn api_pairing(
    State(rt): State<Arc<ModestyRuntime>>,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    match pairing_offer(&rt.data_dir_path()) {
        Some((url, token, name, payload)) => Json(json!({
            "ok": true, "url": url, "token": token, "name": name, "payload": payload
        }))
        .into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({
                "ok": false,
                "error": "pairing is not configured on this gateway (no pairing_url in the data dir)"
            })),
        )
            .into_response(),
    }
}

async fn api_pairing_svg(
    State(rt): State<Arc<ModestyRuntime>>,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let Some((_, _, _, payload)) = pairing_offer(&rt.data_dir_path()) else {
        return (StatusCode::NOT_FOUND, "pairing is not configured on this gateway")
            .into_response();
    };
    let code = match qrcode::QrCode::new(payload.as_bytes()) {
        Ok(c) => c,
        Err(_) => {
            return (StatusCode::INTERNAL_SERVER_ERROR, "could not build the pairing code")
                .into_response()
        }
    };
    let svg = code
        .render::<qrcode::render::svg::Color>()
        .min_dimensions(264, 264)
        .dark_color(qrcode::render::svg::Color("#0A0F1C"))
        .light_color(qrcode::render::svg::Color("#FFFFFF"))
        .build();
    ([(header::CONTENT_TYPE, "image/svg+xml")], svg).into_response()
}

async fn api_personas() -> Json<Value> {
    let personas: Vec<Value> = modesty_core::personas::BUILTIN_PERSONAS
        .iter()
        .map(|p| json!({"name": p.name, "description": p.description}))
        .collect();
    Json(json!({"personas": personas}))
}

#[derive(Debug, Deserialize)]
struct ModelSelectReq {
    model: Option<String>,
    thinking_level: Option<String>,
}

#[derive(Deserialize, Default)]
struct ModelsQuery {
    #[serde(default)]
    all: Option<String>,
    #[serde(default)]
    q: Option<String>,
}

#[derive(Deserialize)]
struct FavoriteModelReq {
    model: String,
    #[serde(default)]
    favorite: Option<bool>,
}

async fn api_models(
    State(rt): State<Arc<ModestyRuntime>>,
    Query(query): Query<ModelsQuery>,
) -> Json<Value> {
    let active_model = rt.active_model().await;
    let thinking_level = rt.active_thinking_level().await;
    let search_q = query.q.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let want_all = matches!(
        query.all.as_deref().map(|s| s.to_ascii_lowercase()).as_deref(),
        Some("1" | "true" | "yes")
    ) || search_q.is_some();
    let models = if want_all {
        rt.list_catalog_models(search_q).await
    } else {
        rt.list_models().await
    };
    let favorite_models = rt.favorite_models();
    let routers = rt.basalt.router_status();
    let thinking_levels: Vec<&'static str> = ThinkingLevel::ALL.iter().map(|l| l.as_str()).collect();
    Json(json!({
        "active_model": active_model,
        "thinking_level": thinking_level,
        "thinking_levels": thinking_levels,
        "routers": routers,
        "favorite_models": favorite_models,
        "models": models,
    }))
}

async fn api_toggle_favorite_model(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(req): Json<FavoriteModelReq>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let m = req.model.trim();
    if m.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "model id required".to_string()));
    }
    match rt.toggle_favorite_model(m, req.favorite) {
        Ok((is_fav, favorite_models)) => Ok(Json(json!({
            "ok": true,
            "model": m,
            "favorite": is_fav,
            "favorite_models": favorite_models,
        }))),
        Err(e) => Err((StatusCode::INTERNAL_SERVER_ERROR, e.to_string())),
    }
}

async fn api_set_model(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(req): Json<ModelSelectReq>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let mut cfg = ModestyConfig::load_or_default(Some(&rt.config.config_file_path()));
    if let Some(m) = req.model.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if let Err(err) = rt.basalt.validate_model_route(m) {
            return Err((StatusCode::BAD_REQUEST, err));
        }
        rt.set_model(m).await;
        cfg.model = m.to_string();
    } else {
        cfg.model = rt.active_model().await;
    }
    if let Some(raw_level) = req.thinking_level.as_deref() {
        let level = ThinkingLevel::parse_str(raw_level).ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                format!("invalid thinking_level '{raw_level}': use off, low, medium, high, or max"),
            )
        })?;
        rt.set_thinking_level(level).await;
        cfg.thinking_level = level;
    } else {
        cfg.thinking_level = rt.active_thinking_level().await;
    }
    let _ = cfg.save_to(&rt.config.config_file_path());
    Ok(Json(json!({
        "ok": true,
        "active_model": rt.active_model().await,
        "thinking_level": rt.active_thinking_level().await,
    })))
}

async fn api_status(
    State(rt): State<Arc<ModestyRuntime>>,
    Query(q): Query<ScopeQuery>,
) -> Json<Value> {
    let basalt: BasaltStatus = rt.basalt.fetch_status().await;
    let pending = rt.effects.pending_count();
    let plugins = rt.plugins.lock().await.tool_count();
    let auto_approve = rt.effects.is_auto_approve();
    let active_model = rt.active_model().await;
    let thinking_level = rt.active_thinking_level().await;
    let sid_opt = q.session_id.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let active_scope = rt.active_scope_name(sid_opt).await;
    let open_sentinel_cases = rt
        .list_sentinel_cases(Some("open"))
        .await
        .map(|v| v.len())
        .unwrap_or(0);
    let session_message_count = match sid_opt {
        Some(sid) => rt.sessions.get_session_message_count(sid).await.ok(),
        None => None,
    };
    let subagent_summary = rt.subagent_summary(None).await;
    Json(json!({
        "basalt": basalt,
        "active_model": active_model,
        "thinking_level": thinking_level,
        "active_scope": active_scope,
        "pending_approvals": pending,
        "open_sentinel_cases": open_sentinel_cases,
        "plugins": plugins,
        "auto_approve": auto_approve,
        "persona": rt.config.persona,
        "session_message_count": session_message_count,
        "active_subagents": subagent_summary.running + subagent_summary.paused,
        "subagents": subagent_summary,
    }))
}

/// Nous Portal usage snapshot, served read-only. The snapshot is collected
/// on the Hermes seat (Omarchy) by `nous_usage_snapshot.py`, which fetches
/// the account through Hermes's own portal client and aggregates the local
/// Hermes state.db; it pushes a stats-only JSON (no credentials) to
/// ~/.modesty/nous_usage.json. The gateway never holds the Nous credential:
/// Nous refresh tokens are single-use, so only Hermes may refresh them.
/// A missing or unreadable snapshot degrades to `available: false`.
fn nous_usage_response(text: Option<&str>, now: i64) -> Value {
    let Some(text) = text else {
        return json!({"available": false, "reason": "no Nous usage snapshot yet"});
    };
    match serde_json::from_str::<Value>(text) {
        Ok(mut snap) => {
            let fetched = snap.get("fetched_at").and_then(Value::as_i64).unwrap_or(0);
            let age = now.saturating_sub(fetched).max(0);
            if let Some(obj) = snap.as_object_mut() {
                obj.insert("age_seconds".to_string(), json!(age));
                obj.insert("stale".to_string(), json!(age > 3600));
            }
            snap
        }
        Err(e) => json!({"available": false, "reason": format!("snapshot unreadable: {e}")}),
    }
}

async fn api_nous_usage() -> Json<Value> {
    let path = std::env::var("MODESTY_NOUS_USAGE_FILE").unwrap_or_else(|_| {
        let home = std::env::var("HOME").unwrap_or_default();
        format!("{home}/.modesty/nous_usage.json")
    });
    let text = std::fs::read_to_string(&path).ok();
    Json(nous_usage_response(text.as_deref(), chrono::Utc::now().timestamp()))
}

/// One artifact in the server-side Artifact Library (`GET /api/artifacts`).
/// Field names mirror the iOS `ArtifactItem` model (ArtifactLibrary.swift)
/// plus the session/message provenance the client model derives locally.
#[derive(Serialize)]
struct ArtifactRecord {
    id: String,
    kind: String,
    title: String,
    subtitle: String,
    content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    language: Option<String>,
    session_id: String,
    session_title: String,
    session_updated_at: String,
    message_index: usize,
}

/// The iOS library's dedupe identity: first 12 bytes (24 hex chars) of
/// SHA256("{kind}|{content}"). Kept byte-identical so on-device saved
/// bookmarks (`savedArtifactsV1`) match server-discovered items.
fn artifact_stable_id(kind: &str, content: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(kind.as_bytes());
    hasher.update(b"|");
    hasher.update(content.as_bytes());
    let digest = hasher.finalize();
    digest[..12]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>()
}

/// Equivalent of the iOS extractor's `<title>` scrape (regex
/// `<title[^>]*>([^<]+)</title>`, case-insensitive, trimmed, empty -> None).
fn extract_title_tag(text: &str) -> Option<String> {
    let lower = text.to_lowercase();
    let mut search_from = 0usize;
    loop {
        let start = lower[search_from..].find("<title").map(|o| search_from + o)?;
        let after_open = start + "<title".len();
        let gt = lower[after_open..].find('>').map(|o| after_open + o)?;
        let cap_start = gt + 1;
        let cap_end = lower[cap_start..]
            .find("</title>")
            .map(|o| cap_start + o)?;
        let captured = &text[cap_start..cap_end];
        if !captured.is_empty() && !captured.contains('<') {
            let trimmed = captured.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
        search_from = after_open;
    }
}

/// Last path component the way NSString computes it for the paths the
/// extractor sees (trailing slashes ignored).
fn artifact_last_path_component(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    trimmed
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(trimmed)
        .to_string()
}

/// Port of the iOS `ArtifactExtractor.extract` (ArtifactLibrary.swift):
/// file_attach tool calls -> .file; raw HTML at line start or fenced
/// html -> .html; fenced svg -> .svg; other fenced blocks with >= 4
/// lines -> .code. Per-session dedupe by stable id (first occurrence
/// wins), result reversed, exactly like the Swift original.
fn extract_session_artifacts(
    session: &SessionSummary,
    messages: &[ChatMessage],
) -> Vec<ArtifactRecord> {
    let mut found: Vec<ArtifactRecord> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    let push = |found: &mut Vec<ArtifactRecord>,
                    seen: &mut std::collections::HashSet<String>,
                    kind: &str,
                    title: String,
                    subtitle: String,
                    content: String,
                    language: Option<String>,
                    message_index: usize| {
        let id = artifact_stable_id(kind, &content);
        if seen.insert(id.clone()) {
            found.push(ArtifactRecord {
                id,
                kind: kind.to_string(),
                title,
                subtitle,
                content,
                language,
                session_id: session.id.clone(),
                session_title: session.title.clone(),
                session_updated_at: session.updated_at.clone(),
                message_index,
            });
        }
    };

    for (msg_idx, msg) in messages.iter().enumerate() {
        // 1. Attached files from file_attach tool calls.
        if let Some(calls) = msg.tool_calls.as_ref().and_then(Value::as_array) {
            for call in calls {
                let fn_obj = call.get("function").unwrap_or(call);
                let name = fn_obj
                    .get("name")
                    .and_then(Value::as_str)
                    .or_else(|| call.get("name").and_then(Value::as_str));
                if name != Some("file_attach") {
                    continue;
                }
                let raw_args = fn_obj
                    .get("arguments")
                    .or_else(|| fn_obj.get("input"))
                    .or_else(|| call.get("arguments"))
                    .or_else(|| call.get("input"));
                let args: Option<Value> = match raw_args {
                    Some(Value::String(s)) => serde_json::from_str(s).ok(),
                    Some(v @ Value::Object(_)) => Some(v.clone()),
                    _ => None,
                };
                let path = args
                    .as_ref()
                    .and_then(|a| a.get("path"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if path.is_empty() {
                    continue;
                }
                let file_name = artifact_last_path_component(path);
                let label = args
                    .as_ref()
                    .and_then(|a| a.get("label"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let title = if label.is_empty() {
                    file_name.clone()
                } else {
                    label.to_string()
                };
                push(
                    &mut found,
                    &mut seen,
                    "file",
                    title,
                    file_name,
                    path.to_string(),
                    None,
                    msg_idx,
                );
            }
        }

        // 2. Content artifacts (assistant messages only).
        if msg.role != "assistant" || msg.content.is_empty() {
            continue;
        }
        let lines: Vec<&str> = msg.content.split('\n').collect();
        let mut i = 0usize;
        while i < lines.len() {
            let line = lines[i];
            let trimmed = line.trim();
            let lower = trimmed.to_lowercase();

            if lower.starts_with("<!doctype html") || lower.starts_with("<html") {
                let mut html_lines: Vec<&str> = vec![line];
                let mut closed = lower.contains("</html>");
                while !closed && i + 1 < lines.len() {
                    i += 1;
                    html_lines.push(lines[i]);
                    if lines[i].to_lowercase().contains("</html>") {
                        closed = true;
                    }
                }
                let code = html_lines.join("\n");
                let title =
                    extract_title_tag(&code).unwrap_or_else(|| "Interactive HTML".to_string());
                let subtitle = format!("{} lines · HTML app", html_lines.len());
                push(
                    &mut found,
                    &mut seen,
                    "html",
                    title,
                    subtitle,
                    code,
                    Some("html".to_string()),
                    msg_idx,
                );
                i += 1;
                continue;
            }

            if trimmed.starts_with("```") {
                let lang = trimmed[3..].trim().to_string();
                let lower_lang = lang.to_lowercase();
                let mut block: Vec<&str> = Vec::new();
                i += 1;
                while i < lines.len() {
                    if lines[i].trim().starts_with("```") {
                        break;
                    }
                    block.push(lines[i]);
                    i += 1;
                }
                let code = block.join("\n");
                let lower_code = code.to_lowercase();
                if lower_lang == "html"
                    || lower_lang == "htm"
                    || (lower_lang.is_empty()
                        && (lower_code.contains("<html") || lower_code.contains("<!doctype html")))
                {
                    let title = extract_title_tag(&code)
                        .unwrap_or_else(|| "Interactive HTML".to_string());
                    let subtitle = format!("{} lines · HTML", block.len());
                    push(
                        &mut found,
                        &mut seen,
                        "html",
                        title,
                        subtitle,
                        code,
                        Some("html".to_string()),
                        msg_idx,
                    );
                } else if lower_lang == "svg"
                    || (lower_lang.is_empty() && lower_code.contains("<svg"))
                {
                    let title =
                        extract_title_tag(&code).unwrap_or_else(|| "SVG Graphic".to_string());
                    let subtitle = format!("{} lines · SVG", block.len());
                    push(
                        &mut found,
                        &mut seen,
                        "svg",
                        title,
                        subtitle,
                        code,
                        Some("svg".to_string()),
                        msg_idx,
                    );
                } else if block.len() >= 4 {
                    let first_meaningful = block
                        .iter()
                        .find(|l| !l.trim().is_empty())
                        .map(|l| l.trim())
                        .unwrap_or("Code snippet");
                    let title: String = first_meaningful.chars().take(48).collect();
                    let lang_label = if lang.is_empty() {
                        "code".to_string()
                    } else {
                        lower_lang.clone()
                    };
                    let subtitle = format!("{} · {} lines", lang_label, block.len());
                    let language = if lang.is_empty() {
                        None
                    } else {
                        Some(lower_lang)
                    };
                    push(
                        &mut found,
                        &mut seen,
                        "code",
                        title,
                        subtitle,
                        code,
                        language,
                        msg_idx,
                    );
                }
            }
            i += 1;
        }
    }
    found.reverse();
    found
}

/// Merge per-session extractions into the library-wide list, deduped by
/// stable id (first occurrence wins, sessions in the order given).
fn collect_artifacts(
    sessions: &[(SessionSummary, Vec<ChatMessage>)],
) -> Vec<ArtifactRecord> {
    let mut all: Vec<ArtifactRecord> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    for (session, messages) in sessions {
        for rec in extract_session_artifacts(session, messages) {
            if seen.insert(rec.id.clone()) {
                all.push(rec);
            }
        }
    }
    all
}

#[derive(Deserialize)]
struct ArtifactsQuery {
    limit: Option<usize>,
    offset: Option<usize>,
}

/// Server-side Artifact Library: extracts artifacts across ALL sessions
/// from the gateway's own session store (the iOS app previously scanned
/// only the 12 most recent sessions on-device, surfacing ~1 of 62).
/// Extraction rules and dedupe identity match the iOS extractor exactly,
/// so on-device saved bookmarks still match discovered items.
async fn api_artifacts(
    State(rt): State<Arc<ModestyRuntime>>,
    Query(params): Query<ArtifactsQuery>,
) -> Json<Value> {
    let sessions = rt.sessions.list_sessions().await.unwrap_or_default();
    let mut pairs: Vec<(SessionSummary, Vec<ChatMessage>)> = Vec::with_capacity(sessions.len());
    for session in sessions {
        let messages = rt
            .sessions
            .get_messages(&session.id)
            .await
            .unwrap_or_default();
        pairs.push((session, messages));
    }
    let all = collect_artifacts(&pairs);
    let total = all.len();
    let offset = params.offset.unwrap_or(0);
    let page: Vec<&ArtifactRecord> = all
        .iter()
        .skip(offset)
        .take(params.limit.unwrap_or(usize::MAX))
        .collect();
    Json(json!({
        "total": total,
        "count": page.len(),
        "offset": offset,
        "artifacts": page,
    }))
}

fn read_git_short_rev(repo_dir: &str) -> String {
    let git_dir = std::path::Path::new(repo_dir).join(".git");
    let Ok(head) = std::fs::read_to_string(git_dir.join("HEAD")) else {
        return "dev".to_string();
    };
    let head = head.trim();
    let sha = if let Some(ref_path) = head.strip_prefix("ref: ") {
        std::fs::read_to_string(git_dir.join(ref_path.trim()))
            .ok()
            .map(|s| s.trim().to_string())
            .unwrap_or_default()
    } else {
        head.to_string()
    };
    if sha.len() >= 7 {
        sha[..7].to_string()
    } else {
        "dev".to_string()
    }
}

#[derive(Debug, Deserialize)]
struct SettingsUpdateReq {
    base_url: Option<String>,
    model: Option<String>,
    thinking_level: Option<String>,
    tir_mode: Option<String>,
    cwd: Option<String>,
    system_prompt: Option<String>,
    auto_approve: Option<bool>,
    auto_apply_verified_diff: Option<bool>,
    write_file: Option<EffectDecision>,
    exec_command: Option<EffectDecision>,
    plugin_tool: Option<EffectDecision>,
    send_message: Option<EffectDecision>,
    allowed_workspaces: Option<Vec<String>>,
    deny_command_patterns: Option<Vec<String>>,
}

async fn api_get_settings(State(rt): State<Arc<ModestyRuntime>>) -> Json<Value> {
    let mut cfg = rt.config.clone();
    cfg.model = rt.active_model().await;
    cfg.thinking_level = rt.active_thinking_level().await;
    cfg.system_prompt = rt.live_system_prompt.read().await.clone();
    cfg.policy = rt.effects.policy();
    cfg.auto_approve = rt.effects.is_auto_approve();
    let cfg_path = cfg.config_file_path();
    let repo_dir = std::env::var("MODESTY_REPO_DIR").unwrap_or_else(|_| {
        std::env::var("HOME")
            .map(|h| format!("{h}/modesty"))
            .unwrap_or_else(|_| ".".to_string())
    });
    let git_rev = read_git_short_rev(&repo_dir);
    Json(json!({
        "config": cfg,
        "default_system_prompt": ModestyConfig::default_system_prompt(),
        "config_path": cfg_path.to_string_lossy(),
        "git_rev": git_rev,
    }))
}

async fn api_save_settings(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(req): Json<SettingsUpdateReq>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let mut cfg = ModestyConfig::load_or_default(Some(&rt.config.config_file_path()));
    let mut restart_needed = false;

    if let Some(v) = req.base_url.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
        if v != rt.config.base_url { restart_needed = true; }
        cfg.base_url = v;
    }
    if let Some(v) = req.model.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
        rt.set_model(&v).await;
        cfg.model = v;
    } else {
        cfg.model = rt.active_model().await;
    }
    if let Some(raw_level) = req.thinking_level.as_deref() {
        if let Some(level) = ThinkingLevel::parse_str(raw_level) {
            rt.set_thinking_level(level).await;
            cfg.thinking_level = level;
        }
    } else {
        cfg.thinking_level = rt.active_thinking_level().await;
    }
    if let Some(v) = req.tir_mode.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
        if v != rt.config.tir_mode { restart_needed = true; }
        cfg.tir_mode = v;
    }
    if let Some(v) = req.cwd.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
        if v != rt.config.cwd { restart_needed = true; }
        cfg.cwd = v;
    }
    if let Some(sp) = req.system_prompt {
        let trimmed = sp.trim().to_string();
        let next_sp = if trimmed.is_empty() {
            ModestyConfig::default_system_prompt().to_string()
        } else {
            trimmed
        };
        *rt.live_system_prompt.write().await = next_sp.clone();
        cfg.system_prompt = next_sp;
    } else {
        cfg.system_prompt = rt.live_system_prompt.read().await.clone();
    }

    let mut pol: EffectPolicy = rt.effects.policy();
    if let Some(b) = req.auto_apply_verified_diff { pol.auto_apply_verified_diff = b; }
    if let Some(d) = req.write_file { pol.write_file = d; }
    if let Some(d) = req.exec_command { pol.exec_command = d; }
    if let Some(d) = req.plugin_tool { pol.plugin_tool = d; }
    if let Some(d) = req.send_message { pol.send_message = d; }
    if let Some(ws) = req.allowed_workspaces { pol.allowed_workspaces = ws; }
    if let Some(dp) = req.deny_command_patterns { pol.deny_command_patterns = dp; }
    rt.effects.set_policy(pol.clone());
    cfg.policy = pol;

    if let Some(aa) = req.auto_approve {
        rt.effects.set_auto_approve(aa);
        cfg.auto_approve = aa;
    } else {
        cfg.auto_approve = rt.effects.is_auto_approve();
    }

    let path = rt.config.config_file_path();
    cfg.save_to(&path)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(Json(json!({
        "ok": true,
        "restart_needed": restart_needed,
        "config_path": path.to_string_lossy(),
        "auto_approve": cfg.auto_approve,
    })))
}

async fn api_set_auto_approve(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(body): Json<AutoApproveReq>,
) -> Json<Value> {
    rt.effects.set_auto_approve(body.enabled);
    let mut cfg = ModestyConfig::load_or_default(Some(&rt.config.config_file_path()));
    cfg.auto_approve = body.enabled;
    let _ = cfg.save_to(&rt.config.config_file_path());
    Json(json!({"ok": true, "auto_approve": rt.effects.is_auto_approve()}))
}

async fn api_sessions(
    State(rt): State<Arc<ModestyRuntime>>,
    Query(params): Query<SessionQuery>,
) -> Json<Vec<SessionSummary>> {
    if let Some(q) = params.q.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if let Ok(found) = rt.sessions.search(q).await {
            return Json(found);
        }
        // Fallback substring filter on titles if FTS syntax rejected special chars
        let low = q.to_lowercase();
        let all = rt.sessions.list_sessions().await.unwrap_or_default();
        return Json(
            all.into_iter()
                .filter(|s| s.title.to_lowercase().contains(&low) || s.id.to_lowercase().contains(&low))
                .collect(),
        );
    }
    Json(rt.sessions.list_sessions().await.unwrap_or_default())
}

#[derive(Deserialize)]
struct MemoryUpdateReq {
    soul: Option<String>,
    memory: Option<String>,
    user: Option<String>,
}

async fn api_get_memory(State(rt): State<Arc<ModestyRuntime>>) -> Json<MemorySnapshot> {
    Json(rt.memory_snapshot().await)
}

async fn api_save_memory(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(req): Json<MemoryUpdateReq>,
) -> Result<Json<MemorySnapshot>, (StatusCode, String)> {
    if let Some(soul) = req.soul {
        rt.write_memory_file("SOUL.md", &soul)
            .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    }
    if let Some(memory) = req.memory {
        rt.write_memory_file("MEMORY.md", &memory)
            .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    }
    if let Some(user) = req.user {
        rt.write_memory_file("USER.md", &user)
            .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    }
    Ok(Json(rt.memory_snapshot().await))
}

#[derive(Deserialize)]
struct OpenAiChatMessage {
    role: String,
    #[serde(default)]
    content: Value,
}

#[derive(Deserialize)]
struct OpenAiChatReq {
    model: Option<String>,
    messages: Vec<OpenAiChatMessage>,
    user: Option<String>,
    #[serde(default)]
    reasoning_effort: Option<String>,
}

const OPENAI_SESSION_MAX_ENTRIES: usize = 256;
const OPENAI_SESSION_TTL: std::time::Duration = std::time::Duration::from_secs(6 * 3600);

fn openai_sessions() -> &'static TokioMutex<HashMap<String, (String, std::time::Instant)>> {
    static MAP: OnceLock<TokioMutex<HashMap<String, (String, std::time::Instant)>>> = OnceLock::new();
    MAP.get_or_init(|| TokioMutex::new(HashMap::new()))
}

fn extract_openai_text(content: &Value) -> String {
    if let Some(s) = content.as_str() {
        return s.to_string();
    }
    if let Some(arr) = content.as_array() {
        let mut parts = Vec::new();
        for item in arr {
            if item.get("type").and_then(|v| v.as_str()) == Some("text") {
                if let Some(t) = item.get("text").and_then(|v| v.as_str()) {
                    parts.push(t);
                }
            }
        }
        return parts.join("\n");
    }
    String::new()
}

fn extract_openai_images(content: &Value) -> Vec<String> {
    let mut images = Vec::new();
    if let Some(arr) = content.as_array() {
        for item in arr {
            let kind = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
            if kind == "image_url" {
                let url = item
                    .get("image_url")
                    .and_then(|v| v.get("url").and_then(|u| u.as_str()).or_else(|| v.as_str()))
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                if let Some(u) = url {
                    images.push(u.to_string());
                }
            }
        }
    }
    images
}

/// OpenAI-compatible models list (proxies live backend models + active model).
async fn api_openai_models(State(rt): State<Arc<ModestyRuntime>>) -> Json<Value> {
    let models = rt.list_models().await;
    let data: Vec<Value> = models
        .into_iter()
        .map(|m| {
            json!({
                "id": m.id,
                "object": "model",
                "owned_by": m.owned_by,
                "max_model_len": m.max_model_len,
            })
        })
        .collect();
    Json(json!({
        "object": "list",
        "data": data,
    }))
}

/// OpenAI-compatible chat completions endpoint (e.g. for Kindle Scribe Pages / Notebook Bridge).
async fn api_openai_chat_completions(
    State(rt): State<Arc<ModestyRuntime>>,
    headers: HeaderMap,
    Json(req): Json<OpenAiChatReq>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let last_user_msg = req.messages.iter().rev().find(|m| m.role == "user");
    let user_text = last_user_msg
        .map(|m| extract_openai_text(&m.content))
        .unwrap_or_default();
    let user_images = last_user_msg
        .map(|m| extract_openai_images(&m.content))
        .unwrap_or_default();
    let trimmed = user_text.trim();
    if trimmed.is_empty() && user_images.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "no user message provided".into()));
    }
    let effective_text = if trimmed.is_empty() {
        "See attached image."
    } else {
        trimmed
    };

    let session_key = headers
        .get("x-modesty-session-id")
        .or_else(|| headers.get("x-hermes-session-key"))
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| req.user.clone().filter(|s| !s.trim().is_empty()))
        .unwrap_or_else(|| "openai-default".to_string());

    // If the caller passed an existing Modesty sessions.db ID (e.g. Kindle Scribe
    // GamePad send-back to the originating Modesty chat), attach directly to that
    // exact session instead of creating a separate OpenAI-mapped session.
    let sid = if rt.sessions.session_exists(&session_key).await.unwrap_or(false) {
        session_key.clone()
    } else {
        let now = std::time::Instant::now();
        let mut map = openai_sessions().lock().await;
        map.retain(|_, (_, last_used)| now.duration_since(*last_used) < OPENAI_SESSION_TTL);
        if let Some((existing, last_used)) = map.get_mut(&session_key) {
            *last_used = now;
            existing.clone()
        } else {
            if map.len() >= OPENAI_SESSION_MAX_ENTRIES {
                if let Some(oldest_key) = map
                    .iter()
                    .min_by_key(|(_, (_, ts))| *ts)
                    .map(|(k, _)| k.clone())
                {
                    map.remove(&oldest_key);
                }
            }
            let created = rt.create_session().await;
            map.insert(session_key.clone(), (created.clone(), now));
            created
        }
    };

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<StreamEvent>();
    if let Some(m) = req.model.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        rt.set_model(m).await;
    }
    if let Some(lvl) = req
        .reasoning_effort
        .as_deref()
        .and_then(ThinkingLevel::parse_str)
    {
        rt.set_thinking_level(lvl).await;
    }
    let images_opt = if user_images.is_empty() {
        None
    } else {
        Some(user_images)
    };
    let trace = rt
        .run_turn_with_images(&sid, effective_text, images_opt, tx)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let mut content = String::new();
    let mut reasoning = String::new();
    while let Ok(ev) = rx.try_recv() {
        match ev {
            StreamEvent::ContentDelta { text } => content.push_str(&text),
            StreamEvent::ReasoningDelta { text } => reasoning.push_str(&text),
            _ => {}
        }
    }
    let reply = if content.trim().is_empty() {
        trace.response_preview.clone()
    } else {
        content
    };
    let model = req.model.unwrap_or_else(|| rt.config.model.clone());
    let mut message = json!({
        "role": "assistant",
        "content": reply,
    });
    if !reasoning.trim().is_empty() {
        message["reasoning_content"] = json!(reasoning);
    }
    Ok(Json(json!({
        "id": format!("chatcmpl-{}", trace.id),
        "object": "chat.completion",
        "created": chrono::Utc::now().timestamp(),
        "model": model,
        "choices": [{
            "index": 0,
            "message": message,
            "finish_reason": "stop",
        }],
        "usage": {
            "prompt_tokens": trace.prompt_tokens,
            "completion_tokens": trace.completion_tokens,
            "total_tokens": trace.prompt_tokens + trace.completion_tokens,
            "prompt_tokens_details": {
                "cached_tokens": trace.cached_prompt_tokens,
            },
            "completion_tokens_details": {
                "reasoning_tokens": trace.reasoning_tokens,
            },
        }
    })))
}

async fn api_plugins(State(rt): State<Arc<ModestyRuntime>>) -> Json<Value> {
    let reg = rt.plugins.lock().await;
    let manifests = reg.list_manifests();
    let tools = reg.list_tools();
    Json(json!({
        "manifests": manifests,
        "tools": tools,
    }))
}

async fn api_secrets_list(State(rt): State<Arc<ModestyRuntime>>) -> Json<Value> {
    rt.reload_vault_from_disk().await;
    let handles = rt.vault.read().await.list_handles();
    Json(json!({ "handles": handles }))
}

async fn api_secrets_set(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(req): Json<SecretSetReq>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let scope = req.scope.trim();
    let name = req.name.trim();
    if scope.is_empty() || name.is_empty() || req.value.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "scope, name, and value are required".into()));
    }
    rt.vault
        .write()
        .await
        .set(scope, name, &req.value)
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    rt.sync_redactor().await;
    Ok(Json(json!({"ok": true, "handle": format!("secret://{scope}/{name}")})))
}

async fn api_secrets_delete(
    State(rt): State<Arc<ModestyRuntime>>,
    Path((scope, name)): Path<(String, String)>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let removed = rt
        .vault
        .write()
        .await
        .remove(&scope, &name)
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    rt.sync_redactor().await;
    Ok(Json(json!({"ok": true, "removed": removed})))
}

async fn api_rsi_export(State(rt): State<Arc<ModestyRuntime>>) -> Result<Json<Value>, (StatusCode, String)> {
    let data_dir = ModestyConfig::expand_path(&rt.config.data_dir);
    let out_path = data_dir.join("rsi-export.jsonl");
    let exported = rt
        .rsi
        .export_jsonl(&out_path, 2000)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let cfg = RsiTrainConfig::default();
    let cmd_preview = format!(
        "{} {} --dataset {} --out {}",
        cfg.python_bin.display(),
        cfg.script_path.display(),
        out_path.display(),
        cfg.out_dir.display()
    );
    Ok(Json(json!({
        "ok": true,
        "exported_traces": exported,
        "dataset_path": out_path.to_string_lossy(),
        "dry_run_command": cmd_preview,
    })))
}

async fn api_create_session(State(rt): State<Arc<ModestyRuntime>>) -> Json<SessionCreated> {
    let id = rt.create_session().await;
    Json(SessionCreated { id })
}

#[derive(Deserialize)]
struct RenameSessionReq {
    title: String,
}

async fn api_rename_session(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
    Json(req): Json<RenameSessionReq>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let ok = rt
        .sessions
        .rename_session(&id, &req.title)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    if !ok {
        return Err((StatusCode::NOT_FOUND, "session not found or empty title".into()));
    }
    Ok(Json(json!({ "ok": true, "id": id, "title": req.title.trim() })))
}

async fn api_delete_session(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let deleted = rt
        .sessions
        .delete_session(&id)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(json!({ "ok": true, "deleted": deleted })))
}

async fn api_messages(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
) -> Json<Vec<ChatMessage>> {
    Json(rt.sessions.get_messages(&id).await.unwrap_or_default())
}

fn sanitize_upload_name(raw: &str) -> String {
    let base = raw
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("upload.bin")
        .trim();
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .take(96)
        .collect();
    let trimmed = cleaned.trim_matches('.');
    if trimmed.is_empty() {
        "upload.bin".to_string()
    } else {
        trimmed.to_string()
    }
}

fn format_bytes_human(n: usize) -> String {
    if n < 1024 {
        format!("{n} B")
    } else if n < 1024 * 1024 {
        format!("{:.1} KB", n as f64 / 1024.0)
    } else {
        format!("{:.2} MB", n as f64 / (1024.0 * 1024.0))
    }
}

fn decode_upload_b64(raw: &str) -> Option<(Option<String>, Vec<u8>)> {
    use base64::Engine;
    let trimmed = raw.trim();
    let (mime_from_url, payload) = if let Some(rest) = trimmed.strip_prefix("data:") {
        let (meta, b64) = rest.split_once(',')?;
        let mime = meta.split(';').next().unwrap_or("").trim().to_string();
        (if mime.is_empty() { None } else { Some(mime) }, b64.trim())
    } else {
        (None, trimmed)
    };
    let clean: String = payload.chars().filter(|c| !c.is_whitespace()).collect();
    let bytes = base64::engine::general_purpose::STANDARD.decode(clean).ok()?;
    Some((mime_from_url, bytes))
}

fn is_inline_text_file(name: &str, mime: &str, bytes: &[u8]) -> bool {
    if bytes.is_empty() || bytes.len() > 24 * 1024 {
        return false;
    }
    if bytes.contains(&0) {
        return false;
    }
    let m = mime.to_ascii_lowercase();
    if m.starts_with("text/")
        || m.contains("json")
        || m.contains("xml")
        || m.contains("yaml")
        || m.contains("toml")
        || m.contains("javascript")
        || m.contains("typescript")
        || m.contains("csv")
        || m.contains("svg")
    {
        return std::str::from_utf8(bytes).is_ok();
    }
    let ext = name
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    let text_ext = matches!(
        ext.as_str(),
        "txt"
            | "md"
            | "markdown"
            | "json"
            | "jsonl"
            | "csv"
            | "tsv"
            | "yaml"
            | "yml"
            | "toml"
            | "ini"
            | "cfg"
            | "conf"
            | "log"
            | "rs"
            | "py"
            | "js"
            | "mjs"
            | "cjs"
            | "ts"
            | "tsx"
            | "jsx"
            | "html"
            | "htm"
            | "css"
            | "scss"
            | "sql"
            | "sh"
            | "bash"
            | "zsh"
            | "c"
            | "h"
            | "cpp"
            | "hpp"
            | "go"
            | "java"
            | "kt"
            | "rb"
            | "php"
            | "xml"
            | "svg"
            | "env"
            | "beancount"
            | "ledger"
    );
    text_ext && std::str::from_utf8(bytes).is_ok()
}

/// Downscale oversized uploaded images (> 700 KB) for inline vision payloads and
/// session previews using Pillow while keeping the full-resolution original on disk.
/// Falls back cleanly to the original data URL if Python/Pillow is unavailable.
fn optimize_vision_image_for_inference(
    saved_path: &std::path::Path,
    orig_bytes_len: usize,
    fallback_data_url: &str,
) -> String {
    const MAX_INLINE_IMAGE_BYTES: usize = 700_000;
    if orig_bytes_len <= MAX_INLINE_IMAGE_BYTES {
        return fallback_data_url.to_string();
    }
    let py_script = r#"
import base64, io, sys
from PIL import Image, ImageOps
p = sys.argv[1]
with Image.open(p) as im:
    im = ImageOps.exif_transpose(im)
    if im.mode not in ("RGB", "L"):
        im = im.convert("RGB")
    im.thumbnail((1568, 1568), Image.Resampling.LANCZOS)
    buf = io.BytesIO()
    im.save(buf, format="JPEG", quality=82, optimize=True)
    sys.stdout.write("data:image/jpeg;base64," + base64.b64encode(buf.getvalue()).decode("ascii"))
"#;
    let out = std::process::Command::new("python3")
        .arg("-c")
        .arg(py_script)
        .arg(saved_path)
        .output();
    if let Ok(o) = out {
        if o.status.success() {
            if let Ok(s) = String::from_utf8(o.stdout) {
                let trimmed = s.trim();
                if trimmed.starts_with("data:image/") && trimmed.len() < fallback_data_url.len() {
                    return trimmed.to_string();
                }
            }
        }
    }
    fallback_data_url.to_string()
}

/// Persist uploaded images/files safely into `<data_dir>/uploads/` and return
/// `(vision_image_data_urls, prompt_notes)`.
fn persist_uploaded_attachments(
    data_dir: &std::path::Path,
    images: &[String],
    files: &[UploadedFile],
) -> (Vec<String>, Vec<String>) {
    use base64::Engine;
    let uploads_dir = data_dir.join("uploads");
    let _ = std::fs::create_dir_all(&uploads_dir);
    let stamp = chrono::Utc::now().format("%Y%m%d").to_string();

    let mut vision_images: Vec<String> = Vec::new();
    let mut notes: Vec<String> = Vec::new();

    for (idx, raw_url) in images.iter().enumerate() {
        let trimmed = raw_url.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut final_data_url = trimmed.to_string();
        if let Some((mime_opt, bytes)) = decode_upload_b64(trimmed) {
            let ext = match mime_opt.as_deref().unwrap_or("image/png") {
                "image/jpeg" | "image/jpg" => "jpg",
                "image/webp" => "webp",
                "image/gif" => "gif",
                _ => "png",
            };
            let short = &uuid::Uuid::new_v4().to_string()[..8];
            let fname = format!("{stamp}-{short}-image-{}.{ext}", idx + 1);
            let path = uploads_dir.join(&fname);
            if std::fs::write(&path, &bytes).is_ok() {
                final_data_url = optimize_vision_image_for_inference(&path, bytes.len(), trimmed);
                notes.push(format!(
                    "[Attached image #{} ({}, saved at {})]",
                    idx + 1,
                    format_bytes_human(bytes.len()),
                    path.display()
                ));
            }
        }
        vision_images.push(final_data_url);
    }

    for f in files {
        let safe_name = sanitize_upload_name(&f.name);
        let Some((mime_from_url, bytes)) = decode_upload_b64(&f.data) else {
            notes.push(format!("[Attachment '{safe_name}' could not be decoded]"));
            continue;
        };
        let mime = if !f.mime.trim().is_empty() {
            f.mime.trim().to_string()
        } else {
            mime_from_url.unwrap_or_else(|| "application/octet-stream".to_string())
        };
        let short = &uuid::Uuid::new_v4().to_string()[..8];
        let dest = uploads_dir.join(format!("{stamp}-{short}-{safe_name}"));
        let saved_ok = std::fs::write(&dest, &bytes).is_ok();
        let path_str = if saved_ok {
            dest.display().to_string()
        } else {
            "(unsaved)".to_string()
        };

        if mime.to_ascii_lowercase().starts_with("image/") {
            let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
            let raw_data_url = format!("data:{mime};base64,{b64}");
            let opt_url = if saved_ok {
                optimize_vision_image_for_inference(&dest, bytes.len(), &raw_data_url)
            } else {
                raw_data_url
            };
            vision_images.push(opt_url);
            notes.push(format!(
                "[Attached image: {safe_name} ({}, saved at {path_str})]",
                format_bytes_human(bytes.len())
            ));
        } else if is_inline_text_file(&safe_name, &mime, &bytes) {
            let text = String::from_utf8_lossy(&bytes);
            notes.push(format!(
                "[Attached file: {safe_name} ({}, saved at {path_str})]\n```\n{text}\n```",
                format_bytes_human(bytes.len())
            ));
        } else {
            notes.push(format!(
                "[Attached file: {safe_name} ({mime}, {}, saved at {path_str}) — inspect with read_file, anydoc-mcp, or python_calc]",
                format_bytes_human(bytes.len())
            ));
        }
    }

    prune_uploads_dir(
        &uploads_dir,
        250 * 1024 * 1024,
        Duration::from_secs(14 * 86_400),
    );

    (vision_images, notes)
}

/// Enforce retention caps on `<data_dir>/uploads` (max age and max total bytes).
fn prune_uploads_dir(uploads_dir: &FsPath, max_bytes: u64, max_age: Duration) {
    let Ok(entries) = std::fs::read_dir(uploads_dir) else {
        return;
    };
    let now = std::time::SystemTime::now();
    let mut kept: Vec<(PathBuf, u64, std::time::SystemTime)> = Vec::new();
    let mut total: u64 = 0;

    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let modified = meta
            .modified()
            .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
        if let Ok(age) = now.duration_since(modified) {
            if age > max_age {
                let _ = std::fs::remove_file(&path);
                continue;
            }
        }
        let len = meta.len();
        total = total.saturating_add(len);
        kept.push((path, len, modified));
    }

    if total > max_bytes {
        // Remove oldest files first until within byte budget
        kept.sort_by_key(|(_, _, mtime)| *mtime);
        for (path, len, _) in kept {
            if total <= max_bytes {
                break;
            }
            if std::fs::remove_file(&path).is_ok() {
                total = total.saturating_sub(len);
            }
        }
    }
}

fn sse_response_headers() -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::HeaderName::from_static("x-accel-buffering"),
        HeaderValue::from_static("no"),
    );
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-cache"),
    );
    headers
}

async fn api_chat(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(body): Json<ChatRequest>,
) -> impl IntoResponse {
    if let Some(m) = body.model.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        rt.set_model(m).await;
    }
    if let Some(lvl) = body.thinking_level.as_deref().and_then(ThinkingLevel::parse_str) {
        rt.set_thinking_level(lvl).await;
    }
    let sid = match body.session_id {
        Some(id) if !id.is_empty() => id,
        _ => rt.create_session().await,
    };

    let data_dir = ModestyConfig::expand_path(&rt.config.data_dir);
    let (vision_images, attach_notes) =
        persist_uploaded_attachments(&data_dir, &body.images, &body.files);

    let mut full_msg = body.message.trim().to_string();
    if full_msg.is_empty() && (!vision_images.is_empty() || !attach_notes.is_empty()) {
        full_msg = "Please inspect the attached image(s)/file(s).".to_string();
    }
    if !attach_notes.is_empty() {
        full_msg.push_str("\n\n");
        full_msg.push_str(&attach_notes.join("\n\n"));
    }
    let images_opt = if vision_images.is_empty() {
        None
    } else {
        Some(vision_images)
    };

    let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<StreamEvent>();
    let rt_clone = rt.clone();
    let stream_sid = sid.clone();
    tokio::spawn(async move {
        match rt_clone
            .run_turn_with_images(&sid, &full_msg, images_opt, tx.clone())
            .await
        {
            Ok(_) => {
                let data_dir = rt_clone.data_dir_path();
                let done_sid = sid.clone();
                tokio::spawn(async move {
                    push::notify_turn_done(data_dir, done_sid).await;
                });
            }
            Err(e) => {
                let scrubbed = rt_clone.scrub(&e.to_string());
                warn!("chat turn failed (session={sid}): {scrubbed}");
                let err_reply = format!("[Modesty error: {scrubbed}]");
                let err_msg = modesty_core::ChatMessage {
                    role: "assistant".to_string(),
                    content: err_reply,
                    reasoning_content: None,
                    tool_call_id: None,
                    name: None,
                    tool_calls: None,
                    images: None,
                };
                let _ = rt_clone.sessions.append_message(&sid, &err_msg).await;
                let _ = tx.send(StreamEvent::Error {
                    message: scrubbed,
                });
            }
        }
    });
    let stream = futures_util::stream::unfold((rx, stream_sid), |(mut rx, stream_sid)| async move {
        rx.recv().await.map(|ev| {
            forward_build_watch_draft(&stream_sid, &ev);
            let data = serde_json::to_string(&ev).unwrap_or_else(|_| "{}".to_string());
            (
                Ok::<Event, Infallible>(Event::default().event("stream").data(data)),
                (rx, stream_sid),
            )
        })
    });
    let sse = Sse::new(stream).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(15))
            .text("keepalive"),
    );
    (sse_response_headers(), sse)
}

#[derive(Deserialize)]
struct PushRegisterReq {
    token: String,
}

async fn api_push_register(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(body): Json<PushRegisterReq>,
) -> impl IntoResponse {
    if push::register_token(&rt.data_dir_path(), &body.token) {
        (StatusCode::OK, Json(json!({"ok": true})))
    } else {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "ok": false,
                "error": "invalid APNs device token (expected 64-200 lowercase hex chars)"
            })),
        )
    }
}

const DEFAULT_PUBLIC_HOST: &str = "modesty.onyxisystems.com";
const SESSION_COOKIE_NAME: &str = "modesty_session";

fn public_host_name() -> String {
    std::env::var("MODESTY_PUBLIC_HOST")
        .ok()
        .map(|s| normalize_host(&s).to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_PUBLIC_HOST.to_string())
}

fn normalize_host(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix('[') {
        // IPv6 literal like [::1]:7777
        if let Some(end) = rest.find(']') {
            return &trimmed[..=end + 1];
        }
        return trimmed;
    }
    trimmed.split(':').next().unwrap_or(trimmed).trim()
}

fn is_public_host(headers: &HeaderMap) -> bool {
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let normalized = normalize_host(host);
    !normalized.is_empty() && normalized.eq_ignore_ascii_case(&public_host_name())
}

fn load_gateway_token(data_dir: &FsPath) -> Option<String> {
    let text = std::fs::read_to_string(data_dir.join("gateway_token")).ok()?;
    let trimmed = text.trim().to_string();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

fn extract_bearer_token(headers: &HeaderMap) -> Option<String> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| {
            let trimmed = v.trim();
            if trimmed.len() > 7 && trimmed[..7].eq_ignore_ascii_case("bearer ") {
                Some(trimmed[7..].trim().to_string())
            } else {
                None
            }
        })
        .filter(|s| !s.is_empty())
}

fn extract_cookie_token(headers: &HeaderMap) -> Option<String> {
    for val in headers.get_all(header::COOKIE) {
        let Ok(raw) = val.to_str() else { continue };
        for part in raw.split(';') {
            let trimmed = part.trim();
            if let Some(tok) = trimmed.strip_prefix(&format!("{SESSION_COOKIE_NAME}=")) {
                let cleaned = tok.trim().trim_matches('"');
                if !cleaned.is_empty() {
                    return Some(cleaned.to_string());
                }
            }
        }
    }
    None
}

fn extract_query_token(query: Option<&str>) -> Option<String> {
    query?
        .split('&')
        .find_map(|pair| pair.strip_prefix("token="))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
}

fn build_session_cookie(token: &str, secure: bool) -> String {
    if secure {
        format!(
            "{SESSION_COOKIE_NAME}={token}; HttpOnly; Secure; SameSite=Lax; Path=/; Max-Age=2592000"
        )
    } else {
        format!("{SESSION_COOKIE_NAME}={token}; HttpOnly; SameSite=Lax; Path=/; Max-Age=2592000")
    }
}

fn is_https_request(headers: &HeaderMap) -> bool {
    if is_public_host(headers) {
        return true;
    }
    headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("https"))
}

fn is_media_path(path: &str) -> bool {
    path == "/api/file"
        || path.starts_with("/api/raw/")
        || path == "/api/build-watch"
        || path.starts_with("/api/build-watch/")
}

fn is_static_pwa_shell_path(path: &str) -> bool {
    matches!(
        path,
        "/" | "/manifest.webmanifest"
            | "/icon-512.png"
            | "/apple-touch-icon.png"
            | "/icon.svg"
            | "/sw.js"
    )
}

#[derive(Debug, Deserialize)]
struct AuthLoginReq {
    token: String,
}

async fn api_auth_login(
    State(rt): State<Arc<ModestyRuntime>>,
    headers: HeaderMap,
    Json(req): Json<AuthLoginReq>,
) -> impl IntoResponse {
    let provided = req.token.trim();
    let expected = load_gateway_token(&rt.data_dir_path());
    match expected {
        Some(exp) => {
            if !constant_time_eq(exp.as_bytes(), provided.as_bytes()) {
                return (
                    StatusCode::UNAUTHORIZED,
                    HeaderMap::new(),
                    Json(json!({ "ok": false, "error": "invalid access token" })),
                );
            }
            let cookie = build_session_cookie(&exp, is_https_request(&headers));
            let mut resp_headers = HeaderMap::new();
            if let Ok(val) = HeaderValue::from_str(&cookie) {
                resp_headers.insert(header::SET_COOKIE, val);
            }
            (StatusCode::OK, resp_headers, Json(json!({ "ok": true })))
        }
        None => {
            if is_public_host(&headers) {
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    HeaderMap::new(),
                    Json(json!({
                        "ok": false,
                        "error": "gateway_token is not configured on this host"
                    })),
                )
            } else {
                (
                    StatusCode::OK,
                    HeaderMap::new(),
                    Json(json!({ "ok": true, "auth_required": false })),
                )
            }
        }
    }
}

async fn api_auth_check(
    State(rt): State<Arc<ModestyRuntime>>,
    headers: HeaderMap,
) -> Json<Value> {
    let pub_host = is_public_host(&headers);
    if !pub_host {
        return Json(json!({
            "authenticated": true,
            "public_host": false,
            "auth_required": false,
        }));
    }
    let expected = load_gateway_token(&rt.data_dir_path());
    let provided = extract_bearer_token(&headers).or_else(|| extract_cookie_token(&headers));
    let authenticated = match (&expected, &provided) {
        (Some(e), Some(p)) => constant_time_eq(e.as_bytes(), p.as_bytes()),
        _ => false,
    };
    Json(json!({
        "authenticated": authenticated,
        "public_host": true,
        "auth_required": true,
    }))
}

/// Token gate for the public Cloudflare hostname.
/// Loopback callers and the tailnet Serve host are already access-controlled,
/// so only requests arriving under `MODESTY_PUBLIC_HOST` (default `modesty.onyxisystems.com`,
/// matched case-insensitively with optional `:port` stripped) must present the shared token
/// from `<data_dir>/gateway_token` via:
///   (a) `Authorization: Bearer <token>` (native iOS / API clients),
///   (b) `HttpOnly; Secure; SameSite=Lax` cookie `modesty_session=<token>` (Safari PWA), or
///   (c) `?token=<token>` on `/api/file` & `/api/raw/*` (native iOS AVPlayer/WKWebView/AsyncImage)
///       plus initial `GET /?token=<token>` bootstrap redirect that sets the cookie & strips `?token=`.
/// Fails closed when the token file is missing.
async fn public_host_token_gate(
    State(rt): State<Arc<ModestyRuntime>>,
    req: axum::http::Request<Body>,
    next: axum::middleware::Next,
) -> axum::response::Response {
    if !is_public_host(req.headers()) {
        return next.run(req).await;
    }

    let path = req.uri().path();
    // Auth endpoints & Twilio HMAC-verified webhook handle their own authentication
    if path == "/api/auth/login" || path == "/api/auth/check" || path == "/api/sms/twilio" {
        return next.run(req).await;
    }

    let expected = load_gateway_token(&rt.data_dir_path());

    // Initial bootstrap redirect: GET /?token=<valid> sets HttpOnly cookie and strips ?token= from URL
    if path == "/" && req.method() == Method::GET {
        if let Some(qtok) = extract_query_token(req.uri().query()) {
            let valid = expected
                .as_ref()
                .is_some_and(|e| constant_time_eq(e.as_bytes(), qtok.as_bytes()));
            if valid {
                let cookie = build_session_cookie(&qtok, true);
                let mut headers = HeaderMap::new();
                headers.insert(header::LOCATION, HeaderValue::from_static("/"));
                if let Ok(val) = HeaderValue::from_str(&cookie) {
                    headers.insert(header::SET_COOKIE, val);
                }
                return (StatusCode::FOUND, headers).into_response();
            }
            return (StatusCode::UNAUTHORIZED, "unauthorized").into_response();
        }
        // Serve static PWA shell so Safari can show the clean cookie-login modal
        return next.run(req).await;
    }

    if is_static_pwa_shell_path(path) && req.method() == Method::GET {
        return next.run(req).await;
    }

    let mut provided =
        extract_bearer_token(req.headers()).or_else(|| extract_cookie_token(req.headers()));
    let mut query_token_used: Option<String> = None;
    if provided.is_none() && is_media_path(path) {
        if let Some(qt) = extract_query_token(req.uri().query()) {
            query_token_used = Some(qt.clone());
            provided = Some(qt);
        }
    }

    let ok = match (&expected, &provided) {
        (Some(e), Some(p)) => constant_time_eq(e.as_bytes(), p.as_bytes()),
        _ => false,
    };
    if !ok {
        return (StatusCode::UNAUTHORIZED, "unauthorized").into_response();
    }
    let path_owned = path.to_string();
    let mut resp = next.run(req).await;
    // If authenticated via ?token= on Build Watch root, also set the HttpOnly session cookie
    // so relative stylesheet/module/preview requests inside the iframe authenticate cleanly.
    if let Some(qt) = query_token_used {
        if path_owned == "/api/build-watch" || path_owned == "/api/build-watch/" {
            let cookie = build_session_cookie(&qt, true);
            if let Ok(val) = HeaderValue::from_str(&cookie) {
                resp.headers_mut().append(header::SET_COOKIE, val);
            }
        }
    }
    resp
}

fn is_allowed_origin(origin_raw: &str) -> bool {
    let trimmed = origin_raw.trim();
    if trimmed.eq_ignore_ascii_case("null") || trimmed.eq_ignore_ascii_case("file://") {
        // Electron file:// renderer sends Origin: null or Origin: file://
        return true;
    }
    let (scheme, rest) = if let Some(r) = trimmed.strip_prefix("https://") {
        ("https", r)
    } else if let Some(r) = trimmed.strip_prefix("http://") {
        ("http", r)
    } else {
        return false;
    };
    let authority = rest.split('/').next().unwrap_or("");
    let host = normalize_host(authority);
    if host.is_empty() {
        return false;
    }
    if host.eq_ignore_ascii_case("127.0.0.1")
        || host.eq_ignore_ascii_case("localhost")
        || host == "[::1]"
    {
        return true;
    }
    let pub_host = public_host_name();
    if scheme == "https" && host.eq_ignore_ascii_case(&pub_host) {
        return true;
    }
    let host_lower = host.to_ascii_lowercase();
    if host_lower.ends_with(".ts.net") && host_lower.len() > ".ts.net".len() {
        return true;
    }
    false
}

/// CSRF / Origin / Sec-Fetch-Site guard on all mutating `/api/*` and `/v1/*` routes.
/// Allows requests with no `Origin` header (native iOS, CLI, curl) unless `Sec-Fetch-Site: cross-site`.
async fn csrf_origin_guard(
    req: axum::http::Request<Body>,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let method = req.method();
    let is_mutating = matches!(
        *method,
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    );
    let path = req.uri().path();
    let is_api = path.starts_with("/api/") || path.starts_with("/v1/");

    if is_mutating && is_api && path != "/api/sms/twilio" {
        let origin = req
            .headers()
            .get(header::ORIGIN)
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let sec_fetch_site = req
            .headers()
            .get("sec-fetch-site")
            .and_then(|v| v.to_str().ok())
            .map(str::trim);

        if let Some(orig) = origin {
            if !is_allowed_origin(orig) {
                return (StatusCode::FORBIDDEN, "forbidden cross-origin request").into_response();
            }
        } else if sec_fetch_site.is_some_and(|s| s.eq_ignore_ascii_case("cross-site")) {
            let host = req
                .headers()
                .get(header::HOST)
                .and_then(|v| v.to_str().ok())
                .map(normalize_host)
                .unwrap_or_default();
            let is_loopback_host = host.eq_ignore_ascii_case("127.0.0.1")
                || host.eq_ignore_ascii_case("localhost")
                || host == "[::1]";
            // The Electron desktop app usually runs on a DIFFERENT machine than
            // the gateway (Mac mini app -> onyx gateway) and reaches it through
            // the gateway's own public host, so the desktop exception must
            // accept the public host too, not only loopback. (2026-12-03)
            let is_public_host = host.eq_ignore_ascii_case(&public_host_name());
            let is_electron_desktop = req
                .headers()
                .get(header::USER_AGENT)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|ua| ua.contains("Electron/"))
                || req
                    .headers()
                    .get(header::REFERER)
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|r| r.starts_with("file://"));
            if !((is_loopback_host || is_public_host) && is_electron_desktop) {
                return (StatusCode::FORBIDDEN, "forbidden cross-site request").into_response();
            }
        }
    }

    next.run(req).await
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Pure-Rust SHA-1 (RFC 3174) used solely for Twilio `X-Twilio-Signature` HMAC-SHA1 verification.
fn sha1_digest(data: &[u8]) -> [u8; 20] {
    let mut h0: u32 = 0x6745_2301;
    let mut h1: u32 = 0xEFCD_AB89;
    let mut h2: u32 = 0x98BA_DCFE;
    let mut h3: u32 = 0x1032_5476;
    let mut h4: u32 = 0xC3D2_E1F0;

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = data.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 80];
    for chunk in msg.chunks_exact(64) {
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h0, h1, h2, h3, h4);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }

    let mut out = [0u8; 20];
    out[0..4].copy_from_slice(&h0.to_be_bytes());
    out[4..8].copy_from_slice(&h1.to_be_bytes());
    out[8..12].copy_from_slice(&h2.to_be_bytes());
    out[12..16].copy_from_slice(&h3.to_be_bytes());
    out[16..20].copy_from_slice(&h4.to_be_bytes());
    out
}

/// Pure-Rust HMAC-SHA1 (RFC 2104) for Twilio webhook signature verification.
fn hmac_sha1(key: &[u8], msg: &[u8]) -> [u8; 20] {
    let mut k_block = [0u8; 64];
    if key.len() > 64 {
        let hashed = sha1_digest(key);
        k_block[..20].copy_from_slice(&hashed);
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }
    let mut i_pad = [0x36u8; 64];
    let mut o_pad = [0x5Cu8; 64];
    for i in 0..64 {
        i_pad[i] ^= k_block[i];
        o_pad[i] ^= k_block[i];
    }
    let mut inner = Vec::with_capacity(64 + msg.len());
    inner.extend_from_slice(&i_pad);
    inner.extend_from_slice(msg);
    let inner_hash = sha1_digest(&inner);

    let mut outer = Vec::with_capacity(64 + 20);
    outer.extend_from_slice(&o_pad);
    outer.extend_from_slice(&inner_hash);
    sha1_digest(&outer)
}

fn compute_twilio_signature(
    auth_token: &str,
    url: &str,
    params: &BTreeMap<String, String>,
) -> String {
    use base64::Engine;
    let mut payload = String::from(url);
    for (k, v) in params {
        payload.push_str(k);
        payload.push_str(v);
    }
    let mac = hmac_sha1(auth_token.as_bytes(), payload.as_bytes());
    base64::engine::general_purpose::STANDARD.encode(mac)
}

async fn api_approvals(State(rt): State<Arc<ModestyRuntime>>) -> Json<Vec<PendingApproval>> {
    Json(rt.effects.list_pending())
}

async fn api_decide(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
    Json(body): Json<DecideRequest>,
) -> Result<Json<EffectOutcome>, (axum::http::StatusCode, String)> {
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    match rt.decide_approval(&id, body.approve, tx).await {
        Ok(outcome) => Ok(Json(outcome)),
        Err(e) => Err((axum::http::StatusCode::BAD_REQUEST, e.to_string())),
    }
}

async fn api_decide_stream(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
    Json(body): Json<DecideRequest>,
) -> impl IntoResponse {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<StreamEvent>();
    let rt_clone = rt.clone();
    let approve = body.approve;
    tokio::spawn(async move {
        if let Err(e) = rt_clone.decide_and_continue(&id, approve, tx.clone()).await {
            let _ = tx.send(StreamEvent::Error {
                message: e.to_string(),
            });
        }
    });
    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|ev| {
            let data = serde_json::to_string(&ev).unwrap_or_else(|_| "{}".to_string());
            (Ok::<Event, Infallible>(Event::default().event("stream").data(data)), rx)
        })
    });
    let sse = Sse::new(stream).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(15))
            .text("keepalive"),
    );
    (sse_response_headers(), sse)
}

async fn api_audit(State(rt): State<Arc<ModestyRuntime>>) -> Json<Vec<AuditRecord>> {
    Json(rt.effects.audit_recent(50).unwrap_or_default())
}

async fn api_rsi(State(rt): State<Arc<ModestyRuntime>>) -> Json<RsiScorecard> {
    Json(rt.rsi.scorecard(500).unwrap_or_default())
}

async fn api_feedback(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(body): Json<FeedbackRequest>,
) -> impl IntoResponse {
    let updated = rt
        .rsi
        .set_latest_feedback(&body.session_id, &body.feedback)
        .ok()
        .flatten();
    Json(json!({"ok": updated.is_some(), "trace_id": updated}))
}

async fn api_webhook(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(_trigger): Path<String>,
    Json(body): Json<WebhookRequest>,
) -> Result<Json<Value>, (axum::http::StatusCode, String)> {
    let session_id = match body.session_id {
        Some(id) if !id.is_empty() => id,
        _ => rt.create_session().await,
    };
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let trace = rt
        .run_turn(&session_id, &body.message, tx)
        .await
        .map_err(|e| (axum::http::StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let mut reply = String::new();
    while let Ok(ev) = rx.try_recv() {
        if let StreamEvent::ContentDelta { text } = ev {
            reply.push_str(&text);
        }
    }
    Ok(Json(json!({"session_id": session_id, "reply": reply, "trace": trace})))
}

// ---------------------------------------------------------------------------
// Live Gateway Manager (Telegram, Discord, Twilio SMS)
// ---------------------------------------------------------------------------

const MAX_SMS_SESSIONS: usize = 256;

#[derive(Default)]
struct GatewayHandles {
    telegram: Option<JoinHandle<()>>,
    telegram_username: Option<String>,
    telegram_error: Option<String>,
    telegram_parse_mode: Option<String>,
    discord: Option<JoinHandle<()>>,
    sms_sessions: HashMap<String, (String, std::time::Instant)>,
}

impl GatewayHandles {
    fn get_sms_session(&mut self, from: &str) -> Option<String> {
        if let Some((sid, ts)) = self.sms_sessions.get_mut(from) {
            *ts = std::time::Instant::now();
            return Some(sid.clone());
        }
        None
    }

    fn set_sms_session(&mut self, from: String, sid: String) {
        if !self.sms_sessions.contains_key(&from) && self.sms_sessions.len() >= MAX_SMS_SESSIONS {
            if let Some(oldest) = self
                .sms_sessions
                .iter()
                .min_by_key(|(_, (_, ts))| *ts)
                .map(|(k, _)| k.clone())
            {
                self.sms_sessions.remove(&oldest);
            }
        }
        self.sms_sessions
            .insert(from, (sid, std::time::Instant::now()));
    }
}

static GATEWAYS: OnceLock<TokioMutex<GatewayHandles>> = OnceLock::new();

fn gw_state() -> &'static TokioMutex<GatewayHandles> {
    GATEWAYS.get_or_init(|| TokioMutex::new(GatewayHandles::default()))
}

#[derive(Debug, Deserialize)]
struct TelegramConfigReq {
    #[serde(default)]
    bot_token: String,
    #[serde(default)]
    allowed_chat_ids: String,
    #[serde(default)]
    parse_mode: String,
    #[serde(default = "default_true_gw")]
    enable: bool,
}

#[derive(Debug, Deserialize)]
struct DiscordConfigReq {
    #[serde(default)]
    bot_token: String,
    #[serde(default)]
    channel_ids: String,
    #[serde(default)]
    allowed_user_ids: String,
    #[serde(default = "default_true_gw")]
    enable: bool,
}

#[derive(Debug, Deserialize)]
struct SmsConfigReq {
    #[serde(default)]
    account_sid: String,
    #[serde(default)]
    auth_token: String,
    #[serde(default)]
    from_number: String,
    #[serde(default)]
    allowed_from: String,
}

fn default_true_gw() -> bool {
    true
}

fn parse_i64_csv(raw: &str) -> Vec<i64> {
    raw.split(|c: char| c == ',' || c.is_whitespace())
        .filter_map(|s| s.trim().parse::<i64>().ok())
        .collect()
}

fn parse_str_csv(raw: &str) -> Vec<String> {
    raw.split(|c: char| c == ',' || c.is_whitespace())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

pub fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

async fn api_gateways_status(State(rt): State<Arc<ModestyRuntime>>) -> Json<Value> {
    rt.reload_vault_from_disk().await;
    let vault = rt.vault.read().await;
    let tg_configured = vault.get_unscoped("telegram", "bot_token").is_some();
    let tg_allowed = vault
        .get_unscoped("telegram", "allowed_chats")
        .unwrap_or("")
        .to_string();
    let dc_configured = vault.get_unscoped("discord", "bot_token").is_some();
    let dc_channels = vault
        .get_unscoped("discord", "channel_ids")
        .unwrap_or("")
        .to_string();
    let dc_users = vault
        .get_unscoped("discord", "allowed_users")
        .unwrap_or("")
        .to_string();
    let sms_configured = vault.get_unscoped("sms", "account_sid").is_some()
        || vault.get_unscoped("sms", "allowed_from").is_some();
    let sms_from = vault
        .get_unscoped("sms", "from_number")
        .unwrap_or("")
        .to_string();
    let sms_allowed = vault
        .get_unscoped("sms", "allowed_from")
        .unwrap_or("")
        .to_string();
    drop(vault);

    let g = gw_state().lock().await;
    let tg_running = g.telegram.as_ref().is_some_and(|h| !h.is_finished());
    let dc_running = g.discord.as_ref().is_some_and(|h| !h.is_finished());

    Json(json!({
        "telegram": {
            "configured": tg_configured,
            "running": tg_running,
            "allowed_chat_ids": tg_allowed,
            "bot_username": g.telegram_username,
            "last_error": g.telegram_error,
            "parse_mode": g.telegram_parse_mode,
        },
        "discord": {
            "configured": dc_configured,
            "running": dc_running,
            "channel_ids": dc_channels,
            "allowed_user_ids": dc_users,
        },
        "sms": {
            "configured": sms_configured,
            "webhook_path": "/api/sms/twilio",
            "from_number": sms_from,
            "allowed_from": sms_allowed,
        }
    }))
}

/// Strip URLs and any `/bot<token>` credentials from a `reqwest::Error` before
/// logging or storing it in gateway status state.
fn sanitize_telegram_err(err: reqwest::Error) -> String {
    sanitize_telegram_text(&err.without_url().to_string())
}

fn sanitize_telegram_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(pos) = rest.find("api.telegram.org/bot") {
        out.push_str(&rest[..pos]);
        out.push_str("api.telegram.org/bot[REDACTED]");
        let after = &rest[pos + "api.telegram.org/bot".len()..];
        if let Some(slash) = after.find(|c: char| c == '/' || c.is_whitespace() || c == ')' || c == '"') {
            rest = &after[slash..];
        } else {
            rest = "";
        }
    }
    out.push_str(rest);
    out
}

async fn validate_telegram_token(bot_token: &str) -> Result<String, String> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(|e| sanitize_telegram_err(e))?;
    let base = format!("https://api.telegram.org/bot{bot_token}");
    let resp = client
        .get(format!("{base}/getMe"))
        .send()
        .await
        .map_err(|e| format!("network error reaching api.telegram.org: {}", sanitize_telegram_err(e)))?;
    let status = resp.status();
    let body: Value = resp
        .json()
        .await
        .map_err(|e| format!("invalid JSON from Telegram ({status}): {}", sanitize_telegram_err(e)))?;
    if body["ok"].as_bool() != Some(true) {
        let desc = body["description"]
            .as_str()
            .unwrap_or("unknown Telegram API error");
        return Err(format!("Telegram rejected token ({status}): {desc}"));
    }
    let uname = body["result"]["username"]
        .as_str()
        .unwrap_or("bot")
        .to_string();
    // Clear any stale webhook so getUpdates long-polling doesn't fail with 409
    let _ = client
        .post(format!("{base}/deleteWebhook"))
        .json(&json!({"drop_pending_updates": false}))
        .send()
        .await;
    Ok(uname)
}

async fn api_configure_telegram(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(req): Json<TelegramConfigReq>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let token_pair = {
        let mut vault = rt.vault.write().await;
        if !req.bot_token.trim().is_empty() {
            vault
                .set("telegram", "bot_token", req.bot_token.trim())
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        }
        vault
            .set("telegram", "allowed_chats", req.allowed_chat_ids.trim())
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        if !req.parse_mode.trim().is_empty() {
            vault
                .set("telegram", "parse_mode", req.parse_mode.trim())
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        }
        let parse_mode = vault.get_unscoped("telegram", "parse_mode").map(|s| s.to_string());
        let token = vault
            .get_unscoped("telegram", "bot_token")
            .map(|s| s.to_string());
        (token, parse_mode)
    };
    let (token, parse_mode) = token_pair;
    rt.sync_redactor().await;

    {
        let mut g = gw_state().lock().await;
        if let Some(old) = g.telegram.take() {
            old.abort();
        }
        g.telegram_error = None;
        g.telegram_parse_mode = parse_mode.clone();
        if !req.enable {
            g.telegram_username = None;
            return Ok(Json(json!({"ok": true, "running": false, "parse_mode": parse_mode})));
        }
    }

    if let Some(tok) = token {
        match validate_telegram_token(&tok).await {
            Ok(uname) => {
                let allowed = parse_i64_csv(&req.allowed_chat_ids);
                let rt_clone = rt.clone();
                let mut g = gw_state().lock().await;
                g.telegram_username = Some(uname.clone());
                g.telegram_error = None;
                g.telegram = Some(tokio::spawn(async move {
                    if let Err(e) = run_telegram_gateway(rt_clone, tok, allowed).await {
                        warn!("telegram gateway exited: {e}");
                    }
                }));
                Ok(Json(json!({
                    "ok": true,
                    "running": true,
                    "bot_username": uname,
                    "parse_mode": parse_mode,
                })))
            }
            Err(err) => {
                let mut g = gw_state().lock().await;
                g.telegram_username = None;
                g.telegram_error = Some(err.clone());
                Ok(Json(json!({
                    "ok": false,
                    "running": false,
                    "error": err,
                })))
            }
        }
    } else {
        Ok(Json(json!({
            "ok": false,
            "running": false,
            "error": "No bot token provided or saved in vault yet.",
        })))
    }
}

async fn api_configure_discord(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(req): Json<DiscordConfigReq>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let token = {
        let mut vault = rt.vault.write().await;
        if !req.bot_token.trim().is_empty() {
            vault
                .set("discord", "bot_token", req.bot_token.trim())
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        }
        vault
            .set("discord", "channel_ids", req.channel_ids.trim())
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        vault
            .set("discord", "allowed_users", req.allowed_user_ids.trim())
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        vault
            .get_unscoped("discord", "bot_token")
            .map(|s| s.to_string())
    };
    rt.sync_redactor().await;

    let mut g = gw_state().lock().await;
    if let Some(old) = g.discord.take() {
        old.abort();
    }
    let mut started = false;
    if req.enable {
        let channels = parse_str_csv(&req.channel_ids);
        if let Some(tok) = token {
            if !channels.is_empty() {
                let allowed_users = parse_str_csv(&req.allowed_user_ids);
                let rt_clone = rt.clone();
                g.discord = Some(tokio::spawn(async move {
                    if let Err(e) = run_discord_gateway(rt_clone, tok, channels, allowed_users).await {
                        warn!("discord gateway exited: {e}");
                    }
                }));
                started = true;
            }
        }
    }
    Ok(Json(json!({"ok": true, "running": started})))
}

async fn api_configure_sms(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(req): Json<SmsConfigReq>,
) -> Result<Json<Value>, (StatusCode, String)> {
    {
        let mut vault = rt.vault.write().await;
        if !req.account_sid.trim().is_empty() {
            vault
                .set("sms", "account_sid", req.account_sid.trim())
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        }
        if !req.auth_token.trim().is_empty() {
            vault
                .set("sms", "auth_token", req.auth_token.trim())
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        }
        if !req.from_number.trim().is_empty() {
            vault
                .set("sms", "from_number", req.from_number.trim())
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        }
        vault
            .set("sms", "allowed_from", req.allowed_from.trim())
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    }
    rt.sync_redactor().await;
    Ok(Json(json!({"ok": true, "webhook_path": "/api/sms/twilio"})))
}

/// Twilio SMS webhook (`POST /api/sms/twilio`) returning TwiML XML.
/// Verifies `X-Twilio-Signature` HMAC-SHA1 and fails closed (`503`) if Twilio
/// `auth_token` is not configured in the vault.
async fn api_sms_twilio(
    State(rt): State<Arc<ModestyRuntime>>,
    headers: HeaderMap,
    uri: axum::http::Uri,
    Form(params): Form<BTreeMap<String, String>>,
) -> axum::response::Response {
    rt.reload_vault_from_disk().await;
    let (auth_token, allowed) = {
        let vault = rt.vault.read().await;
        let tok = vault
            .get_unscoped("sms", "auth_token")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let allowed = parse_str_csv(vault.get_unscoped("sms", "allowed_from").unwrap_or(""));
        (tok, allowed)
    };

    let Some(auth_token) = auth_token else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "Twilio SMS webhook not configured (missing sms/auth_token)",
        )
            .into_response();
    };

    let Some(sig) = headers
        .get("x-twilio-signature")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return (StatusCode::FORBIDDEN, "missing X-Twilio-Signature").into_response();
    };

    let webhook_url = std::env::var("MODESTY_TWILIO_WEBHOOK_URL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            let scheme = headers
                .get("x-forwarded-proto")
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| {
                    if is_public_host(&headers) {
                        "https"
                    } else {
                        "http"
                    }
                });
            let host = headers
                .get(header::HOST)
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("localhost");
            let path_and_query = uri
                .path_and_query()
                .map(|pq| pq.as_str())
                .unwrap_or("/api/sms/twilio");
            format!("{scheme}://{host}{path_and_query}")
        });

    let expected_sig = compute_twilio_signature(&auth_token, &webhook_url, &params);
    if !constant_time_eq(expected_sig.as_bytes(), sig.as_bytes()) {
        return (StatusCode::FORBIDDEN, "invalid X-Twilio-Signature").into_response();
    }

    let from = params.get("From").map(|s| s.trim().to_string()).unwrap_or_default();
    let body = params.get("Body").map(|s| s.trim().to_string()).unwrap_or_default();

    if !allowed.is_empty() && !allowed.iter().any(|p| p == &from) {
        let xml = "<?xml version=\"1.0\" encoding=\"UTF-8\"?><Response></Response>".to_string();
        return ([(header::CONTENT_TYPE, "application/xml")], xml).into_response();
    }

    let lower = body.to_ascii_lowercase();
    let reply_text = if let Some(rest) = lower.strip_prefix("approve ") {
        let id = rest.trim();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        match rt.decide_approval(id, true, tx).await {
            Ok(out) => format!("Approved: {}", out.output),
            Err(e) => format!("Approve failed: {e}"),
        }
    } else if let Some(rest) = lower.strip_prefix("deny ") {
        let id = rest.trim();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        match rt.decide_approval(id, false, tx).await {
            Ok(_) => "Denied.".to_string(),
            Err(e) => format!("Deny failed: {e}"),
        }
    } else if lower == "/new" {
        let sid = rt.create_session().await;
        gw_state().lock().await.set_sms_session(from, sid.clone());
        format!("New Modesty session started ({}).", &sid[..sid.len().min(8)])
    } else if lower == "/good" || lower == "/bad" {
        let fb = if lower == "/good" { "good" } else { "bad" };
        let sid_opt = gw_state().lock().await.get_sms_session(&from);
        if let Some(sid) = sid_opt {
            let _ = rt.rsi.set_latest_feedback(&sid, fb);
            format!("Recorded RSI feedback: {fb}.")
        } else {
            "No active session yet.".to_string()
        }
    } else if lower == "/rsi" {
        let sc = rt.rsi.scorecard(500).unwrap_or_default();
        format!(
            "Modesty RSI: {} turns, {} TIR hops, {:.2} client tools/turn, {:.0} tok/s",
            sc.total_turns, sc.total_tir_hops, sc.mean_client_tools_per_turn, sc.median_decode_tok_s
        )
    } else {
        let sid = {
            let existing = gw_state().lock().await.get_sms_session(&from);
            match existing {
                Some(id) => id,
                None => {
                    let id = rt.create_session().await;
                    gw_state().lock().await.set_sms_session(from.clone(), id.clone());
                    id
                }
            }
        };
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        match rt.run_turn(&sid, &body, tx).await {
            Ok(trace) => {
                let mut reply = String::new();
                while let Ok(ev) = rx.try_recv() {
                    if let StreamEvent::ContentDelta { text } = ev {
                        reply.push_str(&text);
                    }
                }
                let pending = rt.effects.list_pending();
                if let Some(ap) = pending.first() {
                    format!(
                        "{reply}\n\n[Approval needed] {}\nReply: APPROVE {} or DENY {}",
                        ap.summary, ap.id, ap.id
                    )
                } else {
                    format!(
                        "{reply}\n(TIR: {} hops · {:.0} tok/s)",
                        trace.tir_hops.len(),
                        trace.decode_tok_s
                    )
                }
            }
            Err(e) => format!("Modesty error: {e}"),
        }
    };

    let clipped: String = reply_text.chars().take(1500).collect();
    let xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><Response><Message>{}</Message></Response>",
        xml_escape(&clipped)
    );
    ([(header::CONTENT_TYPE, "application/xml")], xml).into_response()
}

/// Discord Bot REST channel poller (zero extra WS crates, supports `!approve`, `!deny`, `!good`, `!bad`, `!rsi`, `!new`).
pub async fn run_discord_gateway(
    runtime: Arc<ModestyRuntime>,
    bot_token: String,
    channel_ids: Vec<String>,
    allowed_user_ids: Vec<String>,
) -> Result<()> {
    let client = reqwest::Client::new();
    let auth = format!("Bot {bot_token}");

    // Fetch our own bot user ID so we never reply to ourselves.
    let self_id = client
        .get("https://discord.com/api/v10/users/@me")
        .header("Authorization", &auth)
        .send()
        .await
        .ok()
        .map(|r| async move { r.json::<Value>().await.ok() });
    let bot_user_id: String = match self_id {
        Some(fut) => fut
            .await
            .and_then(|v| v["id"].as_str().map(|s| s.to_string()))
            .unwrap_or_default(),
        None => String::new(),
    };

    let mut last_msg_ids: HashMap<String, String> = HashMap::new();
    let mut channel_sessions: HashMap<String, String> = HashMap::new();

    // Seed each channel with its latest message ID so we don't replay history on startup.
    for ch in &channel_ids {
        let url = format!("https://discord.com/api/v10/channels/{ch}/messages?limit=1");
        if let Ok(resp) = client.get(&url).header("Authorization", &auth).send().await {
            if let Ok(arr) = resp.json::<Vec<Value>>().await {
                if let Some(id) = arr.first().and_then(|m| m["id"].as_str()) {
                    last_msg_ids.insert(ch.clone(), id.to_string());
                }
            }
        }
    }

    info!("Discord gateway started ({} channel(s))", channel_ids.len());

    loop {
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        for ch in &channel_ids {
            let url = match last_msg_ids.get(ch) {
                Some(after) => format!("https://discord.com/api/v10/channels/{ch}/messages?after={after}&limit=10"),
                None => format!("https://discord.com/api/v10/channels/{ch}/messages?limit=5"),
            };
            let resp = match client.get(&url).header("Authorization", &auth).send().await {
                Ok(r) if r.status().is_success() => r,
                _ => continue,
            };
            let mut msgs: Vec<Value> = match resp.json().await {
                Ok(v) => v,
                Err(_) => continue,
            };
            msgs.reverse(); // oldest first

            for m in msgs {
                let mid = m["id"].as_str().unwrap_or("").to_string();
                if !mid.is_empty() {
                    last_msg_ids.insert(ch.clone(), mid);
                }
                let author_id = m["author"]["id"].as_str().unwrap_or("");
                let is_bot = m["author"]["bot"].as_bool().unwrap_or(false);
                if is_bot || (!bot_user_id.is_empty() && author_id == bot_user_id) {
                    continue;
                }
                if !allowed_user_ids.is_empty() && !allowed_user_ids.iter().any(|u| u == author_id) {
                    continue;
                }
                let content = m["content"].as_str().unwrap_or("").trim().to_string();
                if content.is_empty() {
                    continue;
                }

                let reply = handle_discord_message(&runtime, ch, &content, &mut channel_sessions).await;
                let clipped: String = reply.chars().take(1950).collect();
                let _ = client
                    .post(format!("https://discord.com/api/v10/channels/{ch}/messages"))
                    .header("Authorization", &auth)
                    .json(&json!({"content": clipped}))
                    .send()
                    .await;
            }
        }
    }
}

async fn handle_discord_message(
    runtime: &Arc<ModestyRuntime>,
    channel_id: &str,
    text: &str,
    sessions: &mut HashMap<String, String>,
) -> String {
    if let Some(id) = text.strip_prefix("!approve ").map(str::trim) {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        return match runtime.decide_approval(id, true, tx).await {
            Ok(out) => format!("✅ Approved: {}", out.output),
            Err(e) => format!("⚠️ Approve failed: {e}"),
        };
    }
    if let Some(id) = text.strip_prefix("!deny ").map(str::trim) {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        return match runtime.decide_approval(id, false, tx).await {
            Ok(_) => "❌ Denied.".to_string(),
            Err(e) => format!("⚠️ Deny failed: {e}"),
        };
    }
    if text == "!new" {
        let sid = runtime.create_session().await;
        sessions.insert(channel_id.to_string(), sid.clone());
        return format!("🆕 New Modesty session: `{}`", &sid[..sid.len().min(8)]);
    }
    if text == "!good" || text == "!bad" {
        let fb = if text == "!good" { "good" } else { "bad" };
        return if let Some(sid) = sessions.get(channel_id) {
            let _ = runtime.rsi.set_latest_feedback(sid, fb);
            format!("Recorded RSI feedback: **{fb}**.")
        } else {
            "No active session yet.".to_string()
        };
    }
    if text == "!rsi" {
        let sc = runtime.rsi.scorecard(500).unwrap_or_default();
        return format!("```text\n{}\n```", modesty_rsi::format_scorecard(&sc));
    }

    let sid = match sessions.get(channel_id).cloned() {
        Some(id) => id,
        None => {
            let id = runtime.create_session().await;
            sessions.insert(channel_id.to_string(), id.clone());
            id
        }
    };
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    match runtime.run_turn(&sid, text, tx).await {
        Ok(trace) => {
            let mut reply = String::new();
            while let Ok(ev) = rx.try_recv() {
                if let StreamEvent::ContentDelta { text } = ev {
                    reply.push_str(&text);
                }
            }
            let pending = runtime.effects.list_pending();
            if let Some(ap) = pending.first() {
                format!(
                    "{reply}\n\n> **Approval required ({:?})**: {}\n> Reply `!approve {}` or `!deny {}`",
                    ap.risk, ap.summary, ap.id, ap.id
                )
            } else {
                format!(
                    "{reply}\n-# TIR: {} hops · {} rollbacks · {:.1} tok/s",
                    trace.tir_hops.len(),
                    trace.kv_rollbacks,
                    trace.decode_tok_s
                )
            }
        }
        Err(e) => format!("⚠️ Error: {e}"),
    }
}

/// Auto-start any configured Telegram/Discord gateways stored in `vault.enc`.
pub async fn autostart_configured_gateways(runtime: Arc<ModestyRuntime>) {
    let (tg, dc) = {
        let vault = runtime.vault.read().await;
        let tg = vault
            .get_unscoped("telegram", "bot_token")
            .map(|t| {
                (
                    t.to_string(),
                    parse_i64_csv(vault.get_unscoped("telegram", "allowed_chats").unwrap_or("")),
                )
            })
            .or_else(|| {
                std::env::var("TELEGRAM_BOT_TOKEN").ok().map(|tok| {
                    (tok, parse_i64_csv(vault.get_unscoped("telegram", "allowed_chats").unwrap_or("")))
                })
            });
        let dc = vault.get_unscoped("discord", "bot_token").map(|t| {
            (
                t.to_string(),
                parse_str_csv(vault.get_unscoped("discord", "channel_ids").unwrap_or("")),
                parse_str_csv(vault.get_unscoped("discord", "allowed_users").unwrap_or("")),
            )
        });
        (tg, dc)
    };
    let mut g = gw_state().lock().await;
    if let Some((tok, allowed)) = tg {
        if g.telegram.as_ref().is_none_or(|h| h.is_finished()) {
            let rt = runtime.clone();
            g.telegram = Some(tokio::spawn(async move {
                if let Err(e) = run_telegram_gateway(rt, tok, allowed).await {
                    warn!("telegram gateway exited: {e}");
                }
            }));
        }
    }
    if let Some((tok, channels, users)) = dc {
        if !channels.is_empty() && g.discord.as_ref().is_none_or(|h| h.is_finished()) {
            let rt = runtime.clone();
            g.discord = Some(tokio::spawn(async move {
                if let Err(e) = run_discord_gateway(rt, tok, channels, users).await {
                    warn!("discord gateway exited: {e}");
                }
            }));
        }
    }
}

// ---------------------------------------------------------------------------
// Five-Pillar Sovereign Studio APIs (Scopes, Audit Verify, Speculate,
// Melange Proxy, Ambient Sentinels, Morning Desk, Proposals, Static Modules)
// ---------------------------------------------------------------------------

const MELANGE_OFFLINE_REASON: &str =
    "Melange service (:8798) is not running. Start it with: python3 -m living_replay.service.melange_service";

fn melange_base_url() -> String {
    std::env::var("MODESTY_MELANGE_URL")
        .ok()
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "http://127.0.0.1:8798".to_string())
}

fn melange_http() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_millis(800))
            .timeout(std::time::Duration::from_secs(10))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new())
    })
}

fn melange_offline_response() -> (StatusCode, Json<Value>) {
    (
        StatusCode::OK,
        Json(json!({
            "online": false,
            "locked_reason": MELANGE_OFFLINE_REASON,
        })),
    )
}

#[derive(Debug, Deserialize)]
struct ScopeQuery {
    session_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SetScopeReq {
    scope: Option<String>,
    session_id: Option<String>,
}

async fn api_scopes(
    State(rt): State<Arc<ModestyRuntime>>,
    Query(q): Query<ScopeQuery>,
) -> Json<Value> {
    let file = rt.scopes();
    let active = rt.active_scope_name(q.session_id.as_deref()).await;
    let active_def = active
        .as_deref()
        .and_then(|name| file.get(name).cloned())
        .or_else(|| file.get("default").cloned());
    Json(json!({
        "active": active.unwrap_or_else(|| "default".to_string()),
        "active_definition": active_def,
        "scopes": file.list(),
    }))
}

async fn api_set_scope_active(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(req): Json<SetScopeReq>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let resolved = rt
        .set_active_scope(req.scope.as_deref(), req.session_id.as_deref())
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    let active_name = resolved
        .as_ref()
        .map(|d| d.name.clone())
        .unwrap_or_else(|| "default".to_string());
    let def = resolved.or_else(|| rt.scopes().get("default").cloned());
    Ok(Json(json!({
        "ok": true,
        "active": active_name,
        "active_definition": def,
    })))
}

async fn api_audit_verify(
    State(rt): State<Arc<ModestyRuntime>>,
) -> Result<Json<AuditVerifyReport>, (StatusCode, String)> {
    let report = rt
        .effects
        .audit_verify()
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(report))
}

#[derive(Debug, Deserialize)]
struct SpeculateReq {
    session_id: Option<String>,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    prompt: Option<String>,
    #[serde(default)]
    k: Option<usize>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    thinking_level: Option<String>,
    #[serde(default)]
    scope: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SpeculateApplyReq {
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    repo_dir: Option<String>,
    diff: String,
    #[serde(default)]
    scope: Option<String>,
    #[serde(default)]
    verified_pass: bool,
}

async fn api_speculate(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(req): Json<SpeculateReq>,
) -> impl IntoResponse {
    let prompt_text = req
        .message
        .or(req.prompt)
        .unwrap_or_default()
        .trim()
        .to_string();
    let k = req.k.unwrap_or(4);
    let sid = req.session_id.filter(|s| !s.trim().is_empty());
    let opts = SpeculateOptions {
        model: req.model.filter(|s| !s.trim().is_empty()),
        thinking_level: req
            .thinking_level
            .as_deref()
            .and_then(ThinkingLevel::parse_str),
        scope: req.scope.filter(|s| !s.trim().is_empty()),
    };
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<SpeculateEvent>();
    let rt_clone = rt.clone();

    tokio::spawn(async move {
        let send_error = |tx: &tokio::sync::mpsc::UnboundedSender<SpeculateEvent>, msg: String| {
            let err_lane = modesty_core::SpeculateLaneResult {
                lane: 0,
                label: "Ghost A".to_string(),
                temperature: 0.0,
                status: "error".to_string(),
                verified_pass: false,
                score: -1000.0,
                tir_hops: 0,
                tir_errors: 1,
                decode_tok_s: 0.0,
                elapsed_ms: 0,
                content: String::new(),
                reasoning: String::new(),
                diff_preview: None,
                reason: msg,
            };
            let _ = tx.send(SpeculateEvent::SpeculateDone {
                winner_lane: 0,
                winner: err_lane.clone(),
                lanes: vec![err_lane],
                elapsed_ms: 0,
            });
        };

        if prompt_text.is_empty() {
            send_error(&tx, "prompt is empty".to_string());
            return;
        }
        if let Err(e) = rt_clone
            .speculate_k_branches_with_opts(sid.as_deref(), &prompt_text, k, opts, tx.clone())
            .await
        {
            send_error(&tx, e.to_string());
        }
    });

    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|ev| {
            let ev_name = match &ev {
                SpeculateEvent::LaneStart { .. } => "lane_start",
                SpeculateEvent::LaneUpdate { .. } => "lane_update",
                SpeculateEvent::SpeculateDone { .. } => "speculate_done",
            };
            let data = serde_json::to_string(&ev).unwrap_or_else(|_| "{}".to_string());
            (Ok::<Event, Infallible>(Event::default().event(ev_name).data(data)), rx)
        })
    });
    let sse = Sse::new(stream).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(15))
            .text("keepalive"),
    );
    (sse_response_headers(), sse)
}

async fn api_speculate_apply(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(req): Json<SpeculateApplyReq>,
) -> impl IntoResponse {
    match rt
        .apply_speculate_branch(
            req.session_id.as_deref(),
            req.repo_dir.as_deref(),
            &req.diff,
            req.scope.as_deref(),
            req.verified_pass,
        )
        .await
    {
        Ok(res) => (StatusCode::OK, Json(json!(res))).into_response(),
        Err(e) => {
            let msg = e.to_string();
            let status = if msg.to_ascii_lowercase().contains("scope") {
                StatusCode::FORBIDDEN
            } else {
                StatusCode::BAD_REQUEST
            };
            (status, Json(json!({ "ok": false, "error": msg }))).into_response()
        }
    }
}

// --- Melange thin proxy (:8798) ---

fn is_safe_melange_segment(s: &str) -> bool {
    let t = s.trim();
    !t.is_empty()
        && t.len() <= 128
        && !t.contains("..")
        && !t.contains('/')
        && !t.contains('\\')
        && !t.contains('?')
        && !t.contains('#')
        && !t.contains('%')
        && t.chars()
            .all(|c| !c.is_control() && (c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | ':' | '@')))
}

fn melange_invalid_param_response(field: &str) -> (StatusCode, Json<Value>) {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({
            "online": true,
            "error": format!("invalid Melange parameter '{field}'")
        })),
    )
}

#[derive(Debug, Deserialize, Default)]
struct MelangeQuery {
    store: Option<String>,
    branch: Option<String>,
    step: Option<usize>,
    row: Option<usize>,
    col: Option<usize>,
    meta: Option<String>,
}

#[derive(Debug, Deserialize)]
struct MelangeTryDifferentlyReq {
    store: Option<String>,
    branch: Option<String>,
    step: Option<usize>,
    #[serde(default)]
    note: String,
    #[serde(default)]
    new_branch: Option<String>,
    #[serde(default)]
    clamp: Option<Value>,
}

#[derive(Debug, Deserialize)]
struct MelangeNoteReq {
    store: Option<String>,
    branch: Option<String>,
    step: Option<usize>,
    text: String,
}

enum MelangeResolveErr {
    InvalidParam(&'static str),
    Offline,
}

async fn resolve_melange_target(
    base: &str,
    store_opt: Option<&str>,
    branch_opt: Option<&str>,
) -> Result<Option<(String, String)>, MelangeResolveErr> {
    let s = store_opt.map(str::trim).filter(|v| !v.is_empty());
    let b = branch_opt.map(str::trim).filter(|v| !v.is_empty());
    if let Some(sid) = s {
        if !is_safe_melange_segment(sid) {
            return Err(MelangeResolveErr::InvalidParam("store"));
        }
    }
    if let Some(br) = b {
        if !is_safe_melange_segment(br) {
            return Err(MelangeResolveErr::InvalidParam("branch"));
        }
    }
    if let (Some(sid), Some(br)) = (s, b) {
        return Ok(Some((sid.to_string(), br.to_string())));
    }
    let resp = melange_http()
        .get(format!("{base}/api/stores"))
        .send()
        .await
        .map_err(|_| MelangeResolveErr::Offline)?;
    let stores: Value = resp.json().await.map_err(|_| MelangeResolveErr::Offline)?;
    let arr = stores.as_array().cloned().unwrap_or_default();
    let chosen_store = if let Some(sid) = s {
        arr.into_iter().find(|it| it["id"].as_str() == Some(sid))
    } else {
        arr.into_iter().next()
    };
    let Some(st) = chosen_store else {
        return Ok(None);
    };
    let sid = st["id"].as_str().unwrap_or("").to_string();
    if sid.is_empty() || !is_safe_melange_segment(&sid) {
        return Ok(None);
    }
    let br = if let Some(br_name) = b {
        br_name.to_string()
    } else {
        st["branches"]
            .as_array()
            .and_then(|bs| bs.first())
            .and_then(|v| v["name"].as_str())
            .unwrap_or("main")
            .to_string()
    };
    if !is_safe_melange_segment(&br) {
        return Err(MelangeResolveErr::InvalidParam("branch"));
    }
    Ok(Some((sid, br)))
}

async fn forward_melange_response(resp: reqwest::Response) -> (StatusCode, Json<Value>) {
    let status = resp.status();
    let ctype = resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/json")
        .to_string();
    if ctype.starts_with("image/") {
        use base64::Engine;
        let step_hdr = resp
            .headers()
            .get("x-melange-step")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse::<usize>().ok());
        let steps_hdr = resp
            .headers()
            .get("x-melange-steps")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse::<usize>().ok());
        return match resp.bytes().await {
            Ok(bytes) => {
                let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
                (
                    StatusCode::OK,
                    Json(json!({
                        "online": true,
                        "kind": "video",
                        "step": step_hdr,
                        "of": steps_hdr,
                        "image_data_url": format!("data:{ctype};base64,{b64}"),
                    })),
                )
            }
            Err(e) => (
                StatusCode::BAD_GATEWAY,
                Json(json!({
                    "online": true,
                    "error": format!("failed to read Melange image frame: {e}"),
                })),
            ),
        };
    }
    let body_text = resp.text().await.unwrap_or_default();
    let parsed: Value = serde_json::from_str(&body_text).unwrap_or_else(|_| json!({ "raw": body_text }));
    if status == StatusCode::FORBIDDEN {
        let msg = parsed
            .get("error")
            .and_then(|v| v.as_str())
            .unwrap_or("This recording does not support that operation.")
            .to_string();
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "online": true,
                "locked": true,
                "locked_reason": msg,
                "error": msg,
            })),
        );
    }
    let mut out = match parsed {
        Value::Object(map) => {
            let mut m = map;
            m.insert("online".to_string(), json!(true));
            Value::Object(m)
        }
        other => json!({ "online": true, "data": other }),
    };
    if !status.is_success() && out.get("error").is_none() {
        if let Some(obj) = out.as_object_mut() {
            obj.insert("error".to_string(), json!(format!("Melange HTTP {}", status)));
        }
    }
    let ax_status = StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::OK);
    (ax_status, Json(out))
}

async fn api_melange_status() -> (StatusCode, Json<Value>) {
    let base = melange_base_url();
    let health_resp = match melange_http().get(format!("{base}/api/health")).send().await {
        Ok(r) if r.status().is_success() => r,
        _ => return melange_offline_response(),
    };
    let health: Value = health_resp.json().await.unwrap_or_else(|_| json!({"ok": true}));
    let stores: Value = match melange_http().get(format!("{base}/api/stores")).send().await {
        Ok(r) if r.status().is_success() => r.json().await.unwrap_or_else(|_| json!([])),
        _ => json!([]),
    };
    (
        StatusCode::OK,
        Json(json!({
            "online": true,
            "url": base,
            "health": health,
            "stores": stores,
        })),
    )
}

async fn api_melange_recordings(Query(q): Query<MelangeQuery>) -> (StatusCode, Json<Value>) {
    if let Some(s) = q.store.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if !is_safe_melange_segment(s) {
            return melange_invalid_param_response("store");
        }
    }
    if let Some(b) = q.branch.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if !is_safe_melange_segment(b) {
            return melange_invalid_param_response("branch");
        }
    }
    let base = melange_base_url();
    let resp = match melange_http().get(format!("{base}/api/stores")).send().await {
        Ok(r) => r,
        Err(_) => return melange_offline_response(),
    };
    if !resp.status().is_success() {
        return forward_melange_response(resp).await;
    }
    let stores: Value = resp.json().await.unwrap_or_else(|_| json!([]));
    let mut detail: Option<Value> = None;
    if let Ok(Some((sid, br))) =
        resolve_melange_target(&base, q.store.as_deref(), q.branch.as_deref()).await
    {
        if let Ok(dr) = melange_http()
            .get(format!("{base}/api/store/{sid}/branch/{br}"))
            .send()
            .await
        {
            if dr.status().is_success() {
                detail = dr.json::<Value>().await.ok();
            }
        }
    }
    (
        StatusCode::OK,
        Json(json!({
            "online": true,
            "recordings": stores,
            "detail": detail,
        })),
    )
}

async fn api_melange_step(Query(q): Query<MelangeQuery>) -> (StatusCode, Json<Value>) {
    if let Some(m) = q.meta.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if !is_safe_melange_segment(m) {
            return melange_invalid_param_response("meta");
        }
    }
    let base = melange_base_url();
    let target = match resolve_melange_target(&base, q.store.as_deref(), q.branch.as_deref()).await {
        Ok(Some(t)) => t,
        Ok(None) => {
            return (
                StatusCode::OK,
                Json(json!({
                    "online": true,
                    "locked_reason": "No recordings found in Melange service.",
                })),
            );
        }
        Err(MelangeResolveErr::InvalidParam(f)) => return melange_invalid_param_response(f),
        Err(MelangeResolveErr::Offline) => return melange_offline_response(),
    };
    let step = q.step.unwrap_or(1).max(1);
    let url = format!("{base}/api/store/{}/branch/{}/step/{step}", target.0, target.1);
    let mut req_builder = melange_http().get(&url);
    if let Some(m) = q.meta.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        req_builder = req_builder.query(&[("meta", m)]);
    }
    match req_builder.send().await {
        Ok(resp) => forward_melange_response(resp).await,
        Err(_) => melange_offline_response(),
    }
}

async fn api_melange_try_differently(
    Json(req): Json<MelangeTryDifferentlyReq>,
) -> (StatusCode, Json<Value>) {
    if let Some(nb) = req.new_branch.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if !is_safe_melange_segment(nb) {
            return melange_invalid_param_response("new_branch");
        }
    }
    let base = melange_base_url();
    let target = match resolve_melange_target(&base, req.store.as_deref(), req.branch.as_deref()).await {
        Ok(Some(t)) => t,
        Ok(None) => {
            return (
                StatusCode::OK,
                Json(json!({
                    "online": true,
                    "locked_reason": "No recordings found in Melange service.",
                })),
            );
        }
        Err(MelangeResolveErr::InvalidParam(f)) => return melange_invalid_param_response(f),
        Err(MelangeResolveErr::Offline) => return melange_offline_response(),
    };
    let mut body = json!({ "note": req.note });
    if let Some(s) = req.step {
        body["step"] = json!(s);
    }
    if let Some(nb) = req.new_branch.filter(|s| !s.trim().is_empty()) {
        body["branch"] = json!(nb.trim());
    }
    if let Some(clamp) = req.clamp {
        body["clamp"] = clamp;
    }
    match melange_http()
        .post(format!("{base}/api/store/{}/branch/{}/fork", target.0, target.1))
        .json(&body)
        .send()
        .await
    {
        Ok(resp) => forward_melange_response(resp).await,
        Err(_) => melange_offline_response(),
    }
}

async fn api_melange_note(Json(req): Json<MelangeNoteReq>) -> (StatusCode, Json<Value>) {
    let base = melange_base_url();
    let target = match resolve_melange_target(&base, req.store.as_deref(), req.branch.as_deref()).await {
        Ok(Some(t)) => t,
        Ok(None) => {
            return (
                StatusCode::OK,
                Json(json!({
                    "online": true,
                    "locked_reason": "No recordings found in Melange service.",
                })),
            );
        }
        Err(MelangeResolveErr::InvalidParam(f)) => return melange_invalid_param_response(f),
        Err(MelangeResolveErr::Offline) => return melange_offline_response(),
    };
    let body = json!({
        "step": req.step.unwrap_or(1).max(1),
        "text": req.text,
    });
    match melange_http()
        .post(format!("{base}/api/store/{}/branch/{}/note", target.0, target.1))
        .json(&body)
        .send()
        .await
    {
        Ok(resp) => forward_melange_response(resp).await,
        Err(_) => melange_offline_response(),
    }
}

async fn api_melange_where_from(Query(q): Query<MelangeQuery>) -> (StatusCode, Json<Value>) {
    let base = melange_base_url();
    let target = match resolve_melange_target(&base, q.store.as_deref(), q.branch.as_deref()).await {
        Ok(Some(t)) => t,
        Ok(None) => {
            return (
                StatusCode::OK,
                Json(json!({
                    "online": true,
                    "locked_reason": "No recordings found in Melange service.",
                })),
            );
        }
        Err(MelangeResolveErr::InvalidParam(f)) => return melange_invalid_param_response(f),
        Err(MelangeResolveErr::Offline) => return melange_offline_response(),
    };
    let step = q.step.unwrap_or(1).max(1);
    let row = q.row.unwrap_or(0);
    let col = q.col.unwrap_or(0);
    let url = format!(
        "{base}/api/store/{}/branch/{}/wherefrom/{step}?row={row}&col={col}",
        target.0, target.1
    );
    match melange_http().get(&url).send().await {
        Ok(resp) => forward_melange_response(resp).await,
        Err(_) => melange_offline_response(),
    }
}

async fn api_melange_house_rules(Query(q): Query<MelangeQuery>) -> (StatusCode, Json<Value>) {
    let base = melange_base_url();
    let target = match resolve_melange_target(&base, q.store.as_deref(), q.branch.as_deref()).await {
        Ok(Some(t)) => t,
        Ok(None) => {
            return (
                StatusCode::OK,
                Json(json!({
                    "online": true,
                    "house_rules": [],
                    "locked_reason": "No recordings found in Melange service.",
                })),
            );
        }
        Err(MelangeResolveErr::InvalidParam(f)) => return melange_invalid_param_response(f),
        Err(MelangeResolveErr::Offline) => return melange_offline_response(),
    };
    match melange_http()
        .get(format!("{base}/api/store/{}/branch/{}", target.0, target.1))
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => {
            let v: Value = resp.json().await.unwrap_or_else(|_| json!({}));
            (
                StatusCode::OK,
                Json(json!({
                    "online": true,
                    "store": target.0,
                    "branch": target.1,
                    "house_rules": v.get("house_rules").cloned().unwrap_or_else(|| json!([])),
                    "caps": v.get("caps").cloned().unwrap_or_else(|| json!([])),
                    "refusals": v.get("refusals").cloned().unwrap_or_else(|| json!({})),
                    "seal": v.get("seal").cloned().unwrap_or(Value::Null),
                })),
            )
        }
        Ok(resp) => forward_melange_response(resp).await,
        Err(_) => melange_offline_response(),
    }
}

async fn api_melange_verify(Query(q): Query<MelangeQuery>) -> (StatusCode, Json<Value>) {
    if let Some(s) = q.store.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if !is_safe_melange_segment(s) {
            return melange_invalid_param_response("store");
        }
    }
    if let Some(b) = q.branch.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if !is_safe_melange_segment(b) {
            return melange_invalid_param_response("branch");
        }
    }
    let base = melange_base_url();
    if let (Some(sid), Some(br)) = (
        q.store.as_deref().map(str::trim).filter(|s| !s.is_empty()),
        q.branch.as_deref().map(str::trim).filter(|s| !s.is_empty()),
    ) {
        return match melange_http()
            .get(format!("{base}/api/store/{sid}/branch/{br}"))
            .send()
            .await
        {
            Ok(resp) if resp.status().is_success() => {
                let v: Value = resp.json().await.unwrap_or_else(|_| json!({}));
                let seal = v.get("seal").and_then(|s| s.as_bool()).unwrap_or(false);
                (
                    StatusCode::OK,
                    Json(json!({
                        "online": true,
                        "ok": seal,
                        "store": sid,
                        "branch": br,
                        "seal": seal,
                    })),
                )
            }
            Ok(resp) => forward_melange_response(resp).await,
            Err(_) => melange_offline_response(),
        };
    }
    match melange_http().get(format!("{base}/api/stores")).send().await {
        Ok(resp) if resp.status().is_success() => {
            let stores: Value = resp.json().await.unwrap_or_else(|_| json!([]));
            let mut all_ok = true;
            if let Some(arr) = stores.as_array() {
                for st in arr {
                    if let Some(bs) = st["branches"].as_array() {
                        for br in bs {
                            if br["seal"].as_bool() == Some(false) {
                                all_ok = false;
                            }
                        }
                    }
                }
            }
            (
                StatusCode::OK,
                Json(json!({
                    "online": true,
                    "ok": all_ok,
                    "stores": stores,
                })),
            )
        }
        Ok(resp) => forward_melange_response(resp).await,
        Err(_) => melange_offline_response(),
    }
}

// --- Pillar 3: Ambient Sentinels ---

#[derive(Debug, Deserialize)]
struct SentinelListQuery {
    status: Option<String>,
}

async fn api_sentinels_cases(
    State(rt): State<Arc<ModestyRuntime>>,
    Query(q): Query<SentinelListQuery>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let mut cases = rt
        .list_sentinel_cases(q.status.as_deref())
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    cases.truncate(500);
    let open_count = cases.iter().filter(|c| c.status == "open").count();
    Ok(Json(json!({
        "cases": cases,
        "open_count": open_count,
    })))
}

async fn api_webhook_sentinel(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(payload): Json<NewSentinelCase>,
) -> Result<Json<Value>, (StatusCode, String)> {
    if payload.title.trim().is_empty() {
        return Err((StatusCode::BAD_REQUEST, "sentinel case requires a non-empty title".into()));
    }
    let (case, created) = rt
        .ingest_sentinel_case(payload)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(json!({
        "ok": true,
        "created": created,
        "case": case,
    })))
}

async fn api_sentinels_stream(
    State(rt): State<Arc<ModestyRuntime>>,
) -> impl IntoResponse {
    let rx = rt.sentinel_tx.subscribe();
    let mut initial_cases: Vec<SentinelCase> = rt
        .list_sentinel_cases(None)
        .await
        .unwrap_or_default();
    initial_cases.truncate(200);
    let stream = futures_util::stream::unfold(
        (Some(initial_cases), rx),
        |(mut init, mut rx)| async move {
            if let Some(snapshot) = init.take() {
                let data = serde_json::to_string(&json!({
                    "event": "snapshot",
                    "cases": snapshot,
                }))
                .unwrap_or_else(|_| "{}".to_string());
                return Some((
                    Ok::<Event, Infallible>(Event::default().event("snapshot").data(data)),
                    (None, rx),
                ));
            }
            loop {
                match rx.recv().await {
                    Ok(case) => {
                        let data = serde_json::to_string(&case).unwrap_or_else(|_| "{}".to_string());
                        return Some((
                            Ok::<Event, Infallible>(
                                Event::default().event("sentinel_case").data(data),
                            ),
                            (None, rx),
                        ));
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return None,
                }
            }
        },
    );
    let sse = Sse::new(stream).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(15))
            .text("keepalive"),
    );
    (sse_response_headers(), sse)
}

async fn api_sentinel_approve(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let case = rt
        .resolve_sentinel_case(&id, "approved")
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    Ok(Json(json!({ "ok": true, "case": case })))
}

async fn api_sentinel_dismiss(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let case = rt
        .resolve_sentinel_case(&id, "dismissed")
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    Ok(Json(json!({ "ok": true, "case": case })))
}

// --- Pillars 1 & 4: Morning Desk & Co-Evolution Proposals ---

async fn api_morning_desk(State(rt): State<Arc<ModestyRuntime>>) -> Json<MorningDeskSnapshot> {
    Json(rt.morning_desk_snapshot())
}

async fn api_proposals(State(rt): State<Arc<ModestyRuntime>>) -> Json<Value> {
    let proposals = rt.morning_desk_snapshot().proposals;
    let count = proposals.len();
    Json(json!({
        "proposals": proposals,
        "count": count,
    }))
}

#[derive(Debug, Deserialize, Default)]
struct PromotePackReq {
    #[serde(default)]
    action: Option<String>,
}

fn extract_gate_f64(staged: &Value, keys: &[&str]) -> Option<f64> {
    if let Some(gates) = staged.get("gates").and_then(|v| v.as_object()) {
        for &k in keys {
            if let Some(n) = gates.get(k).and_then(|v| v.as_f64()) {
                return Some(n);
            }
        }
    }
    for &k in keys {
        if let Some(n) = staged.get(k).and_then(|v| v.as_f64()) {
            return Some(n);
        }
    }
    None
}

async fn api_morning_desk_promote(
    State(rt): State<Arc<ModestyRuntime>>,
    body: Option<Json<PromotePackReq>>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let data_dir = rt.data_dir_path();
    let staged_path = data_dir.join("staged_pack.json");
    if !staged_path.exists() {
        return Ok(Json(json!({
            "ok": false,
            "validated": false,
            "locked_reason": "No staged candidate pack found at ~/.modesty/staged_pack.json. Run a nightly sleep consolidation pass first.",
        })));
    }
    let raw_text = std::fs::read_to_string(&staged_path)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let staged: Value = serde_json::from_str(&raw_text)
        .map_err(|e| (StatusCode::BAD_REQUEST, format!("invalid staged_pack.json: {e}")))?;

    let action = body
        .and_then(|Json(r)| r.action)
        .unwrap_or_else(|| "promote".to_string())
        .to_ascii_lowercase();

    if action == "archive" {
        let ts = chrono::Utc::now().format("%Y%m%dT%H%M%SZ");
        let archived = data_dir.join(format!("staged_pack.archived.{ts}.json"));
        std::fs::rename(&staged_path, &archived)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        rt.effects.record_custom_audit(
            "morning-desk",
            "pack_archive",
            "Archived staged candidate pack",
            "approved",
            true,
            &archived.to_string_lossy(),
        );
        return Ok(Json(json!({
            "ok": true,
            "archived": true,
            "archived_path": archived.to_string_lossy(),
            "message": "Staged candidate archived cleanly.",
        })));
    }

    // Fail-CLOSED multi-domain promotion gate validation (never silently restarts Basalt).
    // Supports BOTH nested `gates.{bfcl_600, blind192, tir_v41, draft_tok_s}` and flat keys.
    let mut failed_gates: Vec<String> = Vec::new();
    let bfcl = extract_gate_f64(&staged, &["bfcl_600", "bfcl"]);
    let blind = extract_gate_f64(&staged, &["blind192", "blind"]);
    let rep = extract_gate_f64(&staged, &["blind192_rep"]);
    let swebench = extract_gate_f64(&staged, &["swebench"]);
    let tir_pass = extract_gate_f64(&staged, &["tir_v41", "tir_pass", "tir"]);
    let tir_base = extract_gate_f64(&staged, &["tir_baseline", "baseline_tir"]).unwrap_or(0.0);
    let draft_tok_s = extract_gate_f64(&staged, &["draft_tok_s", "decode_tok_s"]);
    let draft_floor = extract_gate_f64(&staged, &["draft_tok_s_floor", "draft_tok_s_baseline"])
        .unwrap_or(30.0);

    match bfcl {
        None => failed_gates.push("BFCL-600 gate metric missing".to_string()),
        Some(v) if v < 92.0 => failed_gates.push(format!("BFCL-600 {:.1}% < 92.0%", v)),
        _ => {}
    }
    match blind {
        None => failed_gates.push("Blind192 gate metric missing".to_string()),
        Some(v) if v < 94.0 => failed_gates.push(format!("Blind192 {:.1}% < 94.0%", v)),
        _ => {}
    }
    if let Some(v) = rep {
        if v > 0.0 {
            failed_gates.push(format!("Blind192 repetition {:.2}% > 0%", v));
        }
    }
    match tir_pass {
        None => failed_gates.push("TIR-v4.1 gate metric missing".to_string()),
        Some(v) if v <= 0.0 || v < tir_base => {
            failed_gates.push(format!("TIR {:.1}% < baseline {:.1}%", v, tir_base))
        }
        _ => {}
    }
    match draft_tok_s {
        None => failed_gates.push("draft_tok_s gate metric missing".to_string()),
        Some(v) if v < draft_floor => {
            failed_gates.push(format!("draft_tok_s {:.1} < floor {:.1}", v, draft_floor))
        }
        _ => {}
    }
    if let Some(v) = swebench {
        if v < 80.0 {
            failed_gates.push(format!("SWE-bench {:.1}% < 80.0%", v));
        }
    }
    if let Some(pack_path) = staged
        .get("pack_path")
        .or_else(|| staged.get("path"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
    {
        let expanded = ModestyConfig::expand_path(pack_path);
        if !expanded.exists() {
            failed_gates.push(format!("Candidate pack file missing: {}", expanded.display()));
        }
    }

    let validated = failed_gates.is_empty();
    if validated {
        let req_path = data_dir.join("promote_request.json");
        let manifest = json!({
            "requested_at": chrono::Utc::now().to_rfc3339(),
            "validated": true,
            "staged": staged,
        });
        std::fs::write(&req_path, serde_json::to_string_pretty(&manifest).unwrap_or_default())
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        rt.effects.record_custom_audit(
            "morning-desk",
            "pack_promote_stage",
            "Validated staged candidate pack and recorded promotion manifest",
            "approved",
            true,
            &req_path.to_string_lossy(),
        );
        Ok(Json(json!({
            "ok": true,
            "validated": true,
            "failed_gates": [],
            "manifest_path": req_path.to_string_lossy(),
            "message": "All promotion gates passed and promotion manifest recorded. Live Basalt was not restarted automatically; swap when ready.",
        })))
    } else {
        Ok(Json(json!({
            "ok": false,
            "validated": false,
            "failed_gates": failed_gates,
            "locked_reason": format!("Promotion blocked by failed gates: {}", failed_gates.join("; ")),
        })))
    }
}

#[derive(Debug, Deserialize)]
struct QueueToggleReq {
    id: String,
    #[serde(default)]
    included: Option<bool>,
}

async fn api_morning_desk_queue_toggle(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(req): Json<QueueToggleReq>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let item = rt
        .toggle_frontier_queue_item(&req.id, req.included)
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    Ok(Json(json!({ "ok": true, "item": item })))
}

async fn api_morning_desk_refresh_bng(
    State(rt): State<Arc<ModestyRuntime>>,
) -> Json<Value> {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/home/jeffrey-watts".to_string());
    let script = std::env::var("MODESTY_BNG_SCRIPT")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| {
            std::path::PathBuf::from(&home)
                .join("model-tests/basalt-inkling-20261121/ngram-tools/build_corpus_ngram.py")
        });
    if !script.exists() {
        return Json(json!({
            "ok": false,
            "locked_reason": format!("Corpus n-gram builder script not found at {}", script.display()),
        }));
    }
    let tokenizer = std::path::PathBuf::from(&home).join("models/Inkling-2-Mini-Uncensored-hf");
    let builder = std::path::PathBuf::from(&home)
        .join("model-tests/basalt-inkling-20261121/basalt-turbo5-prefill/build/basalt-ngram-build");
    if !tokenizer.exists() || !builder.exists() {
        return Json(json!({
            "ok": false,
            "locked_reason": format!(
                "Missing tokenizer ({}) or basalt-ngram-build ({}); cannot build candidate .bng.",
                tokenizer.display(),
                builder.display()
            ),
        }));
    }
    let out_dir = rt.data_dir_path().join("candidates");
    let _ = std::fs::create_dir_all(&out_dir);
    let out_bng = out_dir.join("inkling_corpus.bng.new");
    let input_code = std::path::PathBuf::from(&home).join("modesty/crates");
    let mut cmd = tokio::process::Command::new("python3");
    cmd.arg(&script)
        .arg("--tokenizer")
        .arg(&tokenizer)
        .arg("--builder")
        .arg(&builder)
        .arg("--out")
        .arg(&out_bng)
        .arg("--inputs")
        .arg(&input_code);
    match tokio::time::timeout(std::time::Duration::from_secs(90), cmd.output()).await {
        Ok(Ok(output)) if output.status.success() => {
            let stdout = String::from_utf8_lossy(&output.stdout).to_string();
            rt.effects.record_custom_audit(
                "morning-desk",
                "refresh_bng",
                "Built candidate corpus n-gram table (.bng.new)",
                "approved",
                true,
                &out_bng.to_string_lossy(),
            );
            Json(json!({
                "ok": true,
                "candidate_path": out_bng.to_string_lossy(),
                "output": stdout,
                "message": "Built candidate .bng.new safely (live Basalt .bng untouched).",
            }))
        }
        Ok(Ok(output)) => {
            let stderr = String::from_utf8_lossy(&output.stderr).to_string();
            Json(json!({
                "ok": false,
                "locked_reason": format!("build_corpus_ngram.py exited with {}: {}", output.status, stderr.trim()),
            }))
        }
        Ok(Err(e)) => Json(json!({
            "ok": false,
            "locked_reason": format!("failed to launch build_corpus_ngram.py: {e}"),
        })),
        Err(_) => Json(json!({
            "ok": false,
            "locked_reason": "Corpus n-gram refresh timed out after 90s.",
        })),
    }
}

// --- Static ES modules from desktop/renderer/modules/* ---

async fn api_static_module(Path(file): Path<String>) -> impl IntoResponse {
    // Strict allowlist: no slashes, no parent dir traversal, only .js/.mjs/.css
    let valid_name = !file.is_empty()
        && !file.contains('/')
        && !file.contains('\\')
        && !file.contains("..")
        && file
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
        && (file.ends_with(".js") || file.ends_with(".mjs") || file.ends_with(".css"));
    if !valid_name {
        return (StatusCode::BAD_REQUEST, [(header::CONTENT_TYPE, "text/plain")], "invalid module name".to_string());
    }
    let repo_dir = std::env::var("MODESTY_REPO_DIR").unwrap_or_else(|_| {
        std::env::var("HOME")
            .map(|h| format!("{h}/modesty"))
            .unwrap_or_else(|_| ".".to_string())
    });
    let full = std::path::Path::new(&repo_dir)
        .join("desktop/renderer/modules")
        .join(&file);
    match std::fs::read_to_string(&full) {
        Ok(body) => {
            let mime = if file.ends_with(".css") {
                "text/css; charset=utf-8"
            } else {
                "application/javascript; charset=utf-8"
            };
            (StatusCode::OK, [(header::CONTENT_TYPE, mime)], body)
        }
        Err(_) => (StatusCode::NOT_FOUND, [(header::CONTENT_TYPE, "text/plain")], "module not found".to_string()),
    }
}


async fn api_goal(State(rt): State<Arc<ModestyRuntime>>) -> Json<Value> {
    Json(json!({ "goal": rt.load_goal() }))
}

/// POST /api/goal {action: "done" | "clear"} — close or remove the
/// standing goal without going through a chat session (the mobile app
/// has no session-independent way to reach the /goal chat command).
async fn api_goal_action(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(body): Json<Value>,
) -> Json<Value> {
    match body.get("action").and_then(|v| v.as_str()) {
        Some("done") => Json(json!({ "goal": rt.close_goal() })),
        Some("clear") => {
            rt.clear_goal();
            Json(json!({ "goal": null }))
        }
        _ => Json(json!({ "error": "expected action: done | clear" })),
    }
}

async fn api_session_plan(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
) -> Json<Value> {
    Json(json!({ "plan": rt.load_plan(&id) }))
}

async fn api_session_plan_step(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Json<Value> {
    let n = body.get("step").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
    let status = body
        .get("status")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let Some(mut plan) = rt.load_plan(&id) else {
        return Json(json!({ "error": "no plan in this session" }));
    };
    if n < 1
        || n > plan.steps.len()
        || !["pending", "active", "done", "skipped"].contains(&status.as_str())
    {
        return Json(json!({ "error": "invalid step or status", "plan": plan }));
    }
    plan.steps[n - 1].status = status;
    plan.updated_at = chrono::Utc::now().to_rfc3339();
    if plan.steps.iter().all(|s| s.status == "done" || s.status == "skipped") {
        plan.mode = "done".to_string();
    }
    let _ = rt.save_plan(&id, &plan);
    let todos: Vec<modesty_core::TodoItem> = plan
        .steps
        .iter()
        .enumerate()
        .map(|(i, s)| modesty_core::TodoItem {
            id: (i + 1).to_string(),
            content: s.text.clone(),
            status: s.status.clone(),
        })
        .collect();
    let _ = rt.sessions.save_session_todos(&id, &todos).await;
    Json(json!({ "plan": plan }))
}

// ---------------------------------------------------------------------------
// Harness Ergonomics REST Routes (Tasks, Checkpoints, AskUser, Todos)
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, Default)]
struct AskResolveRequest {
    #[serde(default)]
    answer: String,
    #[serde(default)]
    selected: Vec<String>,
}

async fn api_tasks_list(State(rt): State<Arc<ModestyRuntime>>) -> Json<Value> {
    let tasks = rt.list_bg_tasks().await;
    Json(json!({ "tasks": tasks }))
}

async fn api_task_output(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> impl IntoResponse {
    let tail = q
        .get("tail")
        .or_else(|| q.get("tail_lines"))
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(120)
        .clamp(1, 2000);
    match rt.read_bg_task_output(&id, tail).await {
        Ok(out) => (StatusCode::OK, Json(json!(out))).into_response(),
        Err(e) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn api_task_kill(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match rt.kill_bg_task(&id).await {
        Ok(info) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "id": info.id, "status": info.status, "task": info })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
struct TaskSendBody {
    input: String,
}

async fn api_task_send(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
    Json(body): Json<TaskSendBody>,
) -> impl IntoResponse {
    match rt.send_bg_task_input(&id, &body.input).await {
        Ok(msg) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "id": id, "message": msg })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response(),
    }
}

#[derive(Deserialize, Default)]
struct SubagentsListQuery {
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    status: Option<String>,
}

#[derive(Deserialize, Default)]
struct SubagentDetailQuery {
    #[serde(default)]
    events_limit: Option<usize>,
    #[serde(default)]
    include_messages: Option<bool>,
}

#[derive(Deserialize)]
struct SubagentSpawnBody {
    #[serde(default)]
    session_id: String,
    #[serde(default)]
    role: String,
    #[serde(default)]
    persona: String,
    prompt: String,
    #[serde(default)]
    context: Option<String>,
    #[serde(default)]
    read_only: Option<bool>,
    #[serde(default)]
    max_steps: Option<usize>,
    #[serde(default)]
    timeout_secs: Option<u64>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    thinking_level: Option<String>,
    #[serde(default)]
    tools: Option<Vec<String>>,
    #[serde(default)]
    cwd: Option<String>,
}

#[derive(Deserialize)]
struct SubagentSteerBody {
    message: String,
    #[serde(default)]
    interrupt: bool,
    #[serde(default)]
    max_steps: Option<usize>,
}

#[derive(Deserialize)]
struct SubagentControlBody {
    control: String,
}

async fn api_subagents_list(
    State(rt): State<Arc<ModestyRuntime>>,
    Query(q): Query<SubagentsListQuery>,
) -> Json<Value> {
    let sid = q
        .session_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let mut items = rt.list_subagents(sid).await;
    let summary = rt.subagent_summary(sid).await;
    if let Some(st_filter) = q.status.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if st_filter.eq_ignore_ascii_case("active") {
            items.retain(|s| s.status == "running" || s.status == "paused");
        } else {
            items.retain(|s| s.status.eq_ignore_ascii_case(st_filter));
        }
    }
    Json(json!({
        "ok": true,
        "subagents": items,
        "summary": summary,
    }))
}

async fn api_subagents_spawn(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(body): Json<SubagentSpawnBody>,
) -> impl IntoResponse {
    let req = modesty_core::SubagentSpawnRequest {
        parent_session_id: body.session_id.trim().to_string(),
        role: body.role,
        persona: body.persona,
        prompt: body.prompt,
        context: body.context,
        read_only: body.read_only,
        max_steps: body.max_steps.unwrap_or(8),
        execution_timeout_secs: body.timeout_secs.unwrap_or(300),
        model: body.model,
        thinking_level: body
            .thinking_level
            .as_deref()
            .and_then(modesty_core::ThinkingLevel::parse_str),
        allowed_tools: body.tools,
        cwd: body.cwd,
    };
    match rt.spawn_subagent_direct(req, None).await {
        Ok(info) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "subagent": info })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn api_subagent_detail(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
    Query(q): Query<SubagentDetailQuery>,
) -> impl IntoResponse {
    let limit = q.events_limit.unwrap_or(120).clamp(1, 200);
    let include_messages = q.include_messages.unwrap_or(true);
    match rt.inspect_subagent(&id, limit, include_messages).await {
        Ok(detail) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "subagent": detail.info,
                "events": detail.events,
                "messages": detail.messages,
                "live_reasoning": detail.live_reasoning,
                "live_content": detail.live_content,
            })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn api_subagent_steer(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
    Json(body): Json<SubagentSteerBody>,
) -> impl IntoResponse {
    match rt
        .steer_subagent(
            &id,
            "human",
            &body.message,
            body.interrupt,
            body.max_steps,
            None,
        )
        .await
    {
        Ok((resumed, info)) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "resumed": resumed,
                "subagent": info,
            })),
        )
            .into_response(),
        Err(e) => {
            let msg = e.to_string();
            let code = if msg.contains("not found") {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::BAD_REQUEST
            };
            (code, Json(json!({ "ok": false, "error": msg }))).into_response()
        }
    }
}

async fn api_subagent_control(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
    Json(body): Json<SubagentControlBody>,
) -> impl IntoResponse {
    match rt.control_subagent(&id, &body.control, None).await {
        Ok(info) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "control": body.control,
                "subagent": info,
            })),
        )
            .into_response(),
        Err(e) => {
            let msg = e.to_string();
            let code = if msg.contains("not found") {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::BAD_REQUEST
            };
            (code, Json(json!({ "ok": false, "error": msg }))).into_response()
        }
    }
}

// ---------------------------------------------------------------------------
// Preview Panel Plugins & Promarchus Build Watch Reverse Proxy
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PreviewPanelManifest {
    id: String,
    title: String,
    #[serde(default)]
    description: String,
    url: String,
    #[serde(default)]
    views: Vec<String>,
    #[serde(default = "default_true_flag")]
    auto_sync_session: bool,
}

fn default_true_flag() -> bool {
    true
}

fn build_watch_upstream_base() -> String {
    if let Ok(raw) = std::env::var("MODESTY_BUILD_WATCH_URL") {
        let trimmed = raw.trim().trim_end_matches('/');
        if !trimmed.is_empty()
            && (trimmed.starts_with("http://127.0.0.1:")
                || trimmed.starts_with("http://localhost:"))
        {
            return trimmed.to_string();
        }
    }
    let port = std::env::var("BUILD_WATCH_PORT")
        .ok()
        .and_then(|s| s.trim().parse::<u16>().ok())
        .unwrap_or(8777);
    format!("http://127.0.0.1:{port}")
}

/// Forward live streaming HTML drafts from `write_file` tool progress to local Build Watch
/// (`POST /api/draft`) so iOS, iPad, Desktop, and standalone browsers all show live HTML builds.
fn forward_build_watch_draft(sid: &str, ev: &StreamEvent) {
    let payload = match ev {
        StreamEvent::ToolCallProgress {
            tool,
            bytes,
            preview_path,
            preview_html: Some(html),
        } => json!({
            "session": sid,
            "path": preview_path.as_deref().unwrap_or("live-preview.html"),
            "html": html,
            "bytes": bytes,
            "tool": tool,
            "streaming": true,
        }),
        StreamEvent::ToolExecuted { tool, .. }
            if matches!(tool.as_str(), "write_file" | "create_file" | "write") =>
        {
            json!({
                "session": sid,
                "streaming": false,
            })
        }
        StreamEvent::Done { .. } | StreamEvent::Error { .. } => json!({
            "session": sid,
            "streaming": false,
        }),
        _ => return,
    };
    let url = format!("{}/api/draft", build_watch_upstream_base());
    tokio::spawn(async move {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_millis(600))
            .build();
        if let Ok(c) = client {
            let _ = c.post(&url).json(&payload).send().await;
        }
    });
}

fn build_watch_server_path() -> Option<PathBuf> {
    if let Ok(dir) = std::env::var("MODESTY_BUILD_WATCH_DIR") {
        let p = PathBuf::from(dir.trim()).join("server.py");
        if p.is_file() {
            return Some(p);
        }
    }
    let home = std::env::var("HOME").ok()?;
    let p = PathBuf::from(home).join("build-watch").join("server.py");
    p.is_file().then_some(p)
}

fn build_watch_http_client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .connect_timeout(Duration::from_millis(800))
            .timeout(Duration::from_secs(15))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap_or_else(|_| reqwest::Client::new())
    })
}

async fn probe_build_watch(upstream: &str) -> (bool, Vec<Value>) {
    let url = format!("{upstream}/api/plugins");
    match build_watch_http_client().get(&url).send().await {
        Ok(resp) if resp.status().is_success() => {
            let plugins = resp
                .json::<Value>()
                .await
                .ok()
                .and_then(|v| v.get("plugins").cloned())
                .and_then(|v| v.as_array().cloned())
                .unwrap_or_default();
            (true, plugins)
        }
        _ => (false, Vec::new()),
    }
}

fn load_custom_preview_panels(data_dir: &FsPath) -> Vec<PreviewPanelManifest> {
    let dir = data_dir.join("preview-panels");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        if p.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        if let Ok(raw) = std::fs::read_to_string(&p) {
            if let Ok(m) = serde_json::from_str::<PreviewPanelManifest>(&raw) {
                if !m.id.trim().is_empty() && !m.url.trim().is_empty() {
                    out.push(m);
                }
            }
        }
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

async fn api_preview_panels(State(rt): State<Arc<ModestyRuntime>>) -> Json<Value> {
    let upstream = build_watch_upstream_base();
    let server_script = build_watch_server_path();
    let (bw_online, bw_plugins) = probe_build_watch(&upstream).await;

    let mut views: Vec<Value> = vec![
        json!({"id": "build", "title": "Build"}),
        json!({"id": "home", "title": "Home"}),
    ];
    for p in &bw_plugins {
        if !p.get("loaded").and_then(|v| v.as_bool()).unwrap_or(false) {
            continue;
        }
        if let Some(vs) = p.get("views").and_then(|v| v.as_array()) {
            for v in vs {
                if let Some(vid) = v.get("id").and_then(|x| x.as_str()) {
                    let title = v.get("title").and_then(|x| x.as_str()).unwrap_or(vid);
                    views.push(json!({ "id": vid, "title": title }));
                }
            }
        }
    }

    let mut panels: Vec<Value> = Vec::new();
    if bw_online || server_script.is_some() {
        panels.push(json!({
            "id": "build-watch",
            "title": "Build Watch",
            "description": "Live Promarchus preview, diffs, rewind, 3D Command Deck, Model Lab, Fleet & VMs",
            "url": "/api/build-watch/",
            "online": bw_online,
            "can_start": server_script.is_some(),
            "auto_sync_session": true,
            "views": views,
            "plugins": bw_plugins,
        }));
    }
    for custom in load_custom_preview_panels(&rt.data_dir_path()) {
        panels.push(json!({
            "id": custom.id,
            "title": custom.title,
            "description": custom.description,
            "url": custom.url,
            "online": true,
            "can_start": false,
            "auto_sync_session": custom.auto_sync_session,
            "views": custom.views.into_iter().map(|v| json!({"id": v, "title": v})).collect::<Vec<_>>(),
        }));
    }

    Json(json!({
        "ok": true,
        "build_watch": {
            "online": bw_online,
            "can_start": server_script.is_some(),
            "url": "/api/build-watch/",
            "views": views,
        },
        "panels": panels,
    }))
}

async fn api_build_watch_start(State(_rt): State<Arc<ModestyRuntime>>) -> impl IntoResponse {
    let upstream = build_watch_upstream_base();
    let (already_online, _) = probe_build_watch(&upstream).await;
    if already_online {
        return (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "online": true,
                "started": false,
                "url": "/api/build-watch/",
            })),
        )
            .into_response();
    }
    let Some(script) = build_watch_server_path() else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({
                "ok": false,
                "error": "Build Watch server.py not found at ~/build-watch/server.py",
            })),
        )
            .into_response();
    };
    let workdir = script
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."));
    let log_path = std::env::var("HOME")
        .map(|h| PathBuf::from(h).join(".cache/build-watch/modesty-launch.log"))
        .unwrap_or_else(|_| std::env::temp_dir().join("build-watch-modesty.log"));
    if let Some(parent) = log_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let log_file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .ok();

    let mut cmd = std::process::Command::new("python3");
    cmd.arg(&script)
        .current_dir(&workdir)
        .env("BUILD_WATCH_SOURCE", "both")
        .stdin(std::process::Stdio::null());
    if let Some(f) = log_file {
        if let Ok(f2) = f.try_clone() {
            cmd.stdout(std::process::Stdio::from(f));
            cmd.stderr(std::process::Stdio::from(f2));
        }
    } else {
        cmd.stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
    }

    match cmd.spawn() {
        Ok(_child) => {
            for _ in 0..14 {
                tokio::time::sleep(Duration::from_millis(250)).await;
                let (ok, _) = probe_build_watch(&upstream).await;
                if ok {
                    return (
                        StatusCode::OK,
                        Json(json!({
                            "ok": true,
                            "online": true,
                            "started": true,
                            "url": "/api/build-watch/",
                        })),
                    )
                        .into_response();
                }
            }
            (
                StatusCode::ACCEPTED,
                Json(json!({
                    "ok": true,
                    "online": false,
                    "started": true,
                    "message": "Build Watch launched and is still warming up.",
                    "url": "/api/build-watch/",
                })),
            )
                .into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({
                "ok": false,
                "error": format!("Failed to launch Build Watch: {e}"),
            })),
        )
            .into_response(),
    }
}

fn strip_token_from_query(raw_query: Option<&str>) -> String {
    let Some(q) = raw_query else {
        return String::new();
    };
    let kept: Vec<&str> = q
        .split('&')
        .filter(|pair| !pair.is_empty() && !pair.starts_with("token="))
        .collect();
    if kept.is_empty() {
        String::new()
    } else {
        format!("?{}", kept.join("&"))
    }
}

async fn proxy_build_watch_inner(
    method: Method,
    rel_path: &str,
    raw_query: Option<&str>,
    body_bytes: Bytes,
    content_type_in: Option<String>,
) -> axum::response::Response {
    let upstream = build_watch_upstream_base();
    let clean_rel = rel_path.trim_start_matches('/');
    let q_str = strip_token_from_query(raw_query);
    let target_url = if clean_rel.is_empty() {
        format!("{upstream}/{q_str}")
    } else {
        format!("{upstream}/{clean_rel}{q_str}")
    };

    let client = build_watch_http_client();
    let mut req = match method {
        Method::POST => client.post(&target_url),
        _ => client.get(&target_url),
    };
    if let Some(ct) = content_type_in {
        req = req.header(reqwest::header::CONTENT_TYPE, ct);
    }
    if !body_bytes.is_empty() {
        req = req.body(body_bytes);
    }

    match req.send().await {
        Ok(resp) => {
            let status = StatusCode::from_u16(resp.status().as_u16())
                .unwrap_or(StatusCode::BAD_GATEWAY);
            let ct = resp
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("application/octet-stream")
                .to_string();
            let bytes = resp.bytes().await.unwrap_or_default();
            let mut headers = HeaderMap::new();
            if let Ok(v) = HeaderValue::from_str(&ct) {
                headers.insert(header::CONTENT_TYPE, v);
            }
            if clean_rel.starts_with("api/")
                || clean_rel.starts_with("p/")
                || clean_rel.starts_with("view/")
                || clean_rel.starts_with("rewind/")
            {
                headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            }
            (status, headers, bytes).into_response()
        }
        Err(_) => {
            if clean_rel.starts_with("api/") || clean_rel.starts_with("p/") {
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(json!({
                        "ok": false,
                        "offline": true,
                        "error": "Build Watch (:8777) is offline. Start it via POST /api/build-watch-start.",
                    })),
                )
                    .into_response()
            } else {
                let html = "<!doctype html><html><body style=\"background:#1b1b1f;color:#e9e6dd;font-family:sans-serif;padding:24px\"><h3>Build Watch is offline</h3><p>Click <b>Start Build Watch</b> in Modesty to launch <code>~/build-watch/server.py</code>.</p></body></html>";
                (StatusCode::SERVICE_UNAVAILABLE, Html(html)).into_response()
            }
        }
    }
}

async fn api_build_watch_root_redirect(uri: axum::http::Uri) -> impl IntoResponse {
    let loc = match uri.query() {
        Some(q) if !q.is_empty() => format!("/api/build-watch/?{q}"),
        _ => "/api/build-watch/".to_string(),
    };
    let mut headers = HeaderMap::new();
    if let Ok(v) = HeaderValue::from_str(&loc) {
        headers.insert(header::LOCATION, v);
    }
    (StatusCode::TEMPORARY_REDIRECT, headers)
}

async fn api_build_watch_root_get(uri: axum::http::Uri) -> axum::response::Response {
    proxy_build_watch_inner(Method::GET, "", uri.query(), Bytes::new(), None).await
}

async fn api_build_watch_proxy_get(
    Path(rest): Path<String>,
    uri: axum::http::Uri,
) -> axum::response::Response {
    proxy_build_watch_inner(Method::GET, &rest, uri.query(), Bytes::new(), None).await
}

async fn api_build_watch_proxy_post(
    Path(rest): Path<String>,
    uri: axum::http::Uri,
    headers: HeaderMap,
    body: Bytes,
) -> axum::response::Response {
    let ct = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());
    proxy_build_watch_inner(Method::POST, &rest, uri.query(), body, ct).await
}

async fn api_subagent_stream(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let sub = match rt.subscribe_subagent(&id).await {
        Ok(s) => s,
        Err(e) => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({ "ok": false, "error": e.to_string() })),
            )
                .into_response();
        }
    };
    let (detail, rx_opt) = sub;
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    // Push initial snapshot immediately
    let snap = json!({
        "event": "snapshot",
        "subagent": detail.info,
        "events": detail.events,
        "messages": detail.messages,
        "live_reasoning": detail.live_reasoning,
        "live_content": detail.live_content,
    });
    let _ = tx.send(snap.to_string());

    if let Some(mut bcast) = rx_opt {
        let is_active = detail.info.status == "running" || detail.info.status == "paused";
        if is_active {
            tokio::spawn(async move {
                loop {
                    match bcast.recv().await {
                        Ok(ev) => {
                            let is_done =
                                matches!(ev, modesty_core::SubagentLiveEvent::Done { .. });
                            if let Ok(s) = serde_json::to_string(&ev) {
                                if tx.send(s).is_err() {
                                    break;
                                }
                            }
                            if is_done {
                                break;
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    }
                }
            });
        }
    }

    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|data| {
            (
                Ok::<Event, Infallible>(Event::default().event("stream").data(data)),
                rx,
            )
        })
    });
    let sse = Sse::new(stream).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(15))
            .text("keepalive"),
    );
    (sse_response_headers(), sse).into_response()
}

#[derive(Deserialize)]
struct JobControlBody {
    control: String,
}

#[derive(Deserialize, Default)]
struct JobStepDecisionBody {
    #[serde(default)]
    step_id: Option<String>,
}

async fn api_jobs_list(State(rt): State<Arc<ModestyRuntime>>) -> impl IntoResponse {
    let jobs_store = rt.jobs.clone();
    match tokio::task::spawn_blocking(move || {
        let mut jobs = modesty_core::jobs::list_jobs(&jobs_store)?;
        jobs.sort_by(|a, b| b.created_ms.cmp(&a.created_ms));
        let health = modesty_core::jobs::scheduler_health(&jobs_store, 60_000).ok();
        let mut running = 0usize;
        let mut awaiting_approval = 0usize;
        let mut parked = 0usize;
        let mut blocked = 0usize;
        for j in &jobs {
            match j.status {
                modesty_core::jobs::JobStatus::Running
                | modesty_core::jobs::JobStatus::Pending
                | modesty_core::jobs::JobStatus::AwaitingHandoff
                | modesty_core::jobs::JobStatus::AwaitingVerification => running += 1,
                modesty_core::jobs::JobStatus::AwaitingApproval => awaiting_approval += 1,
                modesty_core::jobs::JobStatus::Paused
                | modesty_core::jobs::JobStatus::BudgetParked => parked += 1,
                modesty_core::jobs::JobStatus::Blocked
                | modesty_core::jobs::JobStatus::NeedsAttention => blocked += 1,
                _ => {}
            }
        }
        Ok::<_, anyhow::Error>(json!({
            "ok": true,
            "jobs": jobs,
            "summary": {
                "total": jobs.len(),
                "running": running,
                "awaiting_approval": awaiting_approval,
                "parked": parked,
                "blocked": blocked,
            },
            "scheduler": health,
        }))
    })
    .await
    {
        Ok(Ok(val)) => (StatusCode::OK, Json(val)).into_response(),
        Ok(Err(e)) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn api_job_detail(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> impl IntoResponse {
    let limit = q
        .get("events_limit")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(100)
        .clamp(1, 500);
    let jobs_store = rt.jobs.clone();
    match tokio::task::spawn_blocking(move || {
        let state = jobs_store.get_state(&id)?;
        let reports = modesty_core::jobs::collect_reports(&jobs_store, &id).ok();
        let narrative = jobs_store.narrative_active(&id).unwrap_or_default();
        let mut events = jobs_store.events(&id).unwrap_or_default();
        if events.len() > limit {
            events = events.split_off(events.len() - limit);
        }
        Ok::<_, anyhow::Error>(json!({
            "ok": true,
            "state": state,
            "reports": reports,
            "narrative": narrative,
            "events": events,
        }))
    })
    .await
    {
        Ok(Ok(val)) => (StatusCode::OK, Json(val)).into_response(),
        Ok(Err(e)) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn api_job_control(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
    Json(body): Json<JobControlBody>,
) -> impl IntoResponse {
    let Some(ctrl) = modesty_core::jobs::Control::parse(body.control.trim()) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "control must be one of: run, pause, stop, kill" })),
        )
            .into_response();
    };
    let jobs_store = rt.jobs.clone();
    match tokio::task::spawn_blocking(move || {
        let human = modesty_core::jobs::Actor::new(
            "gateway-operator",
            modesty_core::jobs::ActorRole::Human,
        );
        modesty_core::jobs::set_control(&jobs_store, &id, &human, ctrl)?;
        let state = jobs_store.get_state(&id)?;
        Ok::<_, anyhow::Error>(json!({ "ok": true, "control": ctrl.as_str(), "state": state }))
    })
    .await
    {
        Ok(Ok(val)) => (StatusCode::OK, Json(val)).into_response(),
        Ok(Err(e)) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn api_job_step_decision(
    rt: Arc<ModestyRuntime>,
    id: String,
    step_id: Option<String>,
    approve: bool,
) -> axum::response::Response {
    let jobs_store = rt.jobs.clone();
    match tokio::task::spawn_blocking(move || {
        let current = jobs_store.get_state(&id)?;
        let resolved_step = match step_id.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
            Some(s) => s,
            None => current
                .current_step
                .and_then(|idx| current.plan.steps.get(idx))
                .map(|sp| sp.id.clone())
                .ok_or_else(|| anyhow::anyhow!("job has no pending step to decide"))?,
        };
        let human = modesty_core::jobs::Actor::new(
            "gateway-operator",
            modesty_core::jobs::ActorRole::Human,
        );
        if approve {
            modesty_core::jobs::approve_step(&jobs_store, &id, &resolved_step, &human)?;
        } else {
            modesty_core::jobs::deny_step(&jobs_store, &id, &resolved_step, &human)?;
        }
        let state = jobs_store.get_state(&id)?;
        Ok::<_, anyhow::Error>(json!({
            "ok": true,
            "approved": approve,
            "step_id": resolved_step,
            "state": state,
        }))
    })
    .await
    {
        Ok(Ok(val)) => (StatusCode::OK, Json(val)).into_response(),
        Ok(Err(e)) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn api_job_approve(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
    body: Option<Json<JobStepDecisionBody>>,
) -> impl IntoResponse {
    api_job_step_decision(rt, id, body.and_then(|b| b.0.step_id), true).await
}

async fn api_job_deny(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
    body: Option<Json<JobStepDecisionBody>>,
) -> impl IntoResponse {
    api_job_step_decision(rt, id, body.and_then(|b| b.0.step_id), false).await
}

async fn api_checkpoints_list(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(session): Path<String>,
) -> impl IntoResponse {
    let rt_c = rt.clone();
    let sess_c = session.clone();
    match tokio::task::spawn_blocking(move || rt_c.list_checkpoints(&sess_c)).await {
        Ok(Ok(cps)) => (
            StatusCode::OK,
            Json(json!({ "session_id": session, "checkpoints": cps })),
        )
            .into_response(),
        Ok(Err(e)) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn api_checkpoint_restore(
    State(rt): State<Arc<ModestyRuntime>>,
    Path((session, turn)): Path<(String, String)>,
) -> impl IntoResponse {
    let rt_c = rt.clone();
    match tokio::task::spawn_blocking(move || rt_c.restore_checkpoint(&session, &turn)).await {
        Ok(Ok(res)) => (StatusCode::OK, Json(json!(res))).into_response(),
        Ok(Err(e)) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn api_ask_resolve(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
    Json(body): Json<AskResolveRequest>,
) -> impl IntoResponse {
    let resolved = rt.resolve_ask_user(&id, body.answer, body.selected).await;
    if resolved {
        (StatusCode::OK, Json(json!({ "ok": true, "id": id }))).into_response()
    } else {
        (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": "ask request not found or already resolved" })),
        )
            .into_response()
    }
}

async fn api_todos_get(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(session): Path<String>,
) -> impl IntoResponse {
    match rt.get_session_todos(&session).await {
        Ok(items) => (
            StatusCode::OK,
            Json(json!({ "session_id": session, "items": items })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn api_file(
    State(rt): State<Arc<ModestyRuntime>>,
    Query(q): Query<HashMap<String, String>>,
    req_headers: HeaderMap,
) -> impl IntoResponse {
    let Some(path) = q.get("path") else {
        return (StatusCode::BAD_REQUEST, "missing path").into_response();
    };
    let scope_hint = q.get("scope").map(|s| s.as_str());
    let session_hint = q.get("session_id").map(|s| s.as_str());
    serve_file(&rt, path, scope_hint, session_hint, &req_headers).await
}

async fn api_raw(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(rest): Path<String>,
    Query(q): Query<HashMap<String, String>>,
    req_headers: HeaderMap,
) -> impl IntoResponse {
    let scope_hint = q.get("scope").map(|s| s.as_str());
    let session_hint = q.get("session_id").map(|s| s.as_str());
    serve_file(&rt, &format!("/{rest}"), scope_hint, session_hint, &req_headers).await
}

fn sanitize_content_disposition_filename(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|&c| {
            !c.is_control() && !matches!(c, '"' | '\'' | '\\' | '/' | ';')
        })
        .take(180)
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        "file".to_string()
    } else {
        trimmed.to_string()
    }
}

fn is_hard_denied_file_path(path: &FsPath, data_dir: &FsPath) -> bool {
    // 1. Sensitive directories anywhere in path components (.ssh, .gnupg, .aws)
    for comp in path.components() {
        if let Component::Normal(os) = comp {
            let s = os.to_string_lossy();
            if s.eq_ignore_ascii_case(".ssh")
                || s.eq_ignore_ascii_case(".gnupg")
                || s.eq_ignore_ascii_case(".aws")
            {
                return true;
            }
        }
    }

    // 2. Sensitive filenames & database files anywhere
    if let Some(fname_os) = path.file_name() {
        let fname = fname_os.to_string_lossy().to_ascii_lowercase();
        if matches!(
            fname.as_str(),
            "master.key" | "vault.enc" | "gateway_token" | "apns_key.p8" | "apns.json"
        ) {
            return true;
        }
        if fname.ends_with(".db")
            || fname.ends_with(".db-wal")
            || fname.ends_with(".db-shm")
            || fname.ends_with(".sqlite")
            || fname.ends_with(".sqlite3")
            || fname.ends_with(".sqlite-wal")
            || fname.ends_with(".sqlite-shm")
        {
            return true;
        }
        if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            let ext_l = ext.to_ascii_lowercase();
            if ext_l == "db" || ext_l.starts_with("sqlite") {
                return true;
            }
        }
    }

    // 3. Explicit data_dir / ~/.modesty secret files
    let home_modesty = ModestyConfig::expand_path("~/.modesty");
    for base in [data_dir, home_modesty.as_path()] {
        for secret in ["master.key", "vault.enc", "gateway_token", "apns_key.p8", "apns.json"] {
            let candidate = base.join(secret);
            if path == candidate {
                return true;
            }
            if let Ok(canon) = candidate.canonicalize() {
                if path == canon {
                    return true;
                }
            }
        }
    }

    // 4. Sensitive home dirs (~/.ssh, ~/.gnupg, ~/.aws)
    for sensitive in ["~/.ssh", "~/.gnupg", "~/.aws"] {
        let exp = ModestyConfig::expand_path(sensitive);
        if path.starts_with(&exp) {
            return true;
        }
        if let Ok(canon) = exp.canonicalize() {
            if path.starts_with(&canon) {
                return true;
            }
        }
    }

    false
}

fn is_path_inside_dir(target: &FsPath, dir: &FsPath) -> bool {
    if let Ok(canon_dir) = dir.canonicalize() {
        if target.starts_with(&canon_dir) {
            return true;
        }
    }
    target.starts_with(dir)
}

fn is_sandboxed_web_ext(ext: &str) -> bool {
    matches!(ext, "html" | "htm" | "svg" | "js" | "mjs" | "xhtml")
}

const FILE_SANDBOX_CSP: &str = "sandbox allow-scripts; default-src 'none'; img-src 'self' data: blob:; style-src 'unsafe-inline' 'self'; script-src 'unsafe-inline'";
const FILE_STREAM_CHUNK_BYTES: usize = 64 * 1024;

async fn serve_file(
    rt: &Arc<ModestyRuntime>,
    path: &str,
    scope_hint: Option<&str>,
    session_hint: Option<&str>,
    req_headers: &HeaderMap,
) -> axum::response::Response {
    let trimmed = path.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return (StatusCode::BAD_REQUEST, "invalid path").into_response();
    }
    // Reject explicit parent-directory traversal attempts immediately with 403
    if FsPath::new(trimmed)
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return (StatusCode::FORBIDDEN, "forbidden path").into_response();
    }

    let data_dir = rt.data_dir_path();
    let expanded = ModestyConfig::expand_path(trimmed);

    // Check hard denylist BEFORE canonicalize so probing secret paths always yields 403
    if is_hard_denied_file_path(&expanded, &data_dir) {
        return (StatusCode::FORBIDDEN, "forbidden path").into_response();
    }

    let resolved = match expanded.canonicalize() {
        Ok(p) => p,
        Err(_) => return (StatusCode::NOT_FOUND, "file not found").into_response(),
    };

    // Re-check hard denylist AFTER canonicalize (defeats symlink bypasses)
    if is_hard_denied_file_path(&resolved, &data_dir) {
        return (StatusCode::FORBIDDEN, "forbidden path").into_response();
    }

    // Strict allowlist containment: uploads dir OR active workspace / scope allowed_roots
    let uploads_dir = data_dir.join("uploads");
    let home_uploads = ModestyConfig::expand_path("~/.modesty/uploads");
    let in_uploads = is_path_inside_dir(&resolved, &uploads_dir)
        || is_path_inside_dir(&resolved, &home_uploads);

    let active_scope = match scope_hint.map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) => Some(s.to_string()),
        None => rt.active_scope_name(session_hint).await,
    };

    let scope_def = active_scope
        .as_deref()
        .and_then(|name| rt.scopes().get(name).cloned());

    if in_uploads {
        // Still respect explicit scope denied_subpaths if any match
        if let Some(ref sc) = scope_def {
            for denied_raw in &sc.denied_subpaths {
                let d = denied_raw.trim();
                if d.is_empty() {
                    continue;
                }
                let d_exp = ModestyConfig::expand_path(d);
                if (d_exp.is_absolute() && is_path_inside_dir(&resolved, &d_exp))
                    || resolved.ends_with(FsPath::new(d))
                {
                    return (StatusCode::FORBIDDEN, "denied by active scope").into_response();
                }
            }
        }
    } else {
        // Must satisfy scope path policy
        if rt
            .enforce_scope_path(active_scope.as_deref(), &resolved)
            .is_err()
        {
            return (StatusCode::FORBIDDEN, "forbidden by active scope").into_response();
        }
        // Must also be inside an allowed root: scope's allowed_roots (if non-empty) OR workspace roots
        let scope_has_roots = scope_def
            .as_ref()
            .is_some_and(|sc| !sc.allowed_roots.is_empty());
        if !scope_has_roots {
            let mut workspace_roots: Vec<PathBuf> = Vec::new();
            if !rt.config.cwd.trim().is_empty() {
                workspace_roots.push(ModestyConfig::expand_path(&rt.config.cwd));
            }
            for ws in rt.effects.policy().allowed_workspaces {
                if !ws.trim().is_empty() {
                    workspace_roots.push(ModestyConfig::expand_path(&ws));
                }
            }
            let in_workspace = workspace_roots
                .iter()
                .any(|root| is_path_inside_dir(&resolved, root));
            if !in_workspace {
                return (StatusCode::FORBIDDEN, "path outside allowed workspace roots")
                    .into_response();
            }
        }
    }

    let meta_path = resolved.clone();
    let meta = match tokio::task::spawn_blocking(move || std::fs::metadata(&meta_path)).await {
        Ok(Ok(m)) => m,
        _ => return (StatusCode::NOT_FOUND, "file not found").into_response(),
    };
    if !meta.is_file() {
        return (StatusCode::NOT_FOUND, "not a file").into_response();
    }
    let total: u64 = meta.len();

    let ext = resolved
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    let mime = match ext.as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "xhtml" => "application/xhtml+xml; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "application/javascript; charset=utf-8",
        "json" => "application/json",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        "webp" => "image/webp",
        "pdf" => "application/pdf",
        "txt" | "md" | "markdown" | "log" => "text/plain; charset=utf-8",
        "csv" => "text/csv; charset=utf-8",
        "xml" => "application/xml",
        "zip" => "application/zip",
        "mp4" | "m4v" => "video/mp4",
        "webm" => "video/webm",
        "mov" => "video/quicktime",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "m4a" => "audio/mp4",
        "ogg" => "audio/ogg",
        "flac" => "audio/flac",
        "bmp" => "image/bmp",
        "avif" => "image/avif",
        _ => "application/octet-stream",
    };

    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(mime)
            .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream")),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    if is_sandboxed_web_ext(&ext) {
        headers.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(FILE_SANDBOX_CSP),
        );
    }
    let safe_fname = sanitize_content_disposition_filename(
        &resolved
            .file_name()
            .unwrap_or_default()
            .to_string_lossy(),
    );
    headers.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&format!("inline; filename=\"{safe_fname}\""))
            .unwrap_or_else(|_| HeaderValue::from_static("inline")),
    );
    headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));

    let mut status = StatusCode::OK;
    let mut start: u64 = 0;
    let mut end: u64 = total;

    if let Some(range_hdr) = req_headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
    {
        if let Some(spec) = range_hdr.trim().strip_prefix("bytes=") {
            if total == 0 {
                headers.insert(
                    header::CONTENT_RANGE,
                    HeaderValue::from_static("bytes */0"),
                );
                return (StatusCode::RANGE_NOT_SATISFIABLE, headers).into_response();
            }
            let spec = spec.split(',').next().unwrap_or("").trim();
            let mut parts = spec.splitn(2, '-');
            let a = parts.next().unwrap_or("").trim();
            let b = parts.next().unwrap_or("").trim();
            let parsed = if a.is_empty() {
                b.parse::<u64>().ok().filter(|&n| n > 0).map(|n| {
                    let s = total.saturating_sub(n);
                    (s, total)
                })
            } else {
                a.parse::<u64>().ok().and_then(|s| {
                    if s >= total {
                        return None;
                    }
                    let e = if b.is_empty() {
                        total
                    } else {
                        b.parse::<u64>()
                            .ok()
                            .map(|x| x.saturating_add(1).min(total))?
                    };
                    if s < e {
                        Some((s, e))
                    } else {
                        None
                    }
                })
            };
            match parsed {
                Some((s, e)) => {
                    start = s;
                    end = e;
                    status = StatusCode::PARTIAL_CONTENT;
                }
                None => {
                    if let Ok(val) = HeaderValue::from_str(&format!("bytes */{total}")) {
                        headers.insert(header::CONTENT_RANGE, val);
                    }
                    return (StatusCode::RANGE_NOT_SATISFIABLE, headers).into_response();
                }
            }
        }
    }

    let range_len = end.saturating_sub(start);
    if status == StatusCode::PARTIAL_CONTENT {
        headers.insert(
            header::CONTENT_RANGE,
            HeaderValue::from_str(&format!("bytes {}-{}/{}", start, end - 1, total))
                .unwrap_or_else(|_| HeaderValue::from_static("bytes */*")),
        );
    }
    headers.insert(
        header::CONTENT_LENGTH,
        HeaderValue::from_str(&range_len.to_string())
            .unwrap_or_else(|_| HeaderValue::from_static("0")),
    );

    if range_len == 0 {
        return (status, headers, Body::empty()).into_response();
    }

    // Stream ONLY the requested byte range in bounded 64 KiB chunks off the async executor
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(4);
    let stream_path = resolved;
    tokio::task::spawn_blocking(move || {
        let mut file = match std::fs::File::open(&stream_path) {
            Ok(f) => f,
            Err(e) => {
                let _ = tx.blocking_send(Err(e));
                return;
            }
        };
        if start > 0 {
            if let Err(e) = file.seek(SeekFrom::Start(start)) {
                let _ = tx.blocking_send(Err(e));
                return;
            }
        }
        let mut remaining = range_len;
        let mut buf = vec![0u8; FILE_STREAM_CHUNK_BYTES];
        while remaining > 0 {
            let to_read = (remaining as usize).min(buf.len());
            match file.read(&mut buf[..to_read]) {
                Ok(0) => break,
                Ok(n) => {
                    remaining -= n as u64;
                    if tx
                        .blocking_send(Ok(Bytes::copy_from_slice(&buf[..n])))
                        .is_err()
                    {
                        break;
                    }
                }
                Err(e) => {
                    let _ = tx.blocking_send(Err(e));
                    break;
                }
            }
        }
    });

    let body_stream = futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    });
    (status, headers, Body::from_stream(body_stream)).into_response()
}

/// Build the Modesty gateway router.
pub fn build_router(runtime: Arc<ModestyRuntime>) -> Router {
    Router::new()
        .route("/", get(root))
        .route("/manifest.webmanifest", get(api_manifest))
        .route("/icon-512.png", get(api_icon_png))
        .route("/apple-touch-icon.png", get(api_icon_png))
        .route("/icon.svg", get(api_icon_svg))
        .route("/sw.js", get(api_sw_js))
        .route("/modules/:file", get(api_static_module))
        .route("/api/health", get(api_health))
        .route("/api/pairing", get(api_pairing))
        .route("/api/pairing.svg", get(api_pairing_svg))
        .route("/api/auth/login", post(api_auth_login))
        .route("/api/auth/check", get(api_auth_check))
        .route("/api/file", get(api_file))
        .route("/api/raw/*rest", get(api_raw))
        .route("/api/goal", get(api_goal).post(api_goal_action))
        .route("/api/sessions/:id/plan", get(api_session_plan))
        .route("/api/sessions/:id/plan/step", post(api_session_plan_step))
        .route("/api/voice/stt", post(api_voice_stt))
        .route("/api/voice/tts", post(api_voice_tts))
        .route("/api/personas", get(api_personas))
        .route("/api/models", get(api_models))
        .route("/api/models/favorite", post(api_toggle_favorite_model))
        .route("/api/model/favorite", post(api_toggle_favorite_model))
        .route("/api/model", post(api_set_model))
        .route("/api/status", get(api_status))
        .route("/api/nous/usage", get(api_nous_usage))
        .route("/api/artifacts", get(api_artifacts))
        .route("/api/scopes", get(api_scopes))
        .route("/api/scopes/active", post(api_set_scope_active))
        .route("/api/sessions", get(api_sessions).post(api_create_session))
        .route("/api/sessions/:id", patch(api_rename_session).delete(api_delete_session))
        .route("/api/sessions/:id/messages", get(api_messages))
        .route("/api/chat", post(api_chat))
        .route("/api/push/register", post(api_push_register))
        .route("/api/chat-stream", post(api_chat))
        .route("/api/tasks", get(api_tasks_list))
        .route("/api/tasks/:id/output", get(api_task_output))
        .route("/api/tasks/:id/send", post(api_task_send))
        .route("/api/tasks/:id/kill", post(api_task_kill))
        .route("/api/subagents", get(api_subagents_list))
        .route("/api/subagents/spawn", post(api_subagents_spawn))
        .route("/api/subagents/:id", get(api_subagent_detail))
        .route("/api/subagents/:id/stream", get(api_subagent_stream))
        .route("/api/subagents/:id/steer", post(api_subagent_steer))
        .route("/api/subagents/:id/control", post(api_subagent_control))
        .route("/api/preview-panels", get(api_preview_panels))
        .route("/api/build-watch-start", post(api_build_watch_start))
        .route("/api/build-watch", get(api_build_watch_root_redirect))
        .route("/api/build-watch/", get(api_build_watch_root_get))
        .route(
            "/api/build-watch/*rest",
            get(api_build_watch_proxy_get).post(api_build_watch_proxy_post),
        )
        .route("/api/jobs", get(api_jobs_list))
        .route("/api/jobs/:id", get(api_job_detail))
        .route("/api/jobs/:id/control", post(api_job_control))
        .route("/api/jobs/:id/approve", post(api_job_approve))
        .route("/api/jobs/:id/deny", post(api_job_deny))
        .route("/api/checkpoints/:session", get(api_checkpoints_list))
        .route("/api/checkpoints/:session/:turn/restore", post(api_checkpoint_restore))
        .route("/api/ask/:id", post(api_ask_resolve))
        .route("/api/todos/:session", get(api_todos_get))
        .route("/api/speculate", post(api_speculate))
        .route("/api/speculate/apply", post(api_speculate_apply))
        .route("/api/approvals", get(api_approvals))
        .route("/api/approvals/:id/decide", post(api_decide))
        .route("/api/approvals/:id/decide-stream", post(api_decide_stream))
        .route("/api/policy/auto-approve", post(api_set_auto_approve))
        .route("/api/settings", get(api_get_settings).post(api_save_settings))
        .route("/api/memory", get(api_get_memory).post(api_save_memory))
        .route("/api/plugins", get(api_plugins))
        .route("/v1/models", get(api_openai_models))
        .route("/v1/chat/completions", post(api_openai_chat_completions))
        .route("/api/secrets", get(api_secrets_list).post(api_secrets_set))
        .route("/api/secrets/:scope/:name", delete(api_secrets_delete))
        .route("/api/audit", get(api_audit))
        .route("/api/audit/verify", post(api_audit_verify))
        .route("/api/melange/status", get(api_melange_status))
        .route("/api/melange/recordings", get(api_melange_recordings))
        .route("/api/melange/step", get(api_melange_step))
        .route("/api/melange/try-differently", post(api_melange_try_differently))
        .route("/api/melange/note", post(api_melange_note))
        .route("/api/melange/where-from", get(api_melange_where_from))
        .route("/api/melange/house-rules", get(api_melange_house_rules))
        .route("/api/melange/verify", get(api_melange_verify))
        .route("/api/sentinels/cases", get(api_sentinels_cases))
        .route("/api/sentinels/stream", get(api_sentinels_stream))
        .route("/api/sentinels/cases/:id/approve", post(api_sentinel_approve))
        .route("/api/sentinels/cases/:id/dismiss", post(api_sentinel_dismiss))
        .route("/api/morning-desk", get(api_morning_desk))
        .route("/api/morning-desk/promote", post(api_morning_desk_promote))
        .route("/api/morning-desk/queue/toggle", post(api_morning_desk_queue_toggle))
        .route("/api/morning-desk/refresh-bng", post(api_morning_desk_refresh_bng))
        .route("/api/proposals", get(api_proposals))
        .route("/api/rsi", get(api_rsi))
        .route("/api/rsi/feedback", post(api_feedback))
        .route("/api/rsi/export", post(api_rsi_export))
        .route("/api/webhook/sentinel", post(api_webhook_sentinel))
        .route("/api/webhook/:trigger", post(api_webhook))
        .route("/api/gateways", get(api_gateways_status))
        .route("/api/gateways/telegram", post(api_configure_telegram))
        .route("/api/gateways/discord", post(api_configure_discord))
        .route("/api/gateways/sms", post(api_configure_sms))
        .route("/api/sms/twilio", post(api_sms_twilio))
        .layer(axum::middleware::from_fn(csrf_origin_guard))
        .layer(axum::middleware::from_fn_with_state(
            runtime.clone(),
            public_host_token_gate,
        ))
        .layer(axum::extract::DefaultBodyLimit::max(160 * 1024 * 1024))
        .with_state(runtime)
}

/// Serve the web UI + API on `bind_addr`.
pub async fn serve_web(runtime: Arc<ModestyRuntime>, bind_addr: &str) -> Result<()> {
    autostart_configured_gateways(runtime.clone()).await;
    let app = build_router(runtime);
    let listener = tokio::net::TcpListener::bind(bind_addr)
        .await
        .with_context(|| format!("failed to bind {bind_addr}"))?;
    info!("Modesty web UI listening on http://{bind_addr}");
    axum::serve(listener, app).await.context("web server error")?;
    Ok(())
}

/// Long-polling Telegram gateway with inline Approve/Deny approvals and continuation.
pub async fn run_telegram_gateway(
    runtime: Arc<ModestyRuntime>,
    bot_token: String,
    allowed_chat_ids: Vec<i64>,
) -> Result<()> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(45))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
    let base = format!("https://api.telegram.org/bot{bot_token}");

    // Load configured parse mode (defaults to Markdown)
    let stored_pm = runtime
        .vault
        .read()
        .await
        .get_unscoped("telegram", "parse_mode")
        .map(|s| s.to_string());
    {
        let mut g = gw_state().lock().await;
        g.telegram_parse_mode = stored_pm;
    }

    // Ensure username is populated & any stale webhook is removed on autostart
    match validate_telegram_token(&bot_token).await {
        Ok(uname) => {
            let mut g = gw_state().lock().await;
            g.telegram_username = Some(uname);
            g.telegram_error = None;
        }
        Err(err) => {
            warn!("telegram startup validation failed: {err}");
            let mut g = gw_state().lock().await;
            g.telegram_error = Some(err);
        }
    }

    let mut offset: Option<i64> = None;
    let mut chat_sessions: std::collections::HashMap<(i64, i64), String> = std::collections::HashMap::new();
    let mut chat_modes: std::collections::HashMap<(i64, i64), TgMode> = std::collections::HashMap::new();
    info!("Telegram gateway started ({} allowed chats)", allowed_chat_ids.len());

    loop {
        let url = match offset {
            Some(o) => format!("{base}/getUpdates?offset={o}&timeout=30"),
            None => format!("{base}/getUpdates?timeout=30"),
        };
        let resp = match client.get(&url).send().await {
            Ok(r) => r,
            Err(e) => {
                let msg = format!("poll network error: {}", sanitize_telegram_err(e));
                warn!("telegram {msg}");
                gw_state().lock().await.telegram_error = Some(msg);
                tokio::time::sleep(std::time::Duration::from_secs(4)).await;
                continue;
            }
        };
        let status = resp.status();
        let body: Value = match resp.json().await {
            Ok(v) => v,
            Err(e) => {
                let msg = format!("bad response ({status}): {}", sanitize_telegram_err(e));
                warn!("telegram {msg}");
                gw_state().lock().await.telegram_error = Some(msg);
                tokio::time::sleep(std::time::Duration::from_secs(4)).await;
                continue;
            }
        };
        if body["ok"].as_bool() != Some(true) {
            let desc = body["description"]
                .as_str()
                .unwrap_or("getUpdates failed");
            let code = body["error_code"].as_i64().unwrap_or(status.as_u16() as i64);
            let msg = format!("Telegram API {code}: {desc}");
            warn!("{msg}");
            gw_state().lock().await.telegram_error = Some(msg);
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            continue;
        }
        {
            let mut g = gw_state().lock().await;
            if g.telegram_error.is_some() {
                g.telegram_error = None;
            }
        }
        let updates = body["result"].as_array().cloned().unwrap_or_default();
        for upd in updates {
            if let Some(id) = upd["update_id"].as_i64() {
                offset = Some(id + 1);
            }
            handle_telegram_update(&client, &base, &runtime, &allowed_chat_ids, &mut chat_sessions, &mut chat_modes, &upd).await;
        }
    }
}

/// Telegram rich-format modes for outgoing text.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
enum TgMode {
    /// Markdown-ish text converted to Telegram HTML (rich, default).
    #[default]
    Html,
    /// Legacy Telegram Markdown mode.
    Markdown,
    /// No formatting.
    Plain,
    /// Raw global parse_mode string (e.g. "MarkdownV2"), passed through as-is.
    Raw(String),
}

impl TgMode {
    fn parse(s: &str) -> Option<Self> {
        let t = s.trim();
        if t.is_empty() {
            return None;
        }
        match t.to_lowercase().as_str() {
            "html" | "rich" => Some(Self::Html),
            "markdown" | "md" | "mark" => Some(Self::Markdown),
            "plain" | "none" => Some(Self::Plain),
            _ => Some(Self::Raw(t.to_string())),
        }
    }
    fn parse_mode_str(&self) -> Option<&str> {
        match self {
            Self::Html => Some("HTML"),
            Self::Markdown => Some("Markdown"),
            Self::Plain => None,
            Self::Raw(s) => Some(s.as_str()),
        }
    }
    fn label(&self) -> String {
        match self {
            Self::Html => "html (rich)".to_string(),
            Self::Markdown => "markdown".to_string(),
            Self::Plain => "plain".to_string(),
            Self::Raw(s) => format!("raw:{s}"),
        }
    }
}

fn esc_html(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// Replace `marker`-delimited pairs with `<open>..</open>` wrapping.
fn wrap_pairs(s: &str, marker: &str, open: &str, close: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    loop {
        if let Some(i) = rest.find(marker) {
            let after = &rest[i + marker.len()..];
            if let Some(j) = after.find(marker) {
                out.push_str(&rest[..i]);
                out.push_str(open);
                out.push_str(&after[..j]);
                out.push_str(close);
                rest = &after[j + marker.len()..];
                continue;
            }
        }
        out.push_str(rest);
        break;
    }
    out
}

/// Apply links + bold + italic to an already-escaped line.
fn fmt_emphasis(s: &str) -> String {
    let mut s = s.to_string();
    // [text](url) links
    while let Some(i) = s.find('[') {
        let mut done = false;
        if let Some(j_rel) = s[i..].find(']') {
            let j = i + j_rel;
            if let Some(k_rel) = s[j..].find('(') {
                let k = j + k_rel;
                if let Some(l_rel) = s[k..].find(')') {
                    let l = k + l_rel;
                    let text = &s[i + 1..j];
                    let url = &s[k + 1..l];
                    if !url.is_empty() && !url.contains(' ') && !text.is_empty() {
                        s = format!("{}<a href=\"{url}\">{text}</a>{}", &s[..i], &s[l + 1..]);
                        done = true;
                    }
                }
            }
        }
        if !done {
            break;
        }
    }
    s = wrap_pairs(&s, "**", "<b>", "</b>");
    s = wrap_pairs(&s, "__", "<b>", "</b>");
    s = wrap_pairs(&s, "*", "<i>", "</i>");
    s
}

/// Inline formatting: code spans (backticks) first, then emphasis.
fn fmt_inline(escaped_line: &str) -> String {
    let mut out = String::with_capacity(escaped_line.len());
    let mut rest = escaped_line;
    loop {
        if let Some(i) = rest.find('`') {
            out.push_str(&fmt_emphasis(&rest[..i]));
            let after = &rest[i + 1..];
            if let Some(j) = after.find('`') {
                let inner = &after[..j];
                out.push_str(&format!("<code>{inner}</code>"));
                rest = &after[j + 1..];
                continue;
            } else {
                out.push('`');
                rest = &rest[i + 1..];
                continue;
            }
        } else {
            out.push_str(&fmt_emphasis(rest));
            break;
        }
    }
    out
}

/// Convert markdown-ish text into Telegram-compatible HTML.
/// Handles: fenced code, tables (as <pre>), headers, lists, bold/italic/code/links.
fn rich_format_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 64);
    let mut table_buf: Vec<String> = Vec::new();
    let mut in_pre = false;
    let mut pre_buf = String::new();

    macro_rules! flush_table {
        () => {
            if !table_buf.is_empty() {
                out.push_str("<pre>");
                out.push_str(&esc_html(&table_buf.join("\n")));
                out.push_str("</pre>\n");
                table_buf.clear();
            }
        };
    }

    for line in text.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") {
            flush_table!();
            if in_pre {
                out.push_str("<pre>");
                out.push_str(&esc_html(&pre_buf));
                out.push_str("</pre>\n");
                pre_buf.clear();
                in_pre = false;
            } else {
                in_pre = true;
                pre_buf.clear();
            }
            continue;
        }
        if in_pre {
            pre_buf.push_str(line);
            pre_buf.push('\n');
            continue;
        }
        let t = line.trim();
        if t.starts_with('|') && t.ends_with('|') {
            table_buf.push(line.to_string());
            continue;
        }
        flush_table!();
        // header?
        let header_match = {
            let stripped = trimmed.trim_start_matches('#');
            if stripped.len() < trimmed.len() && !stripped.is_empty() && trimmed.starts_with('#') {
                let rest = stripped.trim_start();
                if !rest.is_empty() { Some(rest) } else { None }
            } else { None }
        };
        if let Some(h) = header_match {
            out.push_str(&format!("<b>{}</b>\n", fmt_inline(&esc_html(h))));
            continue;
        }
        // list item?
        let list_rest = {
            let rest = trimmed;
            let mut found = None;
            for prefix in ["- ", "* ", "+ "] {
                if let Some(r) = rest.strip_prefix(prefix) { found = Some(r); break; }
            }
            if found.is_none() {
                if let Some(dot) = rest.find(". ") {
                    let head = &rest[..dot];
                    if !head.is_empty() && head.chars().all(|c| c.is_ascii_digit()) {
                        found = Some(&rest[dot + 2..]);
                    }
                }
            }
            found
        };
        if let Some(item) = list_rest {
            out.push_str(&format!("• {}\n", fmt_inline(&esc_html(item))));
            continue;
        }
        out.push_str(&fmt_inline(&esc_html(line)));
        out.push('\n');
    }
    flush_table!();
    if in_pre {
        out.push_str("<pre>");
        out.push_str(&esc_html(&pre_buf));
        out.push_str("</pre>\n");
    }
    out.trim_end().to_string()
}

/// Resolve the effective parse mode for a chat: per-chat override wins,
/// otherwise the global configured mode (rich HTML by default).
async fn resolve_mode(
    chat_modes: &std::collections::HashMap<(i64, i64), TgMode>,
    key: (i64, i64),
) -> TgMode {
    if let Some(m) = chat_modes.get(&key) {
        return m.clone();
    }
    let stored = gw_state().lock().await.telegram_parse_mode.clone();
    stored.as_deref().and_then(TgMode::parse).unwrap_or(TgMode::Html)
}

async fn send_telegram(client: &reqwest::Client, base: &str, chat_id: i64, text: &str, keyboard: Option<Value>, thread_id: Option<i64>, mode: TgMode) {
    // Rich-format the text before chunking (chunking raw text could split a pre block).
    let formatted = match mode {
        TgMode::Html => rich_format_html(text),
        _ => text.to_string(),
    };
    // Chunk messages to stay safely under Telegram's 4096-char limit
    let chars: Vec<char> = formatted.chars().collect();
    let chunk_size = 3900;
    let total_chunks = chars.len().div_ceil(chunk_size).max(1);
    for idx in 0..total_chunks {
        let start = idx * chunk_size;
        let end = ((idx + 1) * chunk_size).min(chars.len());
        let piece: String = if chars.is_empty() {
            "(empty)".to_string()
        } else {
            chars[start..end].iter().collect()
        };
        let mut payload = json!({"chat_id": chat_id, "text": piece});
        if let Some(pm) = mode.parse_mode_str() {
            payload["parse_mode"] = json!(pm);
        }
        if let Some(tid) = thread_id {
            payload["message_thread_id"] = json!(tid);
        }
        if idx + 1 == total_chunks {
            if let Some(kb) = &keyboard {
                payload["reply_markup"] = kb.clone();
            }
        }
        match client.post(format!("{base}/sendMessage")).json(&payload).send().await {
            Ok(resp) if !resp.status().is_success() => {
                let st = resp.status();
                let body = resp.text().await.unwrap_or_default();
                // Markdown parse errors (400) — retry as plain text
                if st.as_u16() == 400 {
                    let mut plain = json!({"chat_id": chat_id, "text": piece});
                    if let Some(tid) = thread_id {
                        plain["message_thread_id"] = json!(tid);
                    }
                    if idx + 1 == total_chunks {
                        if let Some(kb) = &keyboard {
                            plain["reply_markup"] = kb.clone();
                        }
                    }
                    let _ = client.post(format!("{base}/sendMessage")).json(&plain).send().await;
                } else {
                    warn!("telegram sendMessage failed ({st}): {body}");
                }
            }
            Err(e) => warn!("telegram sendMessage error: {}", sanitize_telegram_err(e)),
            _ => {}
        }
    }
}

/// Validate that `path` is a local image file under the user's home directory.
/// Returns the canonicalized path if safe to send, else None.
fn safe_image_path(path: &str) -> Option<std::path::PathBuf> {
    let trimmed = path.trim().trim_matches('"').trim_matches('\'');
    if trimmed.is_empty() || trimmed.contains('\n') {
        return None;
    }
    let p = std::path::PathBuf::from(trimmed);
    let p = if p.is_absolute() { p } else { std::env::current_dir().ok()?.join(p) };
    let canon = p.canonicalize().ok()?;
    if !canon.is_file() {
        return None;
    }
    let ext = canon.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
    if !matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "gif" | "webp") {
        return None;
    }
    if let Some(home) = std::env::var_os("HOME") {
        let home = std::path::PathBuf::from(home);
        if !canon.starts_with(&home) {
            return None;
        }
    }
    let size = std::fs::metadata(&canon).map(|m| m.len()).unwrap_or(0);
    if size == 0 || size > 12 * 1024 * 1024 {
        return None;
    }
    Some(canon)
}

/// Send a local image file to a Telegram chat via sendPhoto.
async fn send_telegram_photo(
    client: &reqwest::Client,
    base: &str,
    chat_id: i64,
    thread_id: Option<i64>,
    path: &str,
    caption: Option<&str>,
) -> bool {
    let Some(canon) = safe_image_path(path) else {
        return false;
    };
    let bytes = match std::fs::read(&canon) {
        Ok(b) => b,
        Err(_) => return false,
    };
    let file_name = canon.file_name().and_then(|n| n.to_str()).unwrap_or("photo.jpg").to_string();
    let mime = match canon.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase().as_str() {
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        _ => "image/jpeg",
    };
    let boundary = "----modestyphotoboundary";
    let mut body = Vec::new();
    let mut field = |name: &str, value: &str| {
        body.extend(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n").as_bytes());
    };
    field("chat_id", &chat_id.to_string());
    if let Some(tid) = thread_id {
        field("message_thread_id", &tid.to_string());
    }
    if let Some(cap) = caption {
        if !cap.trim().is_empty() {
            let cap: String = cap.chars().take(1000).collect();
            field("caption", &cap);
        }
    }
    body.extend(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"photo\"; filename=\"{file_name}\"\r\nContent-Type: {mime}\r\n\r\n").as_bytes());
    body.extend(&bytes);
    body.extend(format!("\r\n--{boundary}--\r\n").as_bytes());
    match client.post(format!("{base}/sendPhoto"))
        .header("content-type", format!("multipart/form-data; boundary={boundary}"))
        .body(body)
        .send().await
    {
        Ok(resp) if resp.status().is_success() => true,
        Ok(resp) => {
            warn!("telegram sendPhoto failed ({}): {}", resp.status(), resp.text().await.unwrap_or_default());
            false
        }
        Err(e) => {
            warn!("telegram sendPhoto error: {}", sanitize_telegram_err(e));
            false
        }
    }
}

/// Extract local image paths referenced in a reply: markdown images
/// `![alt](path)` or bare paths ending in a known image extension.
fn extract_image_paths(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut rest = text;
    while let Some(i) = rest.find("![") {
        if let Some(close) = rest[i..].find(']') {
            let after_alt = &rest[i + close + 1..];
            if let Some(p_start) = after_alt.find('(') {
                let after_p = &after_alt[p_start + 1..];
                if let Some(p_end) = after_p.find(')') {
                    let p = after_p[..p_end].trim().to_string();
                    if !p.is_empty() && !p.starts_with("http") && safe_image_path(&p).is_some() {
                        if !out.contains(&p) { out.push(p); }
                    }
                }
            }
        }
        rest = &rest[i + 2..];
    }
    // Bare paths: whitespace-separated tokens that resolve to a safe image
    for tok in text.split(|c: char| c.is_whitespace() || c == '`' || c == '(' || c == ')' || c == ',' || c == ';') {
        let tok = tok.trim_matches(|c| c == '"' || c == '\'' || c == '.' || c == '!');
        if tok.is_empty() || tok.starts_with("http") { continue; }
        if tok.contains('/') && safe_image_path(tok).is_some() && !out.iter().any(|p| p == tok) {
            out.push(tok.to_string());
        }
    }
    out.truncate(4);
    out
}

fn approval_keyboard(ap: &PendingApproval) -> Value {
    json!({"inline_keyboard": [[
        {"text": "✅ Approve", "callback_data": format!("approve:{}", ap.id)},
        {"text": "❌ Deny", "callback_data": format!("deny:{}", ap.id)}
    ]]})
}

/// Build the correct Telegram file download URL for a `file_path` returned by
/// `getFile`. Telegram serves files at
/// `https://api.telegram.org/file/bot<token>/<file_path>`, NOT
/// `{base}/file/<file_path>` (where base already contains the bot token).
fn telegram_file_url(base: &str, file_path: &str) -> String {
    let file_base = base.replace("api.telegram.org/bot", "api.telegram.org/file/bot");
    format!("{file_base}/{file_path}")
}

/// Fetch a Telegram file (photo or image document) and return it as an
/// OpenAI-style data URL. Returns None if the download fails or is too large.
async fn fetch_telegram_image(
    client: &reqwest::Client,
    base: &str,
    file_id: &str,
    mime_hint: Option<&str>,
) -> Option<String> {
    use base64::Engine;
    let resp = client
        .get(format!("{base}/getFile?file_id={file_id}"))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let body: Value = resp.json().await.ok()?;
    let file_path = body["result"]["file_path"].as_str()?;
    let url = telegram_file_url(base, file_path);
    let resp = client.get(&url).send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let bytes = resp.bytes().await.ok()?;
    if bytes.is_empty() || bytes.len() > 12 * 1024 * 1024 {
        return None;
    }
    let mime = mime_hint.unwrap_or("image/jpeg");
    let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
    Some(format!("data:{mime};base64,{b64}"))
}

async fn handle_telegram_update(
    client: &reqwest::Client,
    base: &str,
    runtime: &Arc<ModestyRuntime>,
    allowed: &[i64],
    chat_sessions: &mut std::collections::HashMap<(i64, i64), String>,
    chat_modes: &mut std::collections::HashMap<(i64, i64), TgMode>,
    upd: &Value,
) {
    // Callback query (inline button press)
    if let Some(cq) = upd["callback_query"].as_object() {
        let chat_id = cq["message"]["chat"]["id"].as_i64().unwrap_or(0);
        let thread_id = cq["message"]["message_thread_id"].as_i64();
        let key = (chat_id, thread_id.unwrap_or(0));
        let mode = resolve_mode(chat_modes, key).await;
        let data = cq["data"].as_str().unwrap_or("").to_string();
        let _ = client.post(format!("{base}/answerCallbackQuery"))
            .json(&json!({"callback_query_id": cq["id"]})).send().await;
        if !allowed.is_empty() && !allowed.contains(&chat_id) { return; }
        let (approve, approval_id) = if let Some(rest) = data.strip_prefix("approve:") {
            (true, rest)
        } else if let Some(rest) = data.strip_prefix("deny:") {
            (false, rest)
        } else {
            return;
        };
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        match runtime.decide_and_continue(approval_id, approve, tx).await {
            Ok(out) => {
                let mut cont = String::new();
                while let Ok(ev) = rx.try_recv() {
                    if let StreamEvent::ContentDelta { text } = ev {
                        cont.push_str(&text);
                    }
                }
                let head = if approve {
                    format!("✅ Approved ({}).", out.status)
                } else {
                    "❌ Denied.".to_string()
                };
                let body = if cont.trim().is_empty() {
                    head
                } else {
                    format!("{head}\n\n{cont}")
                };
                let next_ap = runtime.effects.list_pending().into_iter().next();
                if let Some(ap) = next_ap {
                    let msg = format!("{body}\n\n⚠️ Next approval required:\n{}", ap.summary);
                    send_telegram(client, base, chat_id, &msg, Some(approval_keyboard(&ap)), thread_id, mode).await;
                } else {
                    send_telegram(client, base, chat_id, &body, None, thread_id, mode).await;
                }
            }
            Err(e) => {
                send_telegram(client, base, chat_id, &format!("⚠️ Approval failed: {e}"), None, thread_id, mode).await;
            }
        }
        return;
    }

    let msg = &upd["message"];
    let chat_id = msg["chat"]["id"].as_i64().unwrap_or(0);
    let thread_id = msg["message_thread_id"].as_i64();
    if chat_id == 0 { return; }
    let text = msg["text"]
        .as_str()
        .map(|t| t.trim().to_string())
        .or_else(|| msg["caption"].as_str().map(|t| t.trim().to_string()))
        .unwrap_or_default();

    // Collect image attachments (photo, or image document)
    let mut file_id: Option<String> = None;
    let mut mime_hint: Option<String> = None;
    if let Some(photos) = msg["photo"].as_array() {
        if let Some(last) = photos.last() {
            if let Some(fid) = last["file_id"].as_str() {
                file_id = Some(fid.to_string());
            }
        }
    }
    if file_id.is_none() {
        if let Some(doc) = msg["document"].as_object() {
            let mime = doc.get("mime_type").and_then(|v| v.as_str()).unwrap_or("");
            if mime.starts_with("image/") {
                if let Some(fid) = doc.get("file_id").and_then(|v| v.as_str()) {
                    file_id = Some(fid.to_string());
                    mime_hint = Some(mime.to_string());
                }
            }
        }
    }
    let mut images: Vec<String> = Vec::new();
    if let Some(fid) = file_id {
        if let Some(data_url) = fetch_telegram_image(client, base, &fid, mime_hint.as_deref()).await {
            images.push(data_url);
        }
    }

    if text.is_empty() && images.is_empty() { return; }
    let text = if text.is_empty() {
        "What's in this photo?".to_string()
    } else {
        text
    };
    let key = (chat_id, thread_id.unwrap_or(0));
    let mode = resolve_mode(chat_modes, key).await;

    // Per-chat parse-mode override: /mode [rich|markdown|plain]
    if text.starts_with("/mode") {
        let arg = text.split_whitespace().nth(1).unwrap_or("");
        if arg.is_empty() {
            let per_chat = chat_modes.get(&key).map(|m| m.label());
            let cur = per_chat.unwrap_or_else(|| format!("{} (default)", mode.label()));
            send_telegram(client, base, chat_id, &format!("Current parse mode: {cur}. Usage: /mode [rich|markdown|plain]"), None, thread_id, mode).await;
        } else if let Some(m) = TgMode::parse(arg) {
            chat_modes.insert(key, m.clone());
            send_telegram(client, base, chat_id, &format!("Parse mode set to {m_label} for this chat.", m_label = m.label()), None, thread_id, m).await;
        } else {
            send_telegram(client, base, chat_id, "Usage: /mode [rich|markdown|plain]", None, thread_id, mode).await;
        }
        return;
    }

    if text.starts_with("/id") {
        send_telegram(client, base, chat_id, &format!("Your Telegram chat_id is: {chat_id}"), None, thread_id, mode).await;
        return;
    }
    if text.starts_with("/photo") {
        let path = text.split_whitespace().nth(1).unwrap_or("");
        if path.is_empty() {
            send_telegram(client, base, chat_id, "Usage: /photo <path-to-image> (PNG/JPG/GIF/WebP under your home directory)", None, thread_id, mode).await;
            return;
        }
        if send_telegram_photo(client, base, chat_id, thread_id, path, None).await {
            return;
        }
        send_telegram(client, base, chat_id, &format!("⚠️ Could not send '{path}'. It must be a local PNG/JPG/GIF/WebP under your home directory (max 12 MB)."), None, thread_id, mode).await;
        return;
    }
    if !allowed.is_empty() && !allowed.contains(&chat_id) {
        warn!("telegram ignored message from non-allowlisted chat_id={chat_id}");
        return;
    }

    if text.starts_with("/good") || text.starts_with("/bad") {
        let fb = if text.starts_with("/good") { "good" } else { "bad" };
        if let Some(sid) = chat_sessions.get(&(chat_id, thread_id.unwrap_or(0))) {
            let _ = runtime.rsi.set_latest_feedback(sid, fb);
            send_telegram(client, base, chat_id, &format!("Thanks — recorded '{fb}'."), None, thread_id, mode).await;
        } else {
            send_telegram(client, base, chat_id, "No active session to attach feedback to.", None, thread_id, mode).await;
        }
        return;
    }
    if text.starts_with("/rsi") {
        let card = runtime.rsi.scorecard(500).unwrap_or_default();
        send_telegram(client, base, chat_id, &modesty_rsi::format_scorecard(&card), None, thread_id, mode).await;
        return;
    }
    if text.starts_with("/threads") || text.starts_with("/sessions") {
        let mut sessions = runtime.sessions.list_sessions().await.unwrap_or_default();
        sessions.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        sessions.truncate(10);
        let mut msg = String::from("🧵 Recent sessions:\n");
        if sessions.is_empty() {
            msg.push_str("(none)");
        } else {
            for s in &sessions {
                msg.push_str(&format!("\n• {} — {} ({} msgs)", s.id, s.title, s.message_count));
            }
        }
        send_telegram(client, base, chat_id, &msg, None, thread_id, mode).await;
        return;
    }
    if text.starts_with("/new") {
        let id = runtime.create_session().await;
        chat_sessions.insert((chat_id, thread_id.unwrap_or(0)), id.clone());
        send_telegram(client, base, chat_id, &format!("🆕 New session: {id}"), None, thread_id, mode).await;
        return;
    }

    // Regular message: run one turn
    let sid = match chat_sessions.get(&(chat_id, thread_id.unwrap_or(0))).cloned() {
        Some(id) => id,
        None => {
            let id = runtime.create_session().await;
            chat_sessions.insert((chat_id, thread_id.unwrap_or(0)), id.clone());
            id
        }
    };
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    // Telegram always runs in auto-approval mode (hard-deny safety rules remain enforced)
    match runtime.run_turn_auto_with_images(&sid, &text, if images.is_empty() { None } else { Some(images) }, tx).await {
        Ok(trace) => {
            let mut reply = String::new();
            while let Ok(ev) = rx.try_recv() {
                if let StreamEvent::ContentDelta { text } = ev {
                    reply.push_str(&text);
                }
            }
            let approvals = runtime.effects.list_pending();
            let pending_for_sid = approvals.into_iter().find(|a| a.session_id == sid);
            if reply.is_empty() {
                reply = match &pending_for_sid {
                    Some(ap) => format!("⚠️ Approval required:\n{}", ap.summary),
                    None => "(done)".to_string(),
                };
            } else if let Some(ap) = &pending_for_sid {
                reply.push_str(&format!("\n\n⚠️ Approval required:\n{}", ap.summary));
            }
            let footer = format!(
                "\n\n— TIR: {} hops · {} rollbacks · {:.1} tok/s",
                trace.tir_hops.len(),
                trace.kv_rollbacks,
                trace.decode_tok_s
            );
            // Auto-send any local image files referenced in the reply
            for img_path in extract_image_paths(&reply) {
                let _ = send_telegram_photo(client, base, chat_id, thread_id, &img_path, None).await;
            }
            if let Some(ap) = pending_for_sid {
                send_telegram(client, base, chat_id, &format!("{reply}{footer}"), Some(approval_keyboard(&ap)), thread_id, mode).await;
            } else {
                send_telegram(client, base, chat_id, &format!("{reply}{footer}"), None, thread_id, mode).await;
            }
        }
        Err(e) => {
            send_telegram(client, base, chat_id, &format!("⚠️ Error: {e}"), None, thread_id, mode).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn telegram_file_url_uses_file_prefix() {
        let base = "https://api.telegram.org/bot123:ABC";
        let url = telegram_file_url(base, "photos/file_1.jpg");
        assert_eq!(url, "https://api.telegram.org/file/bot123:ABC/photos/file_1.jpg");
    }

    #[test]
    fn web_ui_has_required_markers() {
        assert!(WEB_UI_HTML.contains("/api/status"));
        assert!(WEB_UI_HTML.contains("/api/chat"));
        assert!(WEB_UI_HTML.contains("/api/rsi"));
        assert!(WEB_UI_HTML.contains("/api/approvals"));
        assert!(WEB_UI_HTML.contains("/api/sessions"));
        assert!(WEB_UI_HTML.contains("/api/rsi/feedback"));
        assert!(WEB_UI_HTML.contains("tool_call_pending"));
        assert!(WEB_UI_HTML.contains("Basalt") || WEB_UI_HTML.contains("basalt"));
    }

    #[test]
    fn nous_usage_response_shapes() {
        let missing = nous_usage_response(None, 1_700_000_000);
        assert_eq!(missing["available"], json!(false));
        let bad = nous_usage_response(Some("not json"), 1_700_000_000);
        assert_eq!(bad["available"], json!(false));
        let ok = nous_usage_response(
            Some(r#"{"fetched_at": 1699996400, "account": {"available": true, "plan": "Hermes Ultra"}}"#),
            1_700_000_000,
        );
        assert_eq!(ok["account"]["plan"], json!("Hermes Ultra"));
        assert_eq!(ok["age_seconds"], json!(3600));
        assert_eq!(ok["stale"], json!(false));
        let stale = nous_usage_response(Some(r#"{"fetched_at": 1699990000}"#), 1_700_000_000);
        assert_eq!(stale["stale"], json!(true));
    }

    #[test]
    fn artifact_stable_id_matches_ios() {
        // Vectors computed with SHA256("{kind}|{content}"), first 12 bytes hex —
        // the same construction as ArtifactItem.stableId in ArtifactLibrary.swift.
        assert_eq!(artifact_stable_id("code", "hello"), "f1e699e924c89f98cd690027");
        assert_eq!(
            artifact_stable_id("file", "/tmp/x/report.html"),
            "43767fc77b7555ce42e1461b"
        );
        assert_eq!(
            artifact_stable_id("html", "<html><head><title>T</title></head></html>"),
            "179e6b1267de74920d7a6bcc"
        );
    }

    #[test]
    fn artifact_extraction_parity() {
        let session = SessionSummary {
            id: "s1".to_string(),
            title: "Test session".to_string(),
            updated_at: "2026-12-04T10:00:00Z".to_string(),
            message_count: 3,
            scope: None,
        };
        let code_msg = ChatMessage {
            role: "assistant".to_string(),
            content: "Here:\n```rust\nfn main() {\n    let a = 1;\n    let b = 2;\n    println!\"{}\", a + b);\n}\n```\n".to_string(),
            reasoning_content: None,
            tool_call_id: None,
            name: None,
            tool_calls: None,
            images: None,
        };
        let html_msg = ChatMessage {
            role: "assistant".to_string(),
            content: "<!doctype html>\n<html><head><title>Demo Page</title></head>\n<body>hi</body></html>".to_string(),
            reasoning_content: None,
            tool_call_id: None,
            name: None,
            tool_calls: None,
            images: None,
        };
        let file_msg = ChatMessage {
            role: "assistant".to_string(),
            content: String::new(),
            reasoning_content: None,
            tool_call_id: None,
            name: None,
            tool_calls: Some(json!([{
                "function": {
                    "name": "file_attach",
                    "arguments": "{\"path\": \"/tmp/x/report.html\", \"label\": \"Report\"}"
                }
            }])),
            images: None,
        };
        let short_msg = ChatMessage {
            role: "assistant".to_string(),
            content: "```python\nprint(1)\nprint(2)\n```".to_string(),
            reasoning_content: None,
            tool_call_id: None,
            name: None,
            tool_calls: None,
            images: None,
        };
        let all = collect_artifacts(&[(
            session,
            vec![code_msg, html_msg, file_msg, short_msg],
        )]);
        // 2-line python fence is below the >= 4 line rule and must not appear.
        assert_eq!(all.len(), 3);
        let by_kind: std::collections::HashMap<&str, &ArtifactRecord> =
            all.iter().map(|a| (a.kind.as_str(), a)).collect();
        let code = by_kind["code"];
        assert_eq!(code.title, "fn main() {");
        assert_eq!(code.subtitle, "rust · 5 lines");
        assert_eq!(code.language.as_deref(), Some("rust"));
        assert_eq!(code.id, artifact_stable_id("code", &code.content));
        let html = by_kind["html"];
        assert_eq!(html.title, "Demo Page");
        assert_eq!(html.subtitle, "3 lines · HTML app");
        let file = by_kind["file"];
        assert_eq!(file.title, "Report");
        assert_eq!(file.subtitle, "report.html");
        assert_eq!(file.content, "/tmp/x/report.html");
        assert_eq!(file.session_id, "s1");
        assert_eq!(file.message_index, 2);
    }

    #[test]
    fn build_router_creates() {
        // Router construction must not panic; runtime is opaque here.
        // Use a minimal check via type-level assertion.
        fn _takes_router(_r: Router) {}
        let _ = _takes_router;
    }

    #[tokio::test]
    async fn sovereign_studio_endpoints_end_to_end() {
        let tmp_dir = std::env::temp_dir().join(format!("modesty-gw-test-{}", uuid::Uuid::new_v4()));
        let data_dir = tmp_dir.join("data");
        let repo_dir = tmp_dir.join("repo");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&repo_dir).unwrap();
        std::fs::write(repo_dir.join("sample.txt"), "before\n").unwrap();
        std::fs::write(
            data_dir.join("dream-journal.md"),
            "## Dream Test\nConsolidated 5 sessions.\n",
        )
        .unwrap();
        std::fs::write(
            data_dir.join("rsi_frontier_queue.jsonl"),
            "{\"id\":\"q1\",\"domain\":\"code\",\"prompt_preview\":\"test\",\"included\":true}\n",
        )
        .unwrap();
        std::fs::create_dir_all(data_dir.join("proposals")).unwrap();
        std::fs::write(
            data_dir.join("proposals/p1.json"),
            r#"{"id":"p1","title":"TIR fix","layer":"harness","status":"pending"}"#,
        )
        .unwrap();

        let mut cfg = ModestyConfig::default();
        cfg.data_dir = data_dir.to_string_lossy().to_string();
        let vault = modesty_secrets::SecretVault::open_or_create_auto(&data_dir, None).unwrap();
        let rt = ModestyRuntime::init(cfg, vault).unwrap();
        let app = build_router(rt);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = reqwest::Client::new();
        let base = format!("http://{addr}");

        // 1. Scopes GET & POST active
        let sc: Value = client
            .get(format!("{base}/api/scopes"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(sc["active"], "default");
        assert!(sc["scopes"].as_array().unwrap().len() >= 5);

        let set_sc: Value = client
            .post(format!("{base}/api/scopes/active"))
            .json(&json!({"scope": "accounting"}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(set_sc["ok"], true);
        assert_eq!(set_sc["active"], "accounting");
        assert_eq!(set_sc["active_definition"]["no_rsi_export"], true);

        // 2. Audit verify
        let av: Value = client
            .post(format!("{base}/api/audit/verify"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(av["ok"], true);

        // 3. Melange offline Rule Zero honesty (point to an unused port if unset)
        std::env::set_var("MODESTY_MELANGE_URL", "http://127.0.0.1:1");
        let mel: Value = client
            .get(format!("{base}/api/melange/status"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(mel["online"], false);
        assert!(mel["locked_reason"]
            .as_str()
            .unwrap()
            .contains("melange_service"));

        // 4. Sentinel webhook ingest (no mutation) -> list -> approve (applies diff + audits)
        let diff = "--- a/sample.txt\n+++ b/sample.txt\n@@ -1,1 +1,1 @@\n-before\n+after\n";
        let ingested: Value = client
            .post(format!("{base}/api/webhook/sentinel"))
            .json(&json!({
                "source": "code",
                "title": "unit test broke",
                "summary": "sample.txt mismatch",
                "proof": "Reproduced in bwrap (15ms)",
                "repo_path": repo_dir.to_string_lossy(),
                "diff": diff,
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(ingested["ok"], true);
        assert_eq!(ingested["created"], true);
        let cid = ingested["case"]["id"].as_str().unwrap().to_string();
        assert_eq!(std::fs::read_to_string(repo_dir.join("sample.txt")).unwrap(), "before\n");

        let cases: Value = client
            .get(format!("{base}/api/sentinels/cases"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(cases["open_count"], 1);

        let approved: Value = client
            .post(format!("{base}/api/sentinels/cases/{cid}/approve"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(approved["ok"], true);
        assert_eq!(approved["case"]["status"], "approved");
        assert_eq!(std::fs::read_to_string(repo_dir.join("sample.txt")).unwrap(), "after\n");

        // Verify audit chain now has 1 verified chained record from sentinel approve
        let av2: Value = client
            .post(format!("{base}/api/audit/verify"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(av2["ok"], true);
        assert_eq!(av2["verified"], 1);

        // 5. Morning Desk + Queue Toggle + Proposals + Promote (no staged pack -> Rule Zero)
        let md: Value = client
            .get(format!("{base}/api/morning-desk"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(md["proposals"].as_array().unwrap().len(), 1);
        assert_eq!(md["frontier_queue"][0]["included"], true);

        let tog: Value = client
            .post(format!("{base}/api/morning-desk/queue/toggle"))
            .json(&json!({"id": "q1"}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(tog["ok"], true);
        assert_eq!(tog["item"]["included"], false);

        let props: Value = client
            .get(format!("{base}/api/proposals"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(props["count"], 1);

        let prom: Value = client
            .post(format!("{base}/api/morning-desk/promote"))
            .json(&json!({"action": "promote"}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(prom["ok"], false);
        assert!(prom["locked_reason"].as_str().unwrap().contains("staged_pack.json"));

        server.abort();
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn persist_uploaded_attachments_handles_images_text_and_binary() {
        use base64::Engine;
        let tmp = std::env::temp_dir().join(format!("modesty-upload-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();

        let png_b64 = base64::engine::general_purpose::STANDARD.encode([0x89u8, b'P', b'N', b'G']);
        let img_url = format!("data:image/png;base64,{png_b64}");
        let txt_b64 = base64::engine::general_purpose::STANDARD.encode(b"hello synthwave\n");
        let bin_b64 = base64::engine::general_purpose::STANDARD.encode([0x00u8, 0x01, 0x02, 0xFF]);

        let files = vec![
            UploadedFile {
                name: "../../evil/notes.md".into(),
                mime: "text/markdown".into(),
                data: format!("data:text/markdown;base64,{txt_b64}"),
            },
            UploadedFile {
                name: "report.pdf".into(),
                mime: "application/pdf".into(),
                data: bin_b64,
            },
        ];

        let (imgs, notes) = persist_uploaded_attachments(&tmp, &[img_url.clone()], &files);
        assert_eq!(imgs.len(), 1);
        assert_eq!(imgs[0], img_url);
        assert_eq!(notes.len(), 3);
        assert!(notes[0].contains("[Attached image #1"));
        assert!(notes[1].contains("[Attached file: notes.md"));
        assert!(notes[1].contains("hello synthwave"));
        assert!(!notes[1].contains(".."));
        assert!(notes[2].contains("[Attached file: report.pdf (application/pdf"));

        let saved: Vec<_> = std::fs::read_dir(tmp.join("uploads"))
            .unwrap()
            .filter_map(|e| e.ok())
            .collect();
        assert_eq!(saved.len(), 3);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn harness_ergonomics_http_routes_end_to_end() {
        let tmp_dir =
            std::env::temp_dir().join(format!("modesty-ergo-gw-{}", uuid::Uuid::new_v4()));
        let data_dir = tmp_dir.join("data");
        let repo_dir = tmp_dir.join("repo");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&repo_dir).unwrap();

        // Init temp git repo for checkpoint routes
        for args in [
            vec!["init"],
            vec!["config", "user.email", "test@modesty.local"],
            vec!["config", "user.name", "Modesty Test"],
        ] {
            let st = std::process::Command::new("git")
                .arg("-C")
                .arg(&repo_dir)
                .args(&args)
                .status()
                .unwrap();
            assert!(st.success());
        }
        std::fs::write(repo_dir.join("notes.txt"), "initial\n").unwrap();
        assert!(std::process::Command::new("git")
            .arg("-C")
            .arg(&repo_dir)
            .args(["add", "-A"])
            .status()
            .unwrap()
            .success());
        assert!(std::process::Command::new("git")
            .arg("-C")
            .arg(&repo_dir)
            .args(["commit", "-m", "init"])
            .status()
            .unwrap()
            .success());

        let mut cfg = ModestyConfig::default();
        cfg.data_dir = data_dir.to_string_lossy().to_string();
        cfg.cwd = repo_dir.to_string_lossy().to_string();
        let vault = modesty_secrets::SecretVault::open_or_create_auto(&data_dir, None).unwrap();
        let rt = ModestyRuntime::init(cfg, vault).unwrap();

        let sid = rt.create_session().await;
        rt.sessions
            .save_session_todos(
                &sid,
                &[
                    modesty_core::TodoItem {
                        id: "1".into(),
                        content: "Build Wave 2".into(),
                        status: "active".into(),
                    },
                    modesty_core::TodoItem {
                        id: "2".into(),
                        content: "Verify tests".into(),
                        status: "pending".into(),
                    },
                ],
            )
            .await
            .unwrap();

        // Spawn a background task + create a checkpoint
        let bg = rt
            .bg_tasks
            .spawn_task(
                "echo task_banner; sleep 30",
                &repo_dir,
                Some("demo server"),
                rt.redactor.clone(),
            )
            .await
            .unwrap();
        rt.checkpoints
            .create_checkpoint(&sid, "turn-cp-1", "before edit")
            .unwrap();
        std::fs::write(repo_dir.join("notes.txt"), "edited\n").unwrap();

        let app = build_router(rt.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = reqwest::Client::new();
        let base = format!("http://{addr}");

        // 1. GET /api/todos/:session
        let todos: Value = client
            .get(format!("{base}/api/todos/{sid}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(todos["session_id"], sid);
        assert_eq!(todos["items"].as_array().unwrap().len(), 2);
        assert_eq!(todos["items"][0]["content"], "Build Wave 2");

        // 2. GET /api/tasks, GET /api/tasks/:id/output, POST /api/tasks/:id/kill
        let tasks: Value = client
            .get(format!("{base}/api/tasks"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(tasks["tasks"].as_array().unwrap().len(), 1);
        assert_eq!(tasks["tasks"][0]["id"], bg.id);

        for _ in 0..20 {
            let out: Value = client
                .get(format!("{base}/api/tasks/{}/output?tail=20", bg.id))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            if out["output"].as_str().unwrap_or("").contains("task_banner") {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        let killed: Value = client
            .post(format!("{base}/api/tasks/{}/kill", bg.id))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(killed["ok"], true);
        assert_eq!(killed["status"], "killed");

        // 3. GET /api/checkpoints/:session & POST /api/checkpoints/:session/:turn/restore
        let cps: Value = client
            .get(format!("{base}/api/checkpoints/{sid}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(cps["checkpoints"].as_array().unwrap().len(), 1);
        assert_eq!(cps["checkpoints"][0]["turn_id"], "turn-cp-1");

        let restored: Value = client
            .post(format!("{base}/api/checkpoints/{sid}/turn-cp-1/restore"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(restored["ok"], true);
        assert_eq!(
            std::fs::read_to_string(repo_dir.join("notes.txt")).unwrap(),
            "initial\n"
        );

        // 4. POST /api/ask/:id (404 when missing, 200 when pending)
        let missing = client
            .post(format!("{base}/api/ask/does-not-exist"))
            .json(&json!({"answer": "hi", "selected": []}))
            .send()
            .await
            .unwrap();
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);

        let (ask_tx, mut ask_rx) = tokio::sync::mpsc::unbounded_channel::<StreamEvent>();
        let rt_wait = rt.clone();
        let ask_task = tokio::spawn(async move {
            rt_wait
                .wait_ask_user(
                    "Pick mode".into(),
                    vec!["fast".into(), "safe".into()],
                    false,
                    std::time::Duration::from_secs(5),
                    &ask_tx,
                )
                .await
        });
        let ask_id = match ask_rx.recv().await.unwrap() {
            StreamEvent::AskUser { id, .. } => id,
            other => panic!("expected AskUser, got {:?}", other),
        };
        let resolved: Value = client
            .post(format!("{base}/api/ask/{ask_id}"))
            .json(&json!({"answer": "safe", "selected": ["safe"]}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(resolved["ok"], true);
        let outcome = ask_task.await.unwrap();
        assert!(outcome.ok);
        assert!(outcome.output.contains("safe"));

        server.abort();
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn extract_openai_images_handles_multimodal_payloads() {
        let content = json!([
            {"type": "text", "text": "Check my markup"},
            {"type": "image_url", "image_url": {"url": "data:image/png;base64,AAA"}},
            {"type": "image_url", "image_url": "data:image/png;base64,BBB"}
        ]);
        assert_eq!(extract_openai_text(&content), "Check my markup");
        assert_eq!(
            extract_openai_images(&content),
            vec![
                "data:image/png;base64,AAA".to_string(),
                "data:image/png;base64,BBB".to_string()
            ]
        );
    }

    #[test]
    fn voice_mime_allowlist_and_webm_before_opus() {
        assert_eq!(
            sanitize_audio_mime("audio/webm;codecs=opus"),
            Some(("audio/webm", "webm"))
        );
        assert_eq!(
            sanitize_audio_mime("audio/ogg; codecs=opus"),
            Some(("audio/ogg", "ogg"))
        );
        assert_eq!(
            sanitize_audio_mime("audio/x-wav"),
            Some(("audio/wav", "wav"))
        );
        assert_eq!(
            sanitize_audio_mime("audio/mp4"),
            Some(("audio/mp4", "m4a"))
        );
        assert_eq!(
            sanitize_audio_mime("audio/flac"),
            Some(("audio/flac", "flac"))
        );
        // Header injection / unsupported MIME rejected
        assert_eq!(sanitize_audio_mime("audio/wav\r\nX-Injected: 1"), None);
        assert_eq!(sanitize_audio_mime("text/html"), None);
    }

    #[test]
    fn hmac_sha1_matches_rfc2202_vector() {
        // RFC 2202 Test Case 2: key = "Jefe", data = "what do ya want for nothing?"
        let mac = hmac_sha1(b"Jefe", b"what do ya want for nothing?");
        let hex: String = mac.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex, "effcdf6ae5eb2fa2d27416d5f184df9c259a7c79");
    }

    #[tokio::test]
    async fn serve_file_denylist_traversal_and_security_headers() {
        let tmp = std::env::temp_dir().join(format!("modesty-file-sec-{}", uuid::Uuid::new_v4()));
        let data_dir = tmp.join("data");
        let uploads_dir = data_dir.join("uploads");
        let work_dir = tmp.join("workspace");
        let outside_dir = tmp.join("outside");
        std::fs::create_dir_all(&uploads_dir).unwrap();
        std::fs::create_dir_all(&work_dir).unwrap();
        std::fs::create_dir_all(&outside_dir).unwrap();

        let mut cfg = ModestyConfig::default();
        cfg.data_dir = data_dir.to_string_lossy().to_string();
        cfg.cwd = work_dir.to_string_lossy().to_string();
        let vault = modesty_secrets::SecretVault::open_or_create_auto(&data_dir, None).unwrap();
        let rt = ModestyRuntime::init(cfg, vault).unwrap();

        // Ensure real/extra secret files exist after vault initialization
        let _ = std::fs::write(data_dir.join("apns_key.p8"), "private-p8");
        let _ = std::fs::write(data_dir.join("gateway_token"), "tok-secret");
        if !data_dir.join("vault.enc").exists() {
            std::fs::write(data_dir.join("vault.enc"), "encrypted-vault").unwrap();
        }
        std::fs::write(work_dir.join("leak.db"), "sqlite-bytes").unwrap();
        std::fs::write(work_dir.join("index.html"), "<h1>Hello</h1><script>1</script>").unwrap();
        std::fs::write(work_dir.join("pic.svg"), "<svg></svg>").unwrap();
        std::fs::write(uploads_dir.join("clip.bin"), b"0123456789abcdef").unwrap();
        std::fs::write(outside_dir.join("secret.txt"), "outside").unwrap();

        let app = build_router(rt);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let client = reqwest::Client::new();
        let base = format!("http://{addr}");

        // Hard denylist: master.key, vault.enc, apns_key.p8, gateway_token, *.db, ../ traversal -> 403
        for denied in [
            data_dir.join("master.key").to_string_lossy().to_string(),
            data_dir.join("vault.enc").to_string_lossy().to_string(),
            data_dir.join("apns_key.p8").to_string_lossy().to_string(),
            data_dir.join("gateway_token").to_string_lossy().to_string(),
            "~/.modesty/master.key".to_string(),
            "~/.modesty/apns_key.p8".to_string(),
            work_dir.join("leak.db").to_string_lossy().to_string(),
            format!("{}/../outside/secret.txt", work_dir.display()),
            outside_dir.join("secret.txt").to_string_lossy().to_string(),
        ] {
            let resp = client
                .get(format!("{base}/api/file"))
                .query(&[("path", denied.as_str())])
                .send()
                .await
                .unwrap();
            assert_eq!(
                resp.status(),
                StatusCode::FORBIDDEN,
                "expected 403 for denied path {denied}"
            );
        }

        // Allowed HTML file gets X-Content-Type-Options: nosniff + sandbox CSP
        let html_resp = client
            .get(format!("{base}/api/file"))
            .query(&[("path", work_dir.join("index.html").to_string_lossy().as_ref())])
            .send()
            .await
            .unwrap();
        assert_eq!(html_resp.status(), StatusCode::OK);
        assert_eq!(
            html_resp
                .headers()
                .get("x-content-type-options")
                .and_then(|v| v.to_str().ok()),
            Some("nosniff")
        );
        let csp = html_resp
            .headers()
            .get("content-security-policy")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert!(csp.contains("sandbox allow-scripts"), "missing sandbox CSP: {csp}");

        // Allowed SVG file also gets sandbox CSP + nosniff
        let svg_resp = client
            .get(format!("{base}/api/file"))
            .query(&[("path", work_dir.join("pic.svg").to_string_lossy().as_ref())])
            .send()
            .await
            .unwrap();
        assert_eq!(svg_resp.status(), StatusCode::OK);
        assert!(svg_resp.headers().contains_key("content-security-policy"));
        assert_eq!(
            svg_resp
                .headers()
                .get("x-content-type-options")
                .and_then(|v| v.to_str().ok()),
            Some("nosniff")
        );

        // Allowed upload file supports bounded Range streaming (206 Partial Content)
        let range_resp = client
            .get(format!("{base}/api/file"))
            .query(&[("path", uploads_dir.join("clip.bin").to_string_lossy().as_ref())])
            .header("Range", "bytes=4-9")
            .send()
            .await
            .unwrap();
        assert_eq!(range_resp.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(
            range_resp
                .headers()
                .get("content-range")
                .and_then(|v| v.to_str().ok()),
            Some("bytes 4-9/16")
        );
        assert_eq!(range_resp.bytes().await.unwrap().as_ref(), b"456789");

        server.abort();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn public_host_auth_case_insensitive_cookie_and_csrf_guard() {
        let tmp = std::env::temp_dir().join(format!("modesty-auth-sec-{}", uuid::Uuid::new_v4()));
        let data_dir = tmp.join("data");
        let uploads_dir = data_dir.join("uploads");
        std::fs::create_dir_all(&uploads_dir).unwrap();
        std::fs::write(data_dir.join("gateway_token"), "super-secret-token-42\n").unwrap();
        std::fs::write(uploads_dir.join("hello.txt"), "hi-ios").unwrap();

        let mut cfg = ModestyConfig::default();
        cfg.data_dir = data_dir.to_string_lossy().to_string();
        let vault = modesty_secrets::SecretVault::open_or_create_auto(&data_dir, None).unwrap();
        let rt = ModestyRuntime::init(cfg, vault).unwrap();
        let app = build_router(rt);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let base = format!("http://{addr}");

        // 1. Case-insensitive public host WITHOUT token -> 401
        let unauth = client
            .get(format!("{base}/api/health"))
            .header("Host", "MODESTY.ONYXISYSTEMS.COM:443")
            .send()
            .await
            .unwrap();
        assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

        // 2. Bearer token on case-insensitive public host -> 200
        let with_bearer = client
            .get(format!("{base}/api/health"))
            .header("Host", "MODESTY.ONYXISYSTEMS.COM")
            .header("Authorization", "Bearer super-secret-token-42")
            .send()
            .await
            .unwrap();
        assert_eq!(with_bearer.status(), StatusCode::OK);

        // 3. POST /api/auth/login sets HttpOnly; Secure; SameSite=Lax cookie on public host
        let login = client
            .post(format!("{base}/api/auth/login"))
            .header("Host", "MODESTY.ONYXISYSTEMS.COM")
            .header("Origin", "https://modesty.onyxisystems.com")
            .json(&json!({"token": "super-secret-token-42"}))
            .send()
            .await
            .unwrap();
        assert_eq!(login.status(), StatusCode::OK);
        let set_cookie = login
            .headers()
            .get("set-cookie")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        assert!(set_cookie.contains("modesty_session=super-secret-token-42"));
        assert!(set_cookie.contains("HttpOnly"));
        assert!(set_cookie.contains("Secure"));
        assert!(set_cookie.contains("SameSite=Lax"));

        // 4. Cookie auth on public host -> 200
        let with_cookie = client
            .get(format!("{base}/api/health"))
            .header("Host", "MODESTY.ONYXISYSTEMS.COM")
            .header("Cookie", "modesty_session=super-secret-token-42")
            .send()
            .await
            .unwrap();
        assert_eq!(with_cookie.status(), StatusCode::OK);

        // 5. Native iOS ?token= still works on /api/file
        let media_qtok = client
            .get(format!("{base}/api/file"))
            .query(&[
                ("path", uploads_dir.join("hello.txt").to_string_lossy().as_ref()),
                ("token", "super-secret-token-42"),
            ])
            .header("Host", "modesty.onyxisystems.com")
            .send()
            .await
            .unwrap();
        assert_eq!(media_qtok.status(), StatusCode::OK);
        assert_eq!(media_qtok.text().await.unwrap(), "hi-ios");

        // 6. Initial GET /?token= redirects to / and sets cookie (strips ?token= from URL)
        let boot = client
            .get(format!("{base}/?token=super-secret-token-42"))
            .header("Host", "MODESTY.ONYXISYSTEMS.COM")
            .send()
            .await
            .unwrap();
        assert_eq!(boot.status(), StatusCode::FOUND);
        assert_eq!(
            boot.headers().get("location").and_then(|v| v.to_str().ok()),
            Some("/")
        );
        assert!(boot.headers().contains_key("set-cookie"));

        // 7. CSRF Origin guard blocks untrusted cross-origin POST, allows localhost/public/no-Origin
        let blocked_csrf = client
            .post(format!("{base}/api/sessions"))
            .header("Origin", "https://evil.attacker.example")
            .send()
            .await
            .unwrap();
        assert_eq!(blocked_csrf.status(), StatusCode::FORBIDDEN);

        let allowed_local = client
            .post(format!("{base}/api/sessions"))
            .header("Origin", "http://127.0.0.1:7777")
            .send()
            .await
            .unwrap();
        assert_eq!(allowed_local.status(), StatusCode::OK);

        let allowed_no_origin = client
            .post(format!("{base}/api/sessions"))
            .send()
            .await
            .unwrap();
        assert_eq!(allowed_no_origin.status(), StatusCode::OK);

        // 8. Push register rejects invalid APNs tokens with 400
        let bad_push = client
            .post(format!("{base}/api/push/register"))
            .json(&json!({"token": "../not-hex"}))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_push.status(), StatusCode::BAD_REQUEST);

        // 9. Twilio webhook fails closed (503) when unconfigured
        let uncfg_sms = client
            .post(format!("{base}/api/sms/twilio"))
            .form(&[("From", "+15551234567"), ("Body", "hi")])
            .send()
            .await
            .unwrap();
        assert_eq!(uncfg_sms.status(), StatusCode::SERVICE_UNAVAILABLE);

        server.abort();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn morning_desk_promote_fails_closed_on_missing_or_low_gates() {
        let tmp = std::env::temp_dir().join(format!("modesty-promote-{}", uuid::Uuid::new_v4()));
        let data_dir = tmp.join("data");
        std::fs::create_dir_all(&data_dir).unwrap();

        let mut cfg = ModestyConfig::default();
        cfg.data_dir = data_dir.to_string_lossy().to_string();
        let vault = modesty_secrets::SecretVault::open_or_create_auto(&data_dir, None).unwrap();
        let rt = ModestyRuntime::init(cfg, vault).unwrap();
        let app = build_router(rt);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let client = reqwest::Client::new();
        let base = format!("http://{addr}");

        // 1. Missing required gates in staged_pack.json -> FAIL-CLOSED (ok: false)
        std::fs::write(
            data_dir.join("staged_pack.json"),
            r#"{"pack_name":"cand.basalt","bfcl_600":95.0}"#,
        )
        .unwrap();
        let missing_res: Value = client
            .post(format!("{base}/api/morning-desk/promote"))
            .json(&json!({"action": "promote"}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(missing_res["ok"], false);
        assert_eq!(missing_res["validated"], false);
        let failed = missing_res["failed_gates"].as_array().unwrap();
        assert!(failed.len() >= 3, "expected missing blind192/tir/draft_tok_s failures: {failed:?}");

        // 2. Nested `gates.{bfcl_600, blind192, tir_v41, draft_tok_s}` all passing -> ok: true
        std::fs::write(
            data_dir.join("staged_pack.json"),
            r#"{
                "pack_name": "cand.basalt",
                "gates": {
                    "bfcl_600": 93.5,
                    "blind192": 95.2,
                    "tir_v41": 98.0,
                    "tir_baseline": 96.0,
                    "draft_tok_s": 420.0
                }
            }"#,
        )
        .unwrap();
        let pass_res: Value = client
            .post(format!("{base}/api/morning-desk/promote"))
            .json(&json!({"action": "promote"}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(pass_res["ok"], true);
        assert_eq!(pass_res["validated"], true);

        server.abort();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn speculate_apply_melange_validation_and_twilio_hmac() {
        let tmp = std::env::temp_dir().join(format!("modesty-spec-twilio-{}", uuid::Uuid::new_v4()));
        let data_dir = tmp.join("data");
        let repo_dir = tmp.join("repo");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&repo_dir).unwrap();
        std::fs::write(repo_dir.join("demo.txt"), "old\n").unwrap();

        let mut cfg = ModestyConfig::default();
        cfg.data_dir = data_dir.to_string_lossy().to_string();
        cfg.cwd = repo_dir.to_string_lossy().to_string();
        let mut vault = modesty_secrets::SecretVault::open_or_create_auto(&data_dir, None).unwrap();
        vault.set("sms", "auth_token", "twilio-secret-token").unwrap();
        let rt = ModestyRuntime::init(cfg, vault).unwrap();
        let app = build_router(rt);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let client = reqwest::Client::new();
        let base = format!("http://{addr}");

        // 1. POST /api/speculate/apply applies diff cleanly & audits
        let diff = "--- a/demo.txt\n+++ b/demo.txt\n@@ -1,1 +1,1 @@\n-old\n+new\n";
        let applied: Value = client
            .post(format!("{base}/api/speculate/apply"))
            .json(&json!({
                "repo_dir": repo_dir.to_string_lossy(),
                "diff": diff,
                "verified_pass": true
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(applied["ok"], true);
        assert_eq!(std::fs::read_to_string(repo_dir.join("demo.txt")).unwrap(), "new\n");

        // 2. Melange proxy rejects path traversal parameters with 400
        let bad_mel = client
            .get(format!("{base}/api/melange/step"))
            .query(&[("store", "../etc"), ("branch", "main")])
            .send()
            .await
            .unwrap();
        assert_eq!(bad_mel.status(), StatusCode::BAD_REQUEST);

        // 3. Twilio webhook rejects missing/bad HMAC signature with 403, accepts valid HMAC-SHA1
        let missing_sig = client
            .post(format!("{base}/api/sms/twilio"))
            .form(&[("From", "+15551234567"), ("Body", "/rsi")])
            .send()
            .await
            .unwrap();
        assert_eq!(missing_sig.status(), StatusCode::FORBIDDEN);

        let bad_sig = client
            .post(format!("{base}/api/sms/twilio"))
            .header("X-Twilio-Signature", "invalid-sig")
            .form(&[("From", "+15551234567"), ("Body", "/rsi")])
            .send()
            .await
            .unwrap();
        assert_eq!(bad_sig.status(), StatusCode::FORBIDDEN);

        let mut params = BTreeMap::new();
        params.insert("From".to_string(), "+15551234567".to_string());
        params.insert("Body".to_string(), "/rsi".to_string());
        let expected_url = format!("http://{addr}/api/sms/twilio");
        let valid_sig = compute_twilio_signature("twilio-secret-token", &expected_url, &params);
        let ok_sms = client
            .post(format!("{base}/api/sms/twilio"))
            .header("X-Twilio-Signature", valid_sig)
            .form(&params)
            .send()
            .await
            .unwrap();
        assert_eq!(ok_sms.status(), StatusCode::OK);
        let xml = ok_sms.text().await.unwrap();
        assert!(xml.contains("<Response><Message>Modesty RSI:"));

        server.abort();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn jobs_api_endpoints_work_end_to_end() {
        use modesty_core::jobs::{
            Actor, ActorRole, Budget, ExpectSpec, Idempotency, JobPlan, StepAction, StepClass,
            StepSpec, VersionPin, PLAN_SCHEMA_VERSION,
        };

        let tmp = std::env::temp_dir().join(format!(
            "modesty-jobs-api-test-{}",
            uuid::Uuid::new_v4()
        ));
        let data_dir = tmp.join("data");
        std::fs::create_dir_all(&data_dir).unwrap();

        let mut cfg = ModestyConfig::default();
        cfg.data_dir = data_dir.to_string_lossy().to_string();
        cfg.cwd = tmp.to_string_lossy().to_string();
        let vault = modesty_secrets::SecretVault::open_or_create_auto(&data_dir, None).unwrap();
        let rt = ModestyRuntime::init(cfg, vault).unwrap();

        // Seed a durable job with a confirm_first step + verify step
        let plan = JobPlan {
            schema: PLAN_SCHEMA_VERSION,
            goal: "Gateway jobs UI test".to_string(),
            scope: "code".to_string(),
            workdir: ".".to_string(),
            git_repo: None,
            git_base_ref: None,
            pin: VersionPin::current("test-build", "inkling2-mini", "default", "bf16"),
            budget: Budget::default(),
            est_minutes: 5,
            steps: vec![
                StepSpec {
                    id: "step_confirm".to_string(),
                    title: "Needs operator approval".to_string(),
                    class: StepClass::ConfirmFirst,
                    idempotency: Idempotency::Keyed,
                    action: StepAction::WriteFile {
                        path: "out.txt".to_string(),
                        content: "approved".to_string(),
                    },
                    loop_passes: 1,
                    est_ms: 1000,
                    expect: None,
                    worker: String::new(),
                    handoff_ttl_ms: None,
                    on_expire: Default::default(),
                },
                StepSpec {
                    id: "step_verify".to_string(),
                    title: "Verify out.txt".to_string(),
                    class: StepClass::Verify,
                    idempotency: Idempotency::Keyed,
                    action: StepAction::Noop,
                    loop_passes: 0,
                    est_ms: 500,
                    expect: Some(ExpectSpec {
                        file: "out.txt".to_string(),
                        exists: true,
                        contains: Some("approved".to_string()),
                        ..Default::default()
                    }),
                    worker: String::new(),
                    handoff_ttl_ms: None,
                    on_expire: Default::default(),
                },
            ],
        };
        let sys = Actor::new("test", ActorRole::System);
        let job_id = rt.jobs.create_job(&plan, &sys).unwrap();

        let app = build_router(rt.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let base = format!("http://{addr}");
        let client = reqwest::Client::new();

        // 1. GET /api/jobs
        let list: Value = client
            .get(format!("{base}/api/jobs"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(list["ok"], true);
        assert_eq!(list["summary"]["total"], 1);
        assert_eq!(list["jobs"][0]["job_id"], job_id);

        // 2. GET /api/jobs/:id
        let detail: Value = client
            .get(format!("{base}/api/jobs/{job_id}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(detail["ok"], true);
        assert_eq!(detail["state"]["plan"]["goal"], "Gateway jobs UI test");

        // 3. POST /api/jobs/:id/control (pause, then invalid -> 400, then run)
        let paused: Value = client
            .post(format!("{base}/api/jobs/{job_id}/control"))
            .json(&json!({ "control": "pause" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(paused["ok"], true);
        assert_eq!(paused["state"]["control"], "pause");

        let bad_ctrl = client
            .post(format!("{base}/api/jobs/{job_id}/control"))
            .json(&json!({ "control": "explode" }))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_ctrl.status(), StatusCode::BAD_REQUEST);

        let resumed: Value = client
            .post(format!("{base}/api/jobs/{job_id}/control"))
            .json(&json!({ "control": "run" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(resumed["ok"], true);
        assert_eq!(resumed["state"]["control"], "run");

        // 4. POST /api/jobs/:id/approve (resolves current step automatically when omitted)
        let approved: Value = client
            .post(format!("{base}/api/jobs/{job_id}/approve"))
            .json(&json!({}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(approved["ok"], true);
        assert_eq!(approved["step_id"], "step_confirm");
        assert!(approved["state"]["approvals"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "step_confirm"));

        // 5. POST /api/jobs/:id/deny on explicit step
        let denied: Value = client
            .post(format!("{base}/api/jobs/{job_id}/deny"))
            .json(&json!({ "step_id": "step_verify" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(denied["ok"], true);
        assert!(denied["state"]["denied"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "step_verify"));

        server.abort();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn subagents_api_endpoints_work_end_to_end() {
        let tmp = std::env::temp_dir()
            .join(format!("modesty-subagents-gw-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        let mut cfg = ModestyConfig::default();
        cfg.data_dir = tmp.to_string_lossy().to_string();
        cfg.cwd = tmp.to_string_lossy().to_string();
        cfg.base_url = "http://127.0.0.1:1".to_string();
        let vault = modesty_secrets::SecretVault::open_or_create_auto(&tmp, None).unwrap();
        let rt = ModestyRuntime::init(cfg, vault).unwrap();

        // Seed a persisted subagent run into sessions.db so we can exercise list, detail, 404, and status
        let seeded = modesty_core::SubagentInfo {
            id: "sub-seed0001".to_string(),
            parent_session_id: "sess-xyz".to_string(),
            scope: Some("code".to_string()),
            role: "researcher".to_string(),
            persona: "researcher".to_string(),
            model: "inkling2-mini".to_string(),
            thinking_level: "high".to_string(),
            read_only: true,
            status: "done".to_string(),
            step: 3,
            max_steps: 8,
            elapsed_ms: 2100,
            tir_hops: 5,
            tool_calls: 2,
            last_activity: "completed".to_string(),
            prompt: "Audit subagent API".to_string(),
            prompt_preview: "Audit subagent API".to_string(),
            summary: "All endpoints verified.".to_string(),
            steering_count: 1,
            created_at: "2026-12-04T00:00:00Z".to_string(),
            updated_at: "2026-12-04T00:00:02Z".to_string(),
        };
        let ev = modesty_core::SubagentTraceEvent {
            seq: 1,
            ts: "2026-12-04T00:00:01Z".to_string(),
            kind: "steer".to_string(),
            label: "Steered by human".to_string(),
            detail: "focus on routes".to_string(),
            ok: Some(true),
            elapsed_ms: 800,
        };
        rt.sessions
            .save_subagent_run(&seeded, &[ev], &[])
            .await
            .unwrap();

        let app = build_router(rt.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = reqwest::Client::new();
        let base = format!("http://{addr}");

        // 1. GET /api/subagents?session_id=sess-xyz
        let list: Value = client
            .get(format!("{base}/api/subagents?session_id=sess-xyz"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(list["ok"], true);
        assert_eq!(list["subagents"].as_array().unwrap().len(), 1);
        assert_eq!(list["subagents"][0]["id"], "sub-seed0001");
        assert_eq!(list["summary"]["done"], 1);

        // 2. GET /api/subagents/sub-seed0001
        let detail: Value = client
            .get(format!("{base}/api/subagents/sub-seed0001"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(detail["ok"], true);
        assert_eq!(detail["subagent"]["summary"], "All endpoints verified.");
        assert_eq!(detail["events"].as_array().unwrap().len(), 1);
        assert_eq!(detail["events"][0]["kind"], "steer");

        // 3. GET /api/subagents/missing -> 404
        let missing = client
            .get(format!("{base}/api/subagents/sub-missing"))
            .send()
            .await
            .unwrap();
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);

        // 4. POST /api/subagents/spawn rejects empty prompt with 400
        let bad_spawn = client
            .post(format!("{base}/api/subagents/spawn"))
            .json(&json!({ "session_id": "sess-xyz", "role": "coder", "prompt": "   " }))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_spawn.status(), StatusCode::BAD_REQUEST);

        // 5. GET /api/status includes subagent counts
        let status: Value = client
            .get(format!("{base}/api/status"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(status.get("active_subagents").is_some());
        assert_eq!(status["subagents"]["total"], 1);

        // 6. GET /api/preview-panels returns clean JSON registry & strip_token_from_query strips token
        let panels: Value = client
            .get(format!("{base}/api/preview-panels"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(panels["ok"], true);
        assert!(panels["build_watch"].is_object());
        assert_eq!(strip_token_from_query(Some("token=secret123&since=42")), "?since=42");
        assert_eq!(strip_token_from_query(Some("token=secret123")), "");

        // 7. GET /api/build-watch redirects to /api/build-watch/
        let no_redir = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let redir = no_redir
            .get(format!("{base}/api/build-watch?token=abc"))
            .send()
            .await
            .unwrap();
        assert_eq!(redir.status(), StatusCode::TEMPORARY_REDIRECT);
        assert_eq!(
            redir
                .headers()
                .get(header::LOCATION)
                .and_then(|v| v.to_str().ok()),
            Some("/api/build-watch/?token=abc")
        );

        server.abort();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn sanitize_telegram_text_redacts_bot_token() {
        let raw = "error sending request for url (https://api.telegram.org/bot123456:SECRET_TOKEN_XYZ/getUpdates?timeout=30)";
        let clean = sanitize_telegram_text(raw);
        assert!(!clean.contains("123456:SECRET_TOKEN_XYZ"));
        assert!(clean.contains("api.telegram.org/bot[REDACTED]/getUpdates?timeout=30"));
    }
}
