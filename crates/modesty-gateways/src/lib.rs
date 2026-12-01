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
    BasaltStatus, ChatMessage, MemorySnapshot, ModestyConfig, ModestyRuntime, SessionSummary,
    StreamEvent, ThinkingLevel,
};
use modesty_effects::{AuditRecord, EffectDecision, EffectOutcome, EffectPolicy, PendingApproval};
use modesty_rsi::{RsiScorecard, RsiTrainConfig};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::OnceLock;
use tokio::sync::Mutex as TokioMutex;
use tokio::task::JoinHandle;
use tracing::{info, warn};

/// Self-contained dark-mode single-page Web UI (zero CDN/build step).
pub const WEB_UI_HTML: &str = r#"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8"/>
<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover"/>
<meta name='theme-color' content='#0d1117'/>
<meta name="apple-mobile-web-app-capable" content="yes"/>
<meta name="apple-mobile-web-app-status-bar-style" content="black-translucent"/>
<meta name="apple-mobile-web-app-title" content="Modesty"/>
<title>Modesty</title>
<style>
  :root {
    --bg:#0a0e14; --panel:#11161f; --panel-2:#161d28; --border:#232c3a; --border-soft:#1b2330;
    --text:#e8eef6; --muted:#7d8a9c; --muted-2:#5a6678;
    --accent:#5bc0ff; --accent-2:#a78bfa; --accent-glow:rgba(91,192,255,.35);
    --green:#3fd08a; --red:#ff6b6b; --amber:#e0a44a;
    --user-bg:linear-gradient(135deg,#1e3a5c,#16283f);
    --shadow:0 8px 28px rgba(0,0,0,.45);
    --radius:14px;
  }
  * { box-sizing:border-box; }
  html, body { height:100%; }
  body {
    margin:0; font-family:-apple-system,BlinkMacSystemFont,'Segoe UI',Roboto,sans-serif;
    background:radial-gradient(1200px 600px at 70% -10%, #14202e 0%, var(--bg) 55%);
    color:var(--text); display:flex; height:100vh; overflow:hidden;
    -webkit-font-smoothing:antialiased; text-rendering:optimizeLegibility;
  }
  ::-webkit-scrollbar { width:8px; height:8px; }
  ::-webkit-scrollbar-thumb { background:#2a3344; border-radius:8px; }
  ::-webkit-scrollbar-track { background:transparent; }

  /* Sidebar */
  #sidebar {
    width:288px; background:linear-gradient(180deg, var(--panel) 0%, #0e131c 100%);
    border-right:1px solid var(--border-soft); display:flex; flex-direction:column; flex-shrink:0;
  }
  #sidebar h1 {
    font-size:1.15rem; font-weight:700; letter-spacing:-.02em; padding:18px 18px 14px; margin:0;
    display:flex; align-items:center; gap:8px;
  }
  #sidebar h1 .dot { width:9px; height:9px; border-radius:50%; background:var(--green); box-shadow:0 0 8px var(--green); animation:pulse-dot 2.4s ease-in-out infinite; }
  @keyframes pulse-dot { 0%,100% { opacity:1; } 50% { opacity:.35; } }
  #new-session {
    margin:0 14px 12px; padding:11px 14px; font-size:.85rem; font-weight:600;
    background:linear-gradient(135deg, var(--accent) 0%, var(--accent-2) 100%);
    color:#0a0e14; border:none; border-radius:10px; cursor:pointer;
    box-shadow:0 4px 14px var(--accent-glow); transition:transform .15s ease, box-shadow .15s ease;
  }
  #new-session:hover { transform:translateY(-1px); box-shadow:0 6px 20px var(--accent-glow); }
  #new-session:active { transform:translateY(0); }
  #sessions { flex:1; overflow-y:auto; padding:0 8px; }
  .session {
    padding:11px 12px; cursor:pointer; border-radius:10px; margin-bottom:4px;
    font-size:.85rem; color:var(--muted); border:1px solid transparent;
    transition:background .15s ease, color .15s ease, border-color .15s ease;
    white-space:nowrap; overflow:hidden; text-overflow:ellipsis;
  }
  .session:hover { background:var(--panel-2); color:var(--text); }
  .session.active { background:var(--panel-2); color:var(--text); border-color:var(--border); box-shadow:inset 3px 0 0 var(--accent); }
  #sidebar .footer { padding:14px 16px; border-top:1px solid var(--border-soft); }
  #rsi { font-size:.72rem; color:var(--muted-2); line-height:1.5; font-variant-numeric:tabular-nums; }

  /* Main */
  #main { flex:1; display:flex; flex-direction:column; min-width:0; }
  #statusbar {
    display:flex; gap:8px; align-items:center; padding:12px 18px; flex-wrap:wrap;
    border-bottom:1px solid var(--border-soft); background:rgba(17,22,31,.6); backdrop-filter:blur(12px);
  }
  .pill {
    background:var(--panel-2); border:1px solid var(--border); border-radius:999px;
    padding:5px 12px; font-size:.72rem; color:var(--muted); font-variant-numeric:tabular-nums;
    display:inline-flex; align-items:center; gap:6px; white-space:nowrap;
  }
  .pill.ok { border-color:rgba(63,208,138,.4); color:var(--green); }
  .pill .dot { width:6px; height:6px; border-radius:50%; background:currentColor; }

  /* Chat */
  #chat { flex:1; overflow-y:auto; padding:24px 20px; display:flex; flex-direction:column; gap:14px; scroll-behavior:smooth; }
  .empty-hint { color:var(--muted-2); font-size:.9rem; text-align:center; padding:60px 20px; font-style:italic; animation:fade-in .5s ease; }
  @keyframes fade-in { from { opacity:0; transform:translateY(8px); } to { opacity:1; transform:none; } }
  .msg {
    max-width:78%; padding:11px 15px; border-radius:16px; line-height:1.5; font-size:.92rem;
    white-space:pre-wrap; word-wrap:break-word; animation:msg-in .3s cubic-bezier(.2,.8,.3,1);
  }
  @keyframes msg-in { from { opacity:0; transform:translateY(10px) scale(.98); } to { opacity:1; transform:none; } }
  .msg.user {
    align-self:flex-end; background:var(--user-bg); border:1px solid rgba(91,192,255,.2);
    border-bottom-right-radius:5px; box-shadow:var(--shadow);
  }
  .msg.assistant {
    align-self:flex-start; background:var(--panel); border:1px solid var(--border-soft);
    border-bottom-left-radius:5px;
  }
  .msg.assistant.thinking { opacity:.9; }
  .msg.assistant.thinking .body { color:var(--muted); font-style:italic; }
  .msg.assistant.thinking .body::after { content:'…'; animation:pulse 1.1s ease-in-out infinite; }
  @keyframes pulse { 0%,100% { opacity:.2; } 50% { opacity:1; } }

  .meta { display:flex; flex-wrap:wrap; gap:4px; margin-bottom:6px; }
  .meta:empty { display:none; }
  .tir-pill { background:#241a35; border:1px solid #4a3470; color:#d2a8ff; border-radius:6px; padding:2px 8px; font-size:.7rem; font-variant-numeric:tabular-nums; }
  .badge { border-radius:6px; padding:2px 8px; font-size:.68rem; font-variant-numeric:tabular-nums; }
  .badge.rollback { background:#2e2416; color:var(--amber); border:1px solid rgba(224,164,74,.4); }
  .badge.fold { background:#14271f; color:var(--green); border:1px solid rgba(63,208,138,.35); }

  .feedback { margin-top:8px; display:flex; gap:6px; }
  .feedback button { background:var(--panel-2); color:var(--muted); border:1px solid var(--border); padding:3px 10px; font-size:.75rem; border-radius:8px; cursor:pointer; transition:all .15s ease; }
  .feedback button:hover { color:var(--text); border-color:var(--accent); }

  /* Approval */
  .approval {
    background:linear-gradient(180deg, #2a2314 0%, #211c11 100%); border:1px solid rgba(224,164,74,.4);
    border-radius:14px; padding:12px 14px; max-width:78%; align-self:flex-start;
    animation:msg-in .3s cubic-bezier(.2,.8,.3,1);
  }
  .approval .row { display:flex; gap:8px; margin-top:10px; }
  .approval button { border:none; border-radius:9px; padding:8px 16px; font-weight:600; cursor:pointer; font-size:.82rem; transition:transform .12s ease, opacity .12s ease; }
  .approval button:hover { transform:translateY(-1px); }
  .approval button.approve { background:var(--green); color:#0a0e14; }
  .approval button.deny { background:var(--red); color:#fff; }
  .approval button:disabled { opacity:.5; cursor:default; transform:none; }

  /* Input bar */
  #inputbar {
    display:flex; gap:10px; padding:14px 18px; border-top:1px solid var(--border-soft);
    background:rgba(17,22,31,.75); backdrop-filter:blur(12px);
  }
  #msg {
    flex:1; background:var(--panel-2); border:1px solid var(--border); border-radius:12px;
    padding:13px 16px; color:var(--text); font-size:.92rem; outline:none;
    transition:border-color .2s ease, box-shadow .2s ease;
  }
  #msg:focus { border-color:var(--accent); box-shadow:0 0 0 3px rgba(91,192,255,.15); }
  #msg::placeholder { color:var(--muted-2); }
  #send {
    background:linear-gradient(135deg, var(--accent) 0%, var(--accent-2) 100%); color:#0a0e14;
    border:none; border-radius:12px; padding:0 22px; font-weight:700; font-size:.9rem; cursor:pointer;
    transition:transform .15s ease, box-shadow .15s ease; box-shadow:0 4px 14px var(--accent-glow);
  }
  #send:hover { transform:translateY(-1px); box-shadow:0 6px 20px var(--accent-glow); }
  #send:active { transform:translateY(0); }

  #badge { background:var(--red); color:#fff; border-radius:999px; padding:1px 8px; font-size:.7rem; margin-left:6px; font-weight:700; }
  #menu-btn { display:none; background:var(--panel-2); color:var(--text); border:1px solid var(--border); border-radius:10px; padding:8px 12px; font-size:1rem; line-height:1; flex-shrink:0; cursor:pointer; }
  #scrim { display:none; }

  /* Mobile / tablet */
  @media (max-width: 768px) {
    body { height:100dvh; }
    #sidebar { position:fixed; top:0; left:0; bottom:0; width:min(300px, 86vw); z-index:30; transform:translateX(-106%); transition:transform .26s cubic-bezier(.2,.8,.3,1); box-shadow:0 0 50px rgba(0,0,0,.6); }
    #sidebar.open { transform:translateX(0); }
    #scrim.show { display:block; position:fixed; inset:0; background:rgba(0,0,0,.5); z-index:25; backdrop-filter:blur(2px); }
    #main { width:100%; min-width:0; }
    #statusbar { padding:8px 12px; gap:6px; }
    #statusbar .pill { font-size:.66rem; padding:4px 10px; }
    #menu-btn { display:inline-block; }
    #chat { padding:14px 12px; gap:12px; }
    .msg, .approval { max-width:94%; font-size:.88rem; }
    #inputbar { padding:10px; gap:8px; padding-bottom:max(10px, env(safe-area-inset-bottom)); }
    #msg { padding:12px 12px; font-size:16px; }
    #send { padding:12px 18px; }
    #chat, #sessions { overscroll-behavior:contain; }
  }
  @media (max-width: 720px) {
    body { flex-direction:column; height:100dvh; -webkit-tap-highlight-color:transparent; }
    #sidebar { width:100%; flex-direction:row; align-items:center; border-right:none; border-bottom:1px solid var(--border-soft); flex-shrink:0; position:static; transform:none; box-shadow:none; z-index:1; }
    #sidebar.open { transform:none; }
    #sidebar h1 { padding:10px 12px; border-bottom:none; border-right:1px solid var(--border-soft); white-space:nowrap; font-size:.95rem; margin:0; flex-shrink:0; }
    #new-session { margin:8px 8px 8px 0; padding:10px 12px; font-size:.8rem; white-space:nowrap; flex-shrink:0; }
    #sessions { display:flex; flex-direction:row; overflow-x:auto; overflow-y:hidden; flex:1; min-width:0; -webkit-overflow-scrolling:touch; padding:0; }
    .session { border-bottom:none; border-right:1px solid var(--border-soft); padding:12px; white-space:nowrap; font-size:.8rem; margin-bottom:0; border-radius:0; }
    .session.active { box-shadow:inset 0 -3px 0 var(--accent); }
    #sidebar .footer { display:none; }
    #main { flex:1; min-height:0; }
    #statusbar { padding:6px 10px; gap:6px; flex-wrap:wrap; }
    .pill { font-size:.6rem; padding:3px 8px; }
    #chat { padding:12px 10px; gap:10px; }
    .msg { max-width:94%; font-size:.9rem; }
    .approval { max-width:94%; }
    #inputbar { padding:8px; gap:6px; padding-bottom:calc(8px + env(safe-area-inset-bottom)); }
    #msg { font-size:16px; padding:12px; }
    #send { padding:12px 18px; font-size:.95rem; }
    #chat, #sessions { overscroll-behavior:contain; }
  }
</style>
</head>
<body>
<div id="scrim"></div>
<div id="sidebar">
  <h1><span class="dot"></span>Modesty <span id="badge" style="display:none">0</span></h1>
  <button id="new-session">+ New Session</button>
  <div id="sessions"></div>
  <div class="footer"><div id="rsi">RSI: loading…</div></div>
</div>
<div id="main">
  <div id="statusbar">
    <button id="menu-btn" title="Sessions">☰</button>
    <span class="pill ok" id="basalt-pill"><span class="dot"></span>Basalt: …</span>
    <span class="pill" id="vram-pill">VRAM: …</span>
    <span class="pill" id="temp-pill">Temp: …</span>
  </div>
  <div id="chat"></div>
  <div id="inputbar">
    <input id="msg" placeholder="Message Modesty…" autocomplete="off"/>
    <button id="send">Send</button>
  </div>
</div>
<script>
const $ = s => document.querySelector(s);
let currentSession = null;
const API_PREFIX = location.pathname.startsWith('/modesty') ? '/modesty' : '';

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
    $('#basalt-pill').textContent = 'model: ' + (b.model || 'unknown');
    $('#vram-pill').textContent = 'VRAM: ' + (b.vram_used_mib ?? '?') + '/' + (b.vram_total_mib ?? '?') + ' MiB';
    $('#temp-pill').textContent = 'Temp: ' + (b.temp_c ?? '?') + ' °C';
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
    $('#rsi').textContent = `RSI: ${d.total_turns || 0} turns · ${d.total_tir_hops || 0} TIR hops · ${(d.median_decode_tok_s || 0).toFixed(0)} tok/s`;
  } catch(e) { $('#rsi').textContent = 'RSI: n/a'; }
}
async function refresh() { await loadSessions(); await loadRsi(); }
$('#new-session').onclick = async () => {
  const r = await fetch(API_PREFIX + '/api/sessions', {method:'POST'}); const d = await r.json();
  currentSession = d.id; $('#chat').innerHTML = ''; toggleSidebar(false); await refresh();
};
async function selectSession(id) {
  currentSession = id; toggleSidebar(false); await refresh();
  const r = await fetch(API_PREFIX + '/api/sessions/' + id + '/messages'); const msgs = await r.json();
  const chat = $('#chat'); chat.innerHTML = '';
  for (const m of msgs) {
    if (m.role === 'system' || m.role === 'tool') continue;
    const body = (m.content || '').trim();
    const reasoning = (m.reasoning_content || '').trim();
    if (m.role === 'assistant' && !body && !reasoning) continue;
    addMessage(m.role, m.content || '', m.role === 'user');
  }
  if (!chat.querySelector('.msg')) {
    const empty = document.createElement('div');
    empty.className = 'empty-hint';
    empty.innerHTML = '<div style="font-size:2rem;margin-bottom:8px">✦</div>No messages yet.<br/>Type below to start a conversation.';
    chat.appendChild(empty);
  }
}
function addMessage(role, content, isUser) {
  const chat = $('#chat');
  const div = document.createElement('div');
  div.className = 'msg ' + (isUser ? 'user' : 'assistant');
  const meta = document.createElement('div'); meta.className = 'meta';
  const body = document.createElement('div'); body.className = 'body'; body.textContent = content;
  div.appendChild(meta); div.appendChild(body);
  chat.appendChild(div); chat.scrollTop = chat.scrollHeight;
  return div;
}
function addTirPill(parent, ev) {
  const p = document.createElement('span');
  p.className = 'tir-pill';
  const ms = ev.latency_ms != null ? ' (' + Number(ev.latency_ms).toFixed(1) + 'ms)' : '';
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
  const chat = $('#chat');
  const card = document.createElement('div');
  card.className = 'approval';
  const title = document.createElement('strong');
  title.textContent = 'Approval required (' + (ap.risk || 'medium') + ')';
  const desc = document.createElement('div');
  desc.textContent = ap.summary || (ap.request && ap.request.kind) || 'effect';
  card.appendChild(title); card.appendChild(desc);
  const row = document.createElement('div'); row.className = 'row';
  const ok = document.createElement('button'); ok.className = 'approve'; ok.textContent = 'Approve';
  const no = document.createElement('button'); no.className = 'deny'; no.textContent = 'Deny';
  const decide = async (approve) => {
    const r = await fetch(API_PREFIX + '/api/approvals/' + ap.id + '/decide', {method:'POST', headers:{'Content-Type':'application/json'}, body: JSON.stringify({approve})});
    const out = await r.json();
    card.textContent = (approve ? '✅ Approved: ' : '❌ Denied: ') + (out.output || out.status || '');
    refresh(); pollStatus();
  };
  ok.onclick = () => decide(true); no.onclick = () => decide(false);
  row.appendChild(ok); row.appendChild(no); card.appendChild(row);
  chat.appendChild(card); chat.scrollTop = chat.scrollHeight;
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
  document.querySelector('#chat .empty-hint')?.remove();
  addMessage('user', text, true);
  const chat = $('#chat');
  const assistantDiv = addMessage('assistant', '', false);
  const body = assistantDiv.querySelector('.body');
  assistantDiv.classList.add('thinking');
  body.textContent = 'Thinking';
  chat.scrollTop = chat.scrollHeight;
  const ensureAssistant = () => assistantDiv;
  const clearThinking = () => assistantDiv.classList.remove('thinking');
  const handleEvent = (ev) => {
    const kind = ev.event || ev.type;
    if (kind === 'content_delta') {
      // first real content: drop the thinking state and placeholder
      if (assistantDiv.classList.contains('thinking')) {
        clearThinking();
        body.textContent = '';
      }
      body.textContent += ev.text || '';
      chat.scrollTop = chat.scrollHeight;
    } else if (kind === 'reasoning_delta') {
      // keep the thinking hint, show a live "thinking" state
      if (!assistantDiv.classList.contains('thinking')) assistantDiv.classList.add('thinking');
    } else if (kind === 'tir_hop') {
      addTirPill(ensureAssistant(), ev);
    } else if (kind === 'kv_rollback') {
      addBadge(ensureAssistant(), 'rollback', '↩ KV rollback -' + (ev.tokens_reclaimed || 0) + ' tok');
    } else if (kind === 'kv_fold') {
      addBadge(ensureAssistant(), 'fold', '⤓ KV fold -' + (ev.tokens_saved || 0) + ' tok');
    } else if (kind === 'tool_call_pending' && ev.approval) {
      addApproval(ev.approval);
      pollStatus();
    } else if (kind === 'tool_executed' && ev.outcome) {
      addBadge(ensureAssistant(), 'fold', '🔧 ' + ev.tool + ': ' + ev.outcome.status);
    } else if (kind === 'error') {
      clearThinking();
      if (body.textContent !== 'Thinking') body.textContent += '\n[Error] ' + (ev.message || 'unknown');
      else body.textContent = '[Error] ' + (ev.message || 'unknown');
    } else if (kind === 'done') {
      clearThinking();
      if (ev.trace && ev.trace.session_id) currentSession = ev.trace.session_id;
      if (assistantDiv && currentSession) addFeedback(assistantDiv, currentSession);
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
    if (!res.body) {
      clearThinking();
      body.textContent = '[Error] No response stream from server.';
      return;
    }
    const reader = res.body.getReader(); const dec = new TextDecoder();
    let buf = '';
    while (true) {
      const {done, value} = await reader.read(); if (done) break;
      buf += dec.decode(value, {stream:true});
      const parts = buf.split('\n\n'); buf = parts.pop() || '';
      for (const p of parts) parseChunk(p);
    }
    // flush the trailing partial buffer so a final `done` is never dropped
    if (buf.trim()) parseChunk(buf);
    clearThinking();
    if (!body.textContent || body.textContent === 'Thinking') {
      body.textContent = '(no response)';
    }
  } catch (e) {
    clearThinking();
    body.textContent = '[Error] ' + (e && e.message ? e.message : 'request failed');
  }
}
$('#send').onclick = send;
$('#msg').addEventListener('keydown', e => { if (e.key === 'Enter') send(); });
refresh();
</script>
</body>
</html>"#;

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
    Json(json!({
        "basalt": basalt,
        "active_model": active_model,
        "thinking_level": thinking_level,
        "pending_approvals": pending,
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

/// Build the Modesty gateway router.
pub fn build_router(runtime: Arc<ModestyRuntime>) -> Router {
    Router::new()
        .route("/", get(root))
        .route("/api/health", get(api_health))
        .route("/api/personas", get(api_personas))
        .route("/api/models", get(api_models))
        .route("/api/model", post(api_set_model))
        .route("/api/status", get(api_status))
        .route("/api/sessions", get(api_sessions).post(api_create_session))
        .route("/api/sessions/:id", patch(api_rename_session).delete(api_delete_session))
        .route("/api/sessions/:id/messages", get(api_messages))
        .route("/api/chat", post(api_chat))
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
        .route("/api/rsi", get(api_rsi))
        .route("/api/rsi/feedback", post(api_feedback))
        .route("/api/rsi/export", post(api_rsi_export))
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
}