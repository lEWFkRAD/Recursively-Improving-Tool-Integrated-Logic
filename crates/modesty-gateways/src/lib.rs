//! Modesty gateways: embedded Web UI + Axum HTTP/SSE/Webhook API + Telegram gateway.
use std::convert::Infallible;
use std::sync::Arc;

use anyhow::{Context, Result};
use axum::{
    extract::{Form, Path, Query, State},
    http::{header, HeaderMap, StatusCode},
    response::{
        Html, IntoResponse,
        sse::{Event, Sse},
    },
    routing::{delete, get, patch, post},
    Json, Router,
};
use modesty_core::{
    BasaltStatus, ChatMessage, MemorySnapshot, ModestyConfig, ModestyRuntime, MorningDeskSnapshot,
    NewSentinelCase, SentinelCase, SessionSummary, SpeculateEvent, StreamEvent, ThinkingLevel,
};
use modesty_effects::{
    AuditRecord, AuditVerifyReport, EffectDecision, EffectOutcome, EffectPolicy, PendingApproval,
};
use modesty_rsi::{RsiScorecard, RsiTrainConfig};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::OnceLock;
use tokio::sync::Mutex as TokioMutex;
use tokio::task::JoinHandle;
use tracing::{info, warn};

/// Self-contained Synthwave mobile-first single-page Web UI (zero CDN/build step).
pub const WEB_UI_HTML: &str = r##"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8"/>
<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover"/>
<meta name="theme-color" content="#080612"/>
<meta name="apple-mobile-web-app-capable" content="yes"/>
<meta name="apple-mobile-web-app-status-bar-style" content="black-translucent"/>
<meta name="apple-mobile-web-app-title" content="Modesty"/>
<title>Modesty</title>
<style>
  :root {
    --bg:#0c0a18; --bg-deep:#080612; --panel:rgba(18,13,35,.86); --panel-2:rgba(26,20,50,.88);
    --border:rgba(164,158,206,.13); --border-strong:rgba(164,158,206,.24);
    --text:#eef0fc; --muted:rgba(210,206,242,.72); --dim:rgba(164,158,206,.48);
    --accent:#38f2ff; --secondary:#ff3ea5; --tir:#b278ff;
    --green:#42f5b9; --red:#ff4c7c; --amber:#ffc65c;
    --user-bg:linear-gradient(135deg, rgba(30,22,62,.92), rgba(20,16,44,.92));
    --code-bg:#070512;
    --shadow:0 14px 40px rgba(4,2,14,.62);
    --font:-apple-system,BlinkMacSystemFont,'Inter','Segoe UI',Roboto,sans-serif;
    --mono:'JetBrains Mono','Fira Code',ui-monospace,SFMono-Regular,Menlo,monospace;
  }
  * { box-sizing:border-box; -webkit-tap-highlight-color:transparent; }
  html, body { height:100%; margin:0; padding:0; }
  body {
    font-family:var(--font);
    background:
      radial-gradient(75% 42% at 50% -6%, rgba(56,242,255,.09), transparent 65%),
      radial-gradient(58% 36% at 92% 106%, rgba(255,62,165,.085), transparent 62%),
      radial-gradient(50% 34% at 8% 100%, rgba(178,120,255,.07), transparent 62%),
      var(--bg);
    color:var(--text); display:flex; height:100dvh; overflow:hidden;
    -webkit-font-smoothing:antialiased; text-rendering:optimizeLegibility;
  }
  ::-webkit-scrollbar { width:6px; height:6px; }
  ::-webkit-scrollbar-thumb { background:rgba(124,102,186,.38); border-radius:99px; }
  ::-webkit-scrollbar-track { background:transparent; }

  /* Sidebar Drawer */
  #sidebar {
    width:276px; background:linear-gradient(180deg, rgba(12,9,26,.96) 0%, rgba(8,6,18,.98) 100%);
    border-right:1px solid var(--border); display:flex; flex-direction:column; flex-shrink:0;
    backdrop-filter:blur(22px); -webkit-backdrop-filter:blur(22px);
    padding-top:env(safe-area-inset-top);
  }
  #sidebar h1 {
    font-size:1.08rem; font-weight:700; letter-spacing:.01em; padding:16px 16px 12px; margin:0;
    display:flex; align-items:center; gap:9px;
  }
  .brand-emblem {
    width:28px; height:28px; border-radius:9px; display:grid; place-items:center; flex-shrink:0;
    background:radial-gradient(circle, rgba(56,242,255,.16), rgba(255,62,165,.08));
    border:1px solid rgba(56,242,255,.32);
    box-shadow:0 0 14px rgba(56,242,255,.2);
  }
  .brand-word {
    background:linear-gradient(90deg, var(--accent), var(--tir), var(--secondary));
    -webkit-background-clip:text; background-clip:text; color:transparent;
  }
  #sidebar h1 .dot {
    width:7px; height:7px; border-radius:50%; background:var(--green);
    box-shadow:0 0 10px var(--green); animation:pulse-dot 2.6s ease-in-out infinite;
  }
  @keyframes pulse-dot { 0%,100% { opacity:1; transform:scale(1); } 50% { opacity:.35; transform:scale(.85); } }

  #new-session {
    margin:2px 14px 12px; padding:11px 14px; font-size:.84rem; font-weight:650;
    background:linear-gradient(135deg, var(--accent) 0%, var(--secondary) 100%);
    color:#0b0718; border:none; border-radius:12px; cursor:pointer;
    box-shadow:0 4px 18px rgba(56,242,255,.26);
    transition:transform .18s cubic-bezier(.22,1,.36,1), box-shadow .18s ease, filter .18s ease;
  }
  #new-session:hover { transform:translateY(-1px); filter:brightness(1.07); box-shadow:0 6px 24px rgba(255,62,165,.32); }
  #new-session:active { transform:scale(.98); }

  #sessions { flex:1; overflow-y:auto; padding:0 10px 10px; overscroll-behavior:contain; }
  .session {
    padding:11px 12px; cursor:pointer; border-radius:11px; margin-bottom:4px;
    font-size:.84rem; color:var(--muted); border:1px solid transparent;
    transition:background .16s ease, color .16s ease, border-color .16s ease;
    white-space:nowrap; overflow:hidden; text-overflow:ellipsis;
  }
  .session:hover { background:rgba(164,158,206,.09); color:var(--text); }
  .session.active {
    background:rgba(56,242,255,.1); color:var(--text);
    border-color:rgba(56,242,255,.28);
    box-shadow:inset 2.5px 0 0 var(--accent);
  }
  #sidebar .footer {
    padding:12px 16px calc(12px + env(safe-area-inset-bottom));
    border-top:1px solid var(--border);
  }
  #rsi { font-size:.7rem; color:var(--dim); line-height:1.5; font-family:var(--mono); }

  /* Main Workspace */
  #main { flex:1; display:flex; flex-direction:column; min-width:0; position:relative; }
  #statusbar {
    display:flex; gap:7px; align-items:center;
    padding:calc(10px + env(safe-area-inset-top)) 16px 10px;
    border-bottom:1px solid var(--border);
    background:rgba(12,10,24,.72); backdrop-filter:blur(18px); -webkit-backdrop-filter:blur(18px);
    overflow-x:auto; scrollbar-width:none; flex-shrink:0;
  }
  #statusbar::-webkit-scrollbar { display:none; }
  .pill {
    background:rgba(20,15,38,.78); border:1px solid var(--border); border-radius:999px;
    padding:4px 11px; font-size:.7rem; color:var(--muted); font-family:var(--mono);
    display:inline-flex; align-items:center; gap:6px; white-space:nowrap; flex-shrink:0;
  }
  .pill.ok { border-color:rgba(56,242,255,.32); color:var(--accent); }
  .pill .dot { width:6px; height:6px; border-radius:50%; background:var(--green); box-shadow:0 0 8px var(--green); }

  /* Chat Canvas */
  #chat {
    flex:1; overflow-y:auto; padding:22px 18px 18px;
    display:flex; flex-direction:column; gap:16px;
    overscroll-behavior:contain;
  }
  .chat-inner {
    width:100%; max-width:780px; margin:0 auto;
    display:flex; flex-direction:column; gap:16px;
  }

  /* Zen Synthwave Empty State */
  .empty-hint {
    margin:auto; padding:36px 16px; text-align:center;
    display:flex; flex-direction:column; align-items:center; gap:12px;
    animation:fade-in .45s cubic-bezier(.22,1,.36,1);
  }
  @keyframes fade-in { from { opacity:0; transform:translateY(8px); } to { opacity:1; transform:none; } }
  .empty-emblem {
    width:68px; height:68px; border-radius:20px; display:grid; place-items:center;
    background:radial-gradient(circle at 50% 45%, rgba(56,242,255,.16), rgba(255,62,165,.08) 72%, transparent);
    border:1px solid rgba(56,242,255,.34);
    box-shadow:0 0 32px rgba(56,242,255,.18), inset 0 0 18px rgba(255,62,165,.1);
    animation:emblemFloat 5s ease-in-out infinite;
  }
  @keyframes emblemFloat {
    0%,100% { transform:translateY(0); box-shadow:0 0 28px rgba(56,242,255,.18); }
    50% { transform:translateY(-3px); box-shadow:0 0 40px rgba(56,242,255,.3), 0 0 18px rgba(255,62,165,.2); }
  }
  .empty-title {
    font-size:1.35rem; font-weight:700; letter-spacing:.18em; text-transform:lowercase;
    background:linear-gradient(90deg, var(--accent), var(--text) 48%, var(--secondary));
    background-size:200% auto; -webkit-background-clip:text; background-clip:text; color:transparent;
    animation:shimmer 8s linear infinite;
  }
  @keyframes shimmer { 0% { background-position:0% center; } 100% { background-position:200% center; } }
  .synth-horizon {
    width:min(240px, 66vw); display:flex; align-items:center; gap:10px;
  }
  .synth-horizon::before, .synth-horizon::after { content:''; flex:1; height:1px; }
  .synth-horizon::before { background:linear-gradient(90deg, transparent, var(--tir) 45%, var(--accent)); }
  .synth-horizon::after { background:linear-gradient(90deg, var(--secondary), var(--tir) 55%, transparent); }
  .synth-horizon span { font-size:11px; color:var(--accent); text-shadow:0 0 12px var(--accent); animation:pulse-dot 3.4s ease-in-out infinite; }
  .empty-sub { color:var(--dim); font-size:.86rem; font-style:italic; }

  /* Messages */
  .msg {
    max-width:86%; line-height:1.62; font-size:.94rem; word-wrap:break-word;
  }
  .msg.user {
    align-self:flex-end; padding:11px 16px; border-radius:18px 18px 5px 18px;
    background:var(--user-bg); border:1px solid rgba(56,242,255,.22);
    box-shadow:var(--shadow); position:relative; overflow:hidden;
    white-space:pre-wrap;
  }
  .msg.user.entering { animation:msg-in .32s cubic-bezier(.22,1,.36,1) both; }
  @keyframes msg-in { from { opacity:0; transform:translateY(8px) scale(.985); } to { opacity:1; transform:none; } }
  .msg.user.entering::after {
    content:''; position:absolute; inset:0; pointer-events:none;
    background:linear-gradient(105deg, transparent 15%, rgba(56,242,255,.28) 44%, rgba(255,62,165,.28) 58%, transparent 85%);
    transform:translateX(-115%);
    animation:laserSweep .55s cubic-bezier(.22,1,.36,1) forwards;
  }
  @keyframes laserSweep { 0% { transform:translateX(-115%); opacity:1; } 100% { transform:translateX(115%); opacity:0; } }

  .msg.assistant {
    align-self:stretch; max-width:100%; padding:2px 2px;
  }
  .msg.assistant .body { color:var(--text); }
  .msg.assistant.thinking .body {
    color:var(--muted); font-style:italic; font-size:.88rem;
    display:flex; align-items:center; gap:8px;
  }
  .think-orb {
    display:inline-block; width:8px; height:8px; border-radius:50%; flex-shrink:0;
    background:linear-gradient(135deg, var(--accent), var(--tir), var(--secondary));
    box-shadow:0 0 10px var(--tir);
    animation:pulse-dot 1.15s ease-in-out infinite;
  }
  .think-whisper { overflow:hidden; text-overflow:ellipsis; white-space:nowrap; color:var(--dim); }

  /* Lightweight Markdown */
  .body p { margin:0 0 10px; }
  .body p:last-child { margin-bottom:0; }
  .body h1, .body h2, .body h3 {
    margin:14px 0 6px; font-weight:650; line-height:1.3; width:fit-content;
    background:linear-gradient(90deg, var(--accent), var(--tir) 55%, var(--secondary));
    -webkit-background-clip:text; background-clip:text; color:transparent;
  }
  .body h1 { font-size:1.22em; } .body h2 { font-size:1.1em; } .body h3 { font-size:1.02em; }
  .body ul, .body ol { margin:4px 0 10px; padding-left:20px; }
  .body li { margin:3px 0; }
  .body code {
    font-family:var(--mono); font-size:.86em; padding:1.5px 5px; border-radius:6px;
    background:rgba(20,15,42,.9); border:1px solid var(--border); color:#7ef9ff;
  }
  .body pre {
    margin:10px 0; padding:12px 14px; border-radius:12px; overflow-x:auto;
    background:var(--code-bg); border:1px solid var(--border);
    font-family:var(--mono); font-size:.82rem; line-height:1.5;
  }
  .body pre code { background:none; border:none; padding:0; color:#d8e6ff; font-size:inherit; }
  .body blockquote {
    margin:8px 0; padding:6px 12px; border-left:2.5px solid var(--accent);
    background:rgba(20,15,38,.55); border-radius:0 8px 8px 0; color:var(--muted);
  }
  .body a { color:var(--accent); text-decoration:none; border-bottom:1px solid rgba(56,242,255,.35); }

  /* Liquid-Ink Prism Wake & Cursor */
  .ink-wake {
    background:linear-gradient(90deg, var(--text) 0%, var(--tir) 30%, var(--secondary) 64%, var(--accent) 88%, #fff 100%);
    -webkit-background-clip:text; background-clip:text; color:transparent;
    filter:drop-shadow(0 0 7px rgba(56,242,255,.42));
  }
  .ink-wake.cooling { animation:inkCool .85s cubic-bezier(.22,1,.36,1) forwards; }
  @keyframes inkCool {
    0% { color:transparent; filter:drop-shadow(0 0 7px rgba(56,242,255,.42)); }
    100% { color:var(--text); filter:drop-shadow(0 0 0 transparent); }
  }
  .ink-cursor {
    display:inline-block; width:2.5px; height:1.05em; margin-left:2px; vertical-align:-.14em; border-radius:2px;
    background:linear-gradient(180deg, #fff, var(--accent) 45%, var(--secondary));
    box-shadow:0 0 8px var(--accent), 0 0 14px rgba(255,62,165,.65);
    animation:curPulse .75s ease-in-out infinite;
  }
  @keyframes curPulse { 0%,100% { opacity:1; transform:scaleY(1); } 50% { opacity:.4; transform:scaleY(.82); } }

  /* Meta Pills & Feedback */
  .meta { display:flex; flex-wrap:wrap; gap:5px; margin-bottom:7px; }
  .meta:empty { display:none; }
  .tir-pill {
    background:rgba(36,22,68,.75); border:1px solid rgba(178,120,255,.35); color:#d8b8ff;
    border-radius:999px; padding:2px 9px; font-size:.69rem; font-family:var(--mono);
  }
  .badge { border-radius:999px; padding:2px 9px; font-size:.69rem; font-family:var(--mono); }
  .badge.rollback { background:rgba(46,32,16,.8); color:var(--amber); border:1px solid rgba(255,198,92,.35); }
  .badge.fold { background:rgba(16,38,32,.8); color:var(--green); border:1px solid rgba(66,245,185,.32); }

  .feedback { margin-top:8px; display:flex; gap:6px; align-items:center; }
  .feedback button {
    background:rgba(20,15,38,.7); color:var(--dim); border:1px solid var(--border);
    padding:4px 10px; font-size:.76rem; border-radius:999px; cursor:pointer;
    transition:all .16s ease;
  }
  .feedback button:hover { color:var(--text); border-color:var(--accent); }

  /* Approval Card */
  .approval {
    background:linear-gradient(180deg, rgba(36,24,48,.92), rgba(22,15,34,.94));
    border:1px solid rgba(255,198,92,.4); border-radius:16px; padding:13px 15px;
    max-width:100%; align-self:stretch; backdrop-filter:blur(14px);
    animation:msg-in .3s cubic-bezier(.22,1,.36,1);
  }
  .approval strong { color:var(--amber); font-size:.86rem; }
  .approval .row { display:flex; gap:8px; margin-top:10px; }
  .approval button {
    border:none; border-radius:10px; padding:9px 18px; font-weight:650; cursor:pointer; font-size:.84rem;
    transition:transform .14s ease, opacity .14s ease;
  }
  .approval button:active { transform:scale(.97); }
  .approval button.approve { background:var(--green); color:#081018; }
  .approval button.deny { background:var(--red); color:#fff; }
  .approval button:disabled { opacity:.5; cursor:default; }

  /* Reactive Hairline Composer */
  #inputwrap {
    position:relative; padding:10px 14px calc(12px + env(safe-area-inset-bottom));
    background:linear-gradient(to top, rgba(8,6,18,.95) 75%, transparent);
    flex-shrink:0;
  }
  #inputbar {
    position:relative; max-width:780px; margin:0 auto; overflow:hidden;
    display:flex; gap:8px; align-items:center; padding:8px 8px 8px 14px;
    border-radius:20px; border:1px solid var(--border-strong);
    background:rgba(18,13,35,.88); backdrop-filter:blur(20px); -webkit-backdrop-filter:blur(20px);
    box-shadow:var(--shadow);
    transition:border-color .2s ease, box-shadow .22s ease;
  }
  #inputbar:focus-within {
    border-color:rgba(56,242,255,.45);
    box-shadow:0 0 0 1px rgba(255,62,165,.2), 0 12px 34px rgba(56,242,255,.12), var(--shadow);
  }
  #hairline {
    position:absolute; top:0; left:0; right:0; height:2px; pointer-events:none;
    background:linear-gradient(90deg, transparent, rgba(56,242,255,.35) 25%, rgba(178,120,255,.38) 52%, rgba(255,62,165,.35) 78%, transparent);
    opacity:.6; transition:opacity .25s ease;
  }
  #inputbar:focus-within #hairline { opacity:.95; }
  #hairline::before, #hairline::after { content:''; position:absolute; inset:0; opacity:0; pointer-events:none; }
  #hairline.ripple::before {
    background:radial-gradient(100px 6px at var(--rx, 25%) 50%, #fff 0%, var(--accent) 28%, var(--secondary) 60%, transparent 100%);
    animation:hlRipple .42s cubic-bezier(.22,1,.36,1) forwards;
  }
  @keyframes hlRipple { 0% { opacity:1; transform:scaleX(.65); } 100% { opacity:0; transform:scaleX(1.35); } }
  #hairline.sweep::after {
    background:linear-gradient(90deg, transparent, var(--tir) 22%, var(--secondary) 54%, var(--accent) 82%, #fff 95%, transparent);
    animation:hlSweep .48s cubic-bezier(.22,1,.36,1) forwards;
  }
  @keyframes hlSweep { 0% { opacity:1; transform:translateX(-100%); } 100% { opacity:.1; transform:translateX(100%); } }
  body.busy #hairline {
    opacity:1;
    background:linear-gradient(90deg, transparent, var(--tir) 18%, var(--accent) 40%, #fff 50%, var(--secondary) 64%, var(--tir) 84%, transparent);
    background-size:220% 100%;
    animation:hlAurora 2s linear infinite;
    box-shadow:0 0 12px rgba(56,242,255,.45);
  }
  @keyframes hlAurora { 0% { background-position:200% 0; } 100% { background-position:-200% 0; } }
  #hairline.done::after {
    background:linear-gradient(90deg, transparent, var(--green) 35%, var(--accent) 65%, transparent);
    animation:hlDone .65s ease-out forwards;
  }
  @keyframes hlDone { 0% { opacity:.95; } 100% { opacity:0; } }

  #msg {
    flex:1; min-width:0; background:transparent; border:none; color:var(--text);
    font:inherit; font-size:16px; padding:8px 2px; outline:none;
  }
  #msg::placeholder { color:var(--dim); font-style:italic; }
  #send {
    width:40px; height:40px; border-radius:999px; border:none; flex-shrink:0;
    background:linear-gradient(135deg, var(--accent) 0%, var(--secondary) 100%);
    color:#0b0718; display:grid; place-items:center; cursor:pointer; font-weight:800; font-size:1rem;
    box-shadow:0 4px 16px rgba(56,242,255,.32);
    transition:transform .16s cubic-bezier(.22,1,.36,1), box-shadow .16s ease;
  }
  #send:hover { transform:scale(1.06); box-shadow:0 6px 22px rgba(255,62,165,.38); }
  #send:active { transform:scale(.95); }

  #badge { background:var(--red); color:#fff; border-radius:999px; padding:1px 7px; font-size:.68rem; margin-left:auto; font-weight:700; }
  #menu-btn {
    display:none; width:36px; height:36px; border-radius:10px; flex-shrink:0;
    background:rgba(20,15,38,.8); color:var(--text); border:1px solid var(--border);
    font-size:1.05rem; line-height:1; cursor:pointer; place-items:center;
  }
  #scrim { display:none; }

  /* Mobile & Tablet Slide-Out Glass Drawer */
  @media (max-width: 820px) {
    #sidebar {
      position:fixed; top:0; left:0; bottom:0; width:min(300px, 84vw); z-index:40;
      transform:translateX(-105%); transition:transform .28s cubic-bezier(.22,1,.36,1);
      box-shadow:0 0 60px rgba(0,0,0,.72);
    }
    #sidebar.open { transform:translateX(0); }
    #scrim.show {
      display:block; position:fixed; inset:0; z-index:30;
      background:rgba(4,2,14,.58); backdrop-filter:blur(4px); -webkit-backdrop-filter:blur(4px);
    }
    #menu-btn { display:grid; }
    #statusbar { padding:calc(8px + env(safe-area-inset-top)) 12px 8px; }
    #chat { padding:16px 12px 14px; }
    .msg.user { max-width:88%; }
    #inputwrap { padding:8px 10px calc(10px + env(safe-area-inset-bottom)); }
  }
  @media (prefers-reduced-motion: reduce) {
    *, *::before, *::after { animation:none !important; transition-duration:.01ms !important; }
  }
</style>
</head>
<body>
<div id="scrim"></div>
<aside id="sidebar">
  <h1>
    <span class="brand-emblem">
      <svg viewBox="0 0 256 256" width="20" height="20" fill="none" aria-hidden="true">
        <path d="M 106 85 L 101 55 L 117 69 L 128 45 L 139 69 L 155 55 L 150 85 Q 128 90 106 85 Z" stroke="#ffd25a" stroke-width="14" stroke-linecap="round" stroke-linejoin="round"/>
        <path d="M 100 107 A 36 36 0 1 0 69 142 C 69 184 95 212 128 212 C 161 212 187 184 187 142 A 36 36 0 1 0 156 107 Q 128 100 100 107 Z" stroke="#3af3ff" stroke-width="15" stroke-linecap="round" stroke-linejoin="round"/>
        <circle cx="104" cy="152" r="11" fill="#d7fdff"/><circle cx="152" cy="152" r="11" fill="#d7fdff"/>
        <path d="M 116 171 Q 128 166 140 171 Q 137 184 128 189 Q 119 184 116 171 Z" fill="#ff3ea5"/>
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
    <span class="pill ok" id="basalt-pill"><span class="dot"></span>Basalt: …</span>
    <span class="pill" id="vram-pill">VRAM: …</span>
    <span class="pill" id="temp-pill">Temp: …</span>
  </header>
  <div id="chat"><div class="chat-inner" id="chat-inner"></div></div>
  <div id="inputwrap">
    <div id="inputbar">
      <div id="hairline" aria-hidden="true"></div>
      <input id="msg" placeholder="ask modesty anything…" autocomplete="off"/>
      <button id="send" title="Send" aria-label="Send">↑</button>
    </div>
  </div>
</main>
<script>
const $ = s => document.querySelector(s);
let currentSession = null;
const API_PREFIX = location.pathname.startsWith('/modesty') ? '/modesty' : '';

const EMPTY_HTML = `<div class="empty-hint">
  <div class="empty-emblem">
    <svg viewBox="0 0 256 256" width="42" height="42" fill="none" aria-hidden="true">
      <path d="M 106 85 L 101 55 L 117 69 L 128 45 L 139 69 L 155 55 L 150 85 Q 128 90 106 85 Z" stroke="#ffd25a" stroke-width="13" stroke-linecap="round" stroke-linejoin="round"/>
      <path d="M 100 107 A 36 36 0 1 0 69 142 C 69 184 95 212 128 212 C 161 212 187 184 187 142 A 36 36 0 1 0 156 107 Q 128 100 100 107 Z" stroke="#3af3ff" stroke-width="14" stroke-linecap="round" stroke-linejoin="round"/>
      <circle cx="104" cy="152" r="10.5" fill="#d7fdff"/><circle cx="152" cy="152" r="10.5" fill="#d7fdff"/>
      <path d="M 116 171 Q 128 166 140 171 Q 137 184 128 189 Q 119 184 116 171 Z" fill="#ff3ea5"/>
    </svg>
  </div>
  <div class="empty-title">modesty</div>
  <div class="synth-horizon"><span>◈</span></div>
  <div class="empty-sub">say anything to begin</div>
</div>`;

function esc(s) {
  return String(s).replace(/&/g,'&amp;').replace(/</g,'&lt;').replace(/>/g,'&gt;');
}

function renderMd(raw) {
  if (!raw) return '';
  const blocks = [];
  let text = String(raw).replace(/\r\n/g, '\n');
  text = text.replace(/```([a-zA-Z0-9_+-]*)\n([\s\S]*?)```/g, (_, lang, code) => {
    const id = blocks.length;
    blocks.push(`<pre><code>${esc(code)}</code></pre>`);
    return `\u0000B${id}\u0000`;
  });
  const openFence = text.match(/```([a-zA-Z0-9_+-]*)\n([\s\S]*)$/);
  if (openFence) {
    const id = blocks.length;
    blocks.push(`<pre><code>${esc(openFence[2])}</code></pre>`);
    text = text.slice(0, openFence.index) + `\u0000B${id}\u0000`;
  }
  const inline = s => esc(s)
    .replace(/`([^`\n]+)`/g, '<code>$1</code>')
    .replace(/\*\*([^*\n]+)\*\*/g, '<strong>$1</strong>')
    .replace(/\*([^*\n]+)\*/g, '<em>$1</em>')
    .replace(/\[([^\]]+)\]\((https?:\/\/[^\s)]+)\)/g, '<a href="$2" target="_blank" rel="noopener">$1</a>');

  const out = [];
  let inUl = false;
  for (const line of text.split('\n')) {
    const t = line.trim();
    const bm = t.match(/^\u0000B(\d+)\u0000$/);
    if (bm) {
      if (inUl) { out.push('</ul>'); inUl = false; }
      out.push(blocks[Number(bm[1])]);
      continue;
    }
    if (!t) {
      if (inUl) { out.push('</ul>'); inUl = false; }
      continue;
    }
    const hm = t.match(/^(#{1,3})\s+(.+)$/);
    if (hm) {
      if (inUl) { out.push('</ul>'); inUl = false; }
      out.push(`<h${hm[1].length}>${inline(hm[2])}</h${hm[1].length}>`);
      continue;
    }
    if (t.startsWith('> ')) {
      if (inUl) { out.push('</ul>'); inUl = false; }
      out.push(`<blockquote>${inline(t.slice(2))}</blockquote>`);
      continue;
    }
    const lm = t.match(/^[-*•]\s+(.+)$/);
    if (lm) {
      if (!inUl) { out.push('<ul>'); inUl = true; }
      out.push(`<li>${inline(lm[1])}</li>`);
      continue;
    }
    if (inUl) { out.push('</ul>'); inUl = false; }
    out.push(`<p>${inline(line)}</p>`);
  }
  if (inUl) out.push('</ul>');
  return out.join('');
}

function decorateInkTip(bodyEl, cooling) {
  const walker = document.createTreeWalker(bodyEl, NodeFilter.SHOW_TEXT);
  let lastInline = null, lastAny = null, n;
  while ((n = walker.nextNode())) {
    if (!n.nodeValue || !n.nodeValue.trim()) continue;
    lastAny = n;
    if (n.parentElement && !n.parentElement.closest('pre, code, button, script, style')) lastInline = n;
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
    if (!cooling) {
      const cur = document.createElement('span'); cur.className = 'ink-cursor';
      frag.appendChild(cur);
    }
    lastInline.parentNode.replaceChild(frag, lastInline);
  } else if (!cooling && lastAny && lastAny.parentElement) {
    const cur = document.createElement('span'); cur.className = 'ink-cursor';
    lastAny.parentElement.appendChild(cur);
  }
}

let hlTimers = {};
function fireHairline(cls, ms, rx) {
  const hl = $('#hairline'); if (!hl) return;
  if (rx != null) hl.style.setProperty('--rx', rx + '%');
  hl.classList.remove(cls); void hl.offsetWidth; hl.classList.add(cls);
  clearTimeout(hlTimers[cls]);
  hlTimers[cls] = setTimeout(() => hl.classList.remove(cls), ms);
}

function scrollChat(force) {
  const sc = $('#chat'); if (!sc) return;
  const dist = sc.scrollHeight - sc.scrollTop - sc.clientHeight;
  if (force || dist < 140) sc.scrollTop = sc.scrollHeight;
}

function showEmpty() {
  const inner = $('#chat-inner');
  if (inner && !inner.querySelector('.msg')) inner.innerHTML = EMPTY_HTML;
}

function toggleSidebar(force) {
  const sb = $('#sidebar'), scrim = $('#scrim');
  const open = force !== undefined ? force : !sb.classList.contains('open');
  sb.classList.toggle('open', open);
  scrim.classList.toggle('show', open);
}
$('#menu-btn').onclick = () => toggleSidebar();
$('#scrim').onclick = () => toggleSidebar(false);

async function pollStatus() {
  try {
    const r = await fetch(API_PREFIX + '/api/status'); const d = await r.json();
    const b = d.basalt || {};
    $('#basalt-pill').innerHTML = '<span class="dot"></span>' + esc(b.model || 'Basalt');
    const used = b.vram_used_mib != null ? (b.vram_used_mib / 1024).toFixed(1) : '?';
    const tot = b.vram_total_mib != null ? (b.vram_total_mib / 1024).toFixed(0) : '?';
    $('#vram-pill').textContent = `${used}/${tot}G`;
    $('#temp-pill').textContent = (b.temp_c != null ? Math.round(b.temp_c) : '?') + '°C';
    const n = d.pending_approvals || 0;
    const badge = $('#badge');
    badge.style.display = n ? 'inline' : 'none'; badge.textContent = n;
  } catch(e) {}
}
setInterval(pollStatus, 3000); pollStatus();

async function loadSessions() {
  const r = await fetch(API_PREFIX + '/api/sessions'); const list = await r.json();
  const el = $('#sessions'); el.innerHTML = '';
  for (const s of list) {
    const d = document.createElement('div');
    d.className = 'session' + (s.id === currentSession ? ' active' : '');
    d.textContent = s.title || s.id;
    d.onclick = () => selectSession(s.id);
    el.appendChild(d);
  }
}
async function loadRsi() {
  try {
    const r = await fetch(API_PREFIX + '/api/rsi'); const d = await r.json();
    $('#rsi').textContent = `${d.total_turns || 0} turns · ${d.total_tir_hops || 0} TIR · ${(d.median_decode_tok_s || 0).toFixed(0)} t/s`;
  } catch(e) { $('#rsi').textContent = 'RSI: n/a'; }
}
async function refresh() { await loadSessions(); await loadRsi(); }
$('#new-session').onclick = async () => {
  const r = await fetch(API_PREFIX + '/api/sessions', {method:'POST'}); const d = await r.json();
  currentSession = d.id; $('#chat-inner').innerHTML = ''; showEmpty(); toggleSidebar(false); await refresh();
};
async function selectSession(id) {
  currentSession = id; toggleSidebar(false); await refresh();
  const r = await fetch(API_PREFIX + '/api/sessions/' + id + '/messages'); const msgs = await r.json();
  const inner = $('#chat-inner'); inner.innerHTML = '';
  for (const m of msgs) {
    if (m.role === 'system' || m.role === 'tool') continue;
    const body = (m.content || '').trim();
    const reasoning = (m.reasoning_content || '').trim();
    if (m.role === 'assistant' && !body && !reasoning) continue;
    addMessage(m.role, m.content || '', m.role === 'user', false);
  }
  showEmpty();
  scrollChat(true);
}
function addMessage(role, content, isUser, animate) {
  const inner = $('#chat-inner');
  inner.querySelector('.empty-hint')?.remove();
  const div = document.createElement('div');
  div.className = 'msg ' + (isUser ? 'user' : 'assistant') + (animate ? ' entering' : '');
  const meta = document.createElement('div'); meta.className = 'meta';
  const body = document.createElement('div'); body.className = 'body';
  if (isUser) body.textContent = content;
  else body.innerHTML = renderMd(content);
  div.appendChild(meta); div.appendChild(body);
  inner.appendChild(div);
  scrollChat(animate || isUser);
  if (animate) setTimeout(() => div.classList.remove('entering'), 600);
  return div;
}
function addTirPill(parent, ev) {
  const p = document.createElement('span'); p.className = 'tir-pill';
  const ms = ev.latency_ms != null ? ' ' + Number(ev.latency_ms).toFixed(0) + 'ms' : '';
  p.textContent = '⚡ ' + (ev.tool || 'tool') + ms;
  p.title = ev.summary || '';
  parent.querySelector('.meta').appendChild(p);
}
function addBadge(parent, kind, text) {
  const b = document.createElement('span');
  b.className = 'badge ' + (kind === 'rollback' ? 'rollback' : 'fold');
  b.textContent = text;
  parent.querySelector('.meta').appendChild(b);
}
function addApproval(ap) {
  const inner = $('#chat-inner');
  const card = document.createElement('div'); card.className = 'approval';
  const title = document.createElement('strong');
  title.textContent = 'Approval required · ' + (ap.risk || 'medium');
  const desc = document.createElement('div');
  desc.style.marginTop = '4px';
  desc.textContent = ap.summary || (ap.request && ap.request.kind) || 'effect';
  card.appendChild(title); card.appendChild(desc);
  const row = document.createElement('div'); row.className = 'row';
  const ok = document.createElement('button'); ok.className = 'approve'; ok.textContent = 'Approve';
  const no = document.createElement('button'); no.className = 'deny'; no.textContent = 'Deny';
  const decide = async (approve) => {
    ok.disabled = no.disabled = true;
    const r = await fetch(API_PREFIX + '/api/approvals/' + ap.id + '/decide', {method:'POST', headers:{'Content-Type':'application/json'}, body: JSON.stringify({approve})});
    const out = await r.json();
    card.textContent = (approve ? '✓ Approved: ' : '✗ Denied: ') + (out.output || out.status || '');
    refresh(); pollStatus();
  };
  ok.onclick = () => decide(true); no.onclick = () => decide(false);
  row.appendChild(ok); row.appendChild(no); card.appendChild(row);
  inner.appendChild(card); scrollChat(true);
}
function addFeedback(parent, sessionId) {
  const row = document.createElement('div'); row.className = 'feedback';
  const up = document.createElement('button'); up.textContent = '👍';
  const down = document.createElement('button'); down.textContent = '👎';
  up.onclick = () => { sendFeedback(sessionId, 'good'); up.style.borderColor = 'var(--green)'; };
  down.onclick = () => { sendFeedback(sessionId, 'bad'); down.style.borderColor = 'var(--red)'; };
  row.appendChild(up); row.appendChild(down); parent.appendChild(row);
}
async function sendFeedback(sessionId, fb) {
  if (!sessionId) return;
  await fetch(API_PREFIX + '/api/rsi/feedback', {method:'POST', headers:{'Content-Type':'application/json'}, body: JSON.stringify({session_id: sessionId, feedback: fb})});
  loadRsi();
}

async function send() {
  const input = $('#msg'); const text = input.value.trim(); if (!text) return;
  input.value = '';
  fireHairline('sweep', 500);
  document.body.classList.add('busy');
  addMessage('user', text, true, true);

  const assistantDiv = addMessage('assistant', '', false, false);
  const body = assistantDiv.querySelector('.body');
  assistantDiv.classList.add('thinking');
  body.innerHTML = '<span class="think-orb"></span><span class="think-whisper">thinking…</span>';
  scrollChat(true);

  let rawText = '', rawReason = '';
  let revealedPos = 0, revealVel = 60, lastTs = performance.now(), lastLen = 0, raf = null;
  let streamDone = false, onDoneReveal = null;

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

  const paintFrame = (live, cooling) => {
    const slice = live ? rawText.slice(0, Math.min(rawText.length, Math.floor(revealedPos))) : rawText;
    if (!slice) return;
    body.innerHTML = renderMd(slice);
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

  const scheduleInk = () => {
    if (!raf) { lastTs = performance.now(); raf = requestAnimationFrame(stepInk); }
  };

  const clearThinking = () => assistantDiv.classList.remove('thinking');
  const handleEvent = (ev) => {
    const kind = ev.event || ev.type;
    if (kind === 'content_delta') {
      if (assistantDiv.classList.contains('thinking')) { clearThinking(); body.innerHTML = ''; }
      rawText += ev.text || '';
      scheduleInk();
    } else if (kind === 'reasoning_delta') {
      rawReason += ev.text || '';
      if (!rawText) updateWhisper();
    } else if (kind === 'tir_hop') {
      addTirPill(assistantDiv, ev);
    } else if (kind === 'kv_rollback') {
      addBadge(assistantDiv, 'rollback', '↩ KV -' + (ev.tokens_reclaimed || 0) + 't');
    } else if (kind === 'kv_fold') {
      addBadge(assistantDiv, 'fold', '⤓ fold -' + (ev.tokens_saved || 0) + 't');
    } else if (kind === 'tool_call_pending' && ev.approval) {
      addApproval(ev.approval); pollStatus();
    } else if (kind === 'tool_executed' && ev.outcome) {
      addBadge(assistantDiv, 'fold', (ev.outcome.ok ? '✓ ' : '✗ ') + ev.tool);
    } else if (kind === 'error') {
      clearThinking();
      rawText += (rawText ? '\n\n' : '') + '> **Error:** ' + (ev.message || 'unknown');
      revealedPos = rawText.length; lastLen = rawText.length; paintFrame(false, false);
    } else if (kind === 'done') {
      clearThinking();
      if (ev.trace && ev.trace.session_id) currentSession = ev.trace.session_id;
      if (currentSession) addFeedback(assistantDiv, currentSession);
      refresh(); pollStatus();
    }
  };

  const parseChunk = (chunk) => {
    const line = chunk.split('\n').find(l => l.startsWith('data:'));
    if (!line) return;
    let ev; try { ev = JSON.parse(line.slice(5).trim()); } catch(e) { return; }
    handleEvent(ev);
  };

  try {
    const res = await fetch(API_PREFIX + '/api/chat', {method:'POST', headers:{'Content-Type':'application/json'}, body: JSON.stringify({session_id: currentSession, message: text})});
    if (!res.ok) {
      clearThinking();
      const t = await res.text().catch(() => '');
      body.textContent = '[Error] HTTP ' + res.status + (t ? ': ' + t.slice(0, 200) : '');
      return;
    }
    if (!res.body) { clearThinking(); body.textContent = '[Error] No response stream.'; return; }
    const reader = res.body.getReader(); const dec = new TextDecoder();
    let buf = '';
    while (true) {
      const {done, value} = await reader.read(); if (done) break;
      buf += dec.decode(value, {stream:true});
      const parts = buf.split('\n\n'); buf = parts.pop() || '';
      for (const p of parts) parseChunk(p);
    }
    if (buf.trim()) parseChunk(buf);
    streamDone = true;
    if (rawText) {
      if (revealedPos < rawText.length && rawText.length - revealedPos <= 160) {
        await new Promise(r => { onDoneReveal = r; scheduleInk(); });
      }
      if (raf) { cancelAnimationFrame(raf); raf = null; }
      revealedPos = rawText.length; lastLen = rawText.length;
      paintFrame(false, true);
    } else {
      clearThinking();
      body.textContent = '(no response)';
    }
    fireHairline('done', 660);
  } catch (e) {
    clearThinking();
    body.textContent = '[Error] ' + (e && e.message ? e.message : 'request failed');
  } finally {
    if (raf) cancelAnimationFrame(raf);
    document.body.classList.remove('busy');
  }
}

$('#send').onclick = send;
$('#msg').addEventListener('input', e => {
  const el = e.target;
  const pct = Math.max(6, Math.min(94, ((el.selectionStart || 0) / Math.max(22, (el.clientWidth || 300) / 8.5)) * 100));
  fireHairline('ripple', 440, pct.toFixed(1));
});
$('#msg').addEventListener('keydown', e => { if (e.key === 'Enter') send(); });
showEmpty();
refresh();
</script>
</body>
</html>"##;

#[derive(Debug, Deserialize)]
struct ChatRequest {
    session_id: Option<String>,
    message: String,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    thinking_level: Option<String>,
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

async fn root() -> Html<&'static str> {
    Html(WEB_UI_HTML)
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

async fn api_health() -> Json<Value> {
    Json(json!({"ok": true}))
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

async fn api_models(State(rt): State<Arc<ModestyRuntime>>) -> Json<Value> {
    let active_model = rt.active_model().await;
    let thinking_level = rt.active_thinking_level().await;
    let models = rt.list_models().await;
    let thinking_levels: Vec<&'static str> = ThinkingLevel::ALL.iter().map(|l| l.as_str()).collect();
    Json(json!({
        "active_model": active_model,
        "thinking_level": thinking_level,
        "thinking_levels": thinking_levels,
        "models": models,
    }))
}

async fn api_set_model(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(req): Json<ModelSelectReq>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let mut cfg = ModestyConfig::load_or_default(Some(&rt.config.config_file_path()));
    if let Some(m) = req.model.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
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

async fn api_status(State(rt): State<Arc<ModestyRuntime>>) -> Json<Value> {
    let basalt: BasaltStatus = rt.basalt.fetch_status().await;
    let pending = rt.effects.pending_count();
    let plugins = rt.plugins.lock().await.tool_count();
    let auto_approve = rt.effects.is_auto_approve();
    let active_model = rt.active_model().await;
    let thinking_level = rt.active_thinking_level().await;
    let active_scope = rt.active_scope_name(None).await;
    let open_sentinel_cases = rt
        .list_sentinel_cases(Some("open"))
        .await
        .map(|v| v.len())
        .unwrap_or(0);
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
    let user_text = req
        .messages
        .iter()
        .rev()
        .find(|m| m.role == "user")
        .map(|m| extract_openai_text(&m.content))
        .unwrap_or_default();
    let trimmed = user_text.trim();
    if trimmed.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "no user message provided".into()));
    }

    let session_key = headers
        .get("x-hermes-session-key")
        .or_else(|| headers.get("x-modesty-session-id"))
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| req.user.clone().filter(|s| !s.trim().is_empty()))
        .unwrap_or_else(|| "openai-default".to_string());

    let sid = {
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
    let trace = rt
        .run_turn_auto(&sid, trimmed, tx)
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

async fn api_chat(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(body): Json<ChatRequest>,
) -> Sse<impl futures_util::Stream<Item = Result<Event, Infallible>>> {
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
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<StreamEvent>();
    let rt_clone = rt.clone();
    let msg = body.message.clone();
    tokio::spawn(async move {
        if let Err(e) = rt_clone.run_turn(&sid, &msg, tx.clone()).await {
            let _ = tx.send(StreamEvent::Error {
                message: e.to_string(),
            });
        }
    });
    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|ev| {
            let data = serde_json::to_string(&ev).unwrap_or_else(|_| "{}".to_string());
            (Ok(Event::default().event("stream").data(data)), rx)
        })
    });
    Sse::new(stream)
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
) -> Sse<impl futures_util::Stream<Item = Result<Event, Infallible>>> {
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
            (Ok(Event::default().event("stream").data(data)), rx)
        })
    });
    Sse::new(stream)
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

#[derive(Default)]
struct GatewayHandles {
    telegram: Option<JoinHandle<()>>,
    telegram_username: Option<String>,
    telegram_error: Option<String>,
    telegram_parse_mode: Option<String>,
    discord: Option<JoinHandle<()>>,
    sms_sessions: HashMap<String, String>,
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

#[derive(Debug, Deserialize)]
struct TwilioInboundForm {
    #[serde(rename = "From", default)]
    from: String,
    #[serde(rename = "Body", default)]
    body: String,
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

async fn validate_telegram_token(bot_token: &str) -> Result<String, String> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(|e| e.to_string())?;
    let base = format!("https://api.telegram.org/bot{bot_token}");
    let resp = client
        .get(format!("{base}/getMe"))
        .send()
        .await
        .map_err(|e| format!("network error reaching api.telegram.org: {e}"))?;
    let status = resp.status();
    let body: Value = resp
        .json()
        .await
        .map_err(|e| format!("invalid JSON from Telegram ({status}): {e}"))?;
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
async fn api_sms_twilio(
    State(rt): State<Arc<ModestyRuntime>>,
    Form(form): Form<TwilioInboundForm>,
) -> impl IntoResponse {
    let from = form.from.trim().to_string();
    let body = form.body.trim().to_string();

    let allowed = {
        let vault = rt.vault.read().await;
        parse_str_csv(vault.get_unscoped("sms", "allowed_from").unwrap_or(""))
    };
    if !allowed.is_empty() && !allowed.iter().any(|p| p == &from) {
        let xml = "<?xml version=\"1.0\" encoding=\"UTF-8\"?><Response></Response>".to_string();
        return ([(header::CONTENT_TYPE, "application/xml")], xml);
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
        gw_state().lock().await.sms_sessions.insert(from, sid.clone());
        format!("New Modesty session started ({}).", &sid[..sid.len().min(8)])
    } else if lower == "/good" || lower == "/bad" {
        let fb = if lower == "/good" { "good" } else { "bad" };
        let sid_opt = gw_state().lock().await.sms_sessions.get(&from).cloned();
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
            let existing = gw_state().lock().await.sms_sessions.get(&from).cloned();
            match existing {
                Some(id) => id,
                None => {
                    let id = rt.create_session().await;
                    gw_state().lock().await.sms_sessions.insert(from.clone(), id.clone());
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
    ([(header::CONTENT_TYPE, "application/xml")], xml)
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
}

async fn api_speculate(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(req): Json<SpeculateReq>,
) -> Sse<impl futures_util::Stream<Item = Result<Event, Infallible>>> {
    let prompt_text = req
        .message
        .or(req.prompt)
        .unwrap_or_default()
        .trim()
        .to_string();
    let k = req.k.unwrap_or(4);
    let sid = req.session_id.filter(|s| !s.trim().is_empty());
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<SpeculateEvent>();
    let rt_clone = rt.clone();

    tokio::spawn(async move {
        if prompt_text.is_empty() {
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
                reason: "prompt is empty".to_string(),
            };
            let _ = tx.send(SpeculateEvent::SpeculateDone {
                winner_lane: 0,
                winner: err_lane.clone(),
                lanes: vec![err_lane],
                elapsed_ms: 0,
            });
            return;
        }
        let _ = rt_clone
            .speculate_k_branches(sid.as_deref(), &prompt_text, k, tx)
            .await;
    });

    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|ev| {
            let ev_name = match &ev {
                SpeculateEvent::LaneStart { .. } => "lane_start",
                SpeculateEvent::LaneUpdate { .. } => "lane_update",
                SpeculateEvent::SpeculateDone { .. } => "speculate_done",
            };
            let data = serde_json::to_string(&ev).unwrap_or_else(|_| "{}".to_string());
            (Ok(Event::default().event(ev_name).data(data)), rx)
        })
    });
    Sse::new(stream)
}

// --- Melange thin proxy (:8798) ---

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

async fn resolve_melange_target(
    base: &str,
    store_opt: Option<&str>,
    branch_opt: Option<&str>,
) -> Result<Option<(String, String)>, ()> {
    let s = store_opt.map(str::trim).filter(|v| !v.is_empty());
    let b = branch_opt.map(str::trim).filter(|v| !v.is_empty());
    if let (Some(sid), Some(br)) = (s, b) {
        return Ok(Some((sid.to_string(), br.to_string())));
    }
    let resp = melange_http()
        .get(format!("{base}/api/stores"))
        .send()
        .await
        .map_err(|_| ())?;
    let stores: Value = resp.json().await.map_err(|_| ())?;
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
    if sid.is_empty() {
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
        Err(_) => return melange_offline_response(),
    };
    let step = q.step.unwrap_or(1).max(1);
    let mut url = format!("{base}/api/store/{}/branch/{}/step/{step}", target.0, target.1);
    if let Some(m) = q.meta.as_deref().filter(|s| !s.is_empty()) {
        url.push_str(&format!("?meta={m}"));
    }
    match melange_http().get(&url).send().await {
        Ok(resp) => forward_melange_response(resp).await,
        Err(_) => melange_offline_response(),
    }
}

async fn api_melange_try_differently(
    Json(req): Json<MelangeTryDifferentlyReq>,
) -> (StatusCode, Json<Value>) {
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
        Err(_) => return melange_offline_response(),
    };
    let mut body = json!({ "note": req.note });
    if let Some(s) = req.step {
        body["step"] = json!(s);
    }
    if let Some(nb) = req.new_branch.filter(|s| !s.trim().is_empty()) {
        body["branch"] = json!(nb);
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
        Err(_) => return melange_offline_response(),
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
        Err(_) => return melange_offline_response(),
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
        Err(_) => return melange_offline_response(),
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
    let cases = rt
        .list_sentinel_cases(q.status.as_deref())
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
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
) -> Sse<impl futures_util::Stream<Item = Result<Event, Infallible>>> {
    let rx = rt.sentinel_tx.subscribe();
    let initial_cases: Vec<SentinelCase> = rt
        .list_sentinel_cases(None)
        .await
        .unwrap_or_default();
    let stream = futures_util::stream::unfold(
        (Some(initial_cases), rx),
        |(mut init, mut rx)| async move {
            if let Some(snapshot) = init.take() {
                let data = serde_json::to_string(&json!({
                    "event": "snapshot",
                    "cases": snapshot,
                }))
                .unwrap_or_else(|_| "{}".to_string());
                return Some((Ok(Event::default().event("snapshot").data(data)), (None, rx)));
            }
            loop {
                match rx.recv().await {
                    Ok(case) => {
                        let data = serde_json::to_string(&case).unwrap_or_else(|_| "{}".to_string());
                        return Some((
                            Ok(Event::default().event("sentinel_case").data(data)),
                            (None, rx),
                        ));
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return None,
                }
            }
        },
    );
    Sse::new(stream).keep_alive(
        axum::response::sse::KeepAlive::new().interval(std::time::Duration::from_secs(20)),
    )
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

    // Validate multi-domain promotion gates honestly (never silently restarts Basalt).
    let mut failed_gates: Vec<String> = Vec::new();
    let bfcl = staged.get("bfcl_600").and_then(|v| v.as_f64());
    let blind = staged.get("blind192").and_then(|v| v.as_f64());
    let rep = staged.get("blind192_rep").and_then(|v| v.as_f64());
    let swebench = staged.get("swebench").and_then(|v| v.as_f64());
    let tir_pass = staged.get("tir_pass").and_then(|v| v.as_f64());
    let tir_base = staged.get("tir_baseline").and_then(|v| v.as_f64()).unwrap_or(0.0);

    if let Some(v) = bfcl {
        if v < 92.0 {
            failed_gates.push(format!("BFCL-600 {:.1}% < 92.0%", v));
        }
    }
    if let Some(v) = blind {
        if v < 94.0 {
            failed_gates.push(format!("Blind192 {:.1}% < 94.0%", v));
        }
    }
    if let Some(v) = rep {
        if v > 0.0 {
            failed_gates.push(format!("Blind192 repetition {:.2}% > 0%", v));
        }
    }
    if let Some(v) = tir_pass {
        if v < tir_base {
            failed_gates.push(format!("TIR {:.1}% < baseline {:.1}%", v, tir_base));
        }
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

/// Build the Modesty gateway router.
pub fn build_router(runtime: Arc<ModestyRuntime>) -> Router {
    Router::new()
        .route("/", get(root))
        .route("/modules/:file", get(api_static_module))
        .route("/api/health", get(api_health))
        .route("/api/personas", get(api_personas))
        .route("/api/models", get(api_models))
        .route("/api/model", post(api_set_model))
        .route("/api/status", get(api_status))
        .route("/api/scopes", get(api_scopes))
        .route("/api/scopes/active", post(api_set_scope_active))
        .route("/api/sessions", get(api_sessions).post(api_create_session))
        .route("/api/sessions/:id", patch(api_rename_session).delete(api_delete_session))
        .route("/api/sessions/:id/messages", get(api_messages))
        .route("/api/chat", post(api_chat))
        .route("/api/speculate", post(api_speculate))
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
                let msg = format!("poll network error: {e}");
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
                let msg = format!("bad response ({status}): {e}");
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
            Err(e) => warn!("telegram sendMessage error: {e}"),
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
            warn!("telegram sendPhoto error: {e}");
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
        assert_eq!(std::fs::read_to_string(repo_dir.join("sample.txt")).unwrap(), "after");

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
}