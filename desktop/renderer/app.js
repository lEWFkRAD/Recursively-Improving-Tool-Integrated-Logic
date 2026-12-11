const $ = (s) => document.querySelector(s);
const $$ = (s) => Array.from(document.querySelectorAll(s));

let API = 'http://127.0.0.1:8790';
let HOME_DIR = '';
let CLIENT_ORIGIN = '';
let API_TOKEN = '';
let CSRF_TOKEN = '';
let currentSession = null;
let currentSessionTitle = '';
let lastModelsData = null;
let cachedSessions = [];
let lastTurnSteps = [];
let busy = false;
let activeAbort = null;
let frameSeq = 0;
let sessionEpoch = 0;

// Per-session active streams so switching sessions or opening a new chat never
// aborts an in-flight turn. Map<sessionKey, streamEntry>
const activeSessionStreams = new Map();
const backendActiveSessions = new Set();
let pendingStreamSeq = 0;

function getSessionStream(sessionId) {
  if (!sessionId) return null;
  return activeSessionStreams.get(sessionId) || null;
}

function isSessionRunning(sessionId) {
  if (!sessionId) return false;
  return (
    activeSessionStreams.has(sessionId) ||
    backendActiveSessions.has(sessionId) ||
    Boolean(window.StudioModules?.SplitChat?.isSessionRunning?.(sessionId))
  );
}

function syncCurrentSessionStreamUi() {
  const entry = getSessionStream(currentSession);
  activeAbort = entry ? entry.abort : null;
  if (entry && Array.isArray(entry.steps)) {
    lastTurnSteps = entry.steps;
  }
  const backendRunning = Boolean(currentSession && backendActiveSessions.has(currentSession));
  setStreamingUi(Boolean(entry || backendRunning));
}

function stopSessionStream(sessionId, cancelBackend = true) {
  const entry = getSessionStream(sessionId);
  const wasBackendRunning = Boolean(sessionId && backendActiveSessions.has(sessionId));
  if (cancelBackend && sessionId) {
    apiFetch(`/api/sessions/${encodeURIComponent(sessionId)}/cancel`, { method: 'POST' }).catch(() => {});
  }
  if (entry) {
    entry.abort.abort();
    return true;
  }
  if (sessionId === currentSession && activeAbort) {
    activeAbort.abort();
    return true;
  }
  if (wasBackendRunning && sessionId) {
    backendActiveSessions.delete(sessionId);
    if (sessionId === currentSession) {
      syncCurrentSessionStreamUi();
    }
    refreshSessions();
    return true;
  }
  return false;
}

const MAX_HTML_PREVIEW_BYTES = 5 * 1024 * 1024;
const MAX_SSE_BUFFER_CHARS = 8 * 1024 * 1024;

function reportRendererError(source, errOrMsg, detail) {
  const msg = errOrMsg instanceof Error ? errOrMsg.message : String(errOrMsg || 'unknown error');
  const stack = errOrMsg instanceof Error ? (errOrMsg.stack || '') : String(detail || '');
  try {
    console.error(`[modesty-renderer:${source}] ${msg}`, stack || '');
  } catch {}
  try {
    window.modestyDesktop?.logError?.(source, msg, stack);
  } catch {}
}

window.addEventListener('error', (event) => {
  reportRendererError(
    'window.error',
    event.error || event.message || 'Uncaught renderer error',
    event.filename ? `${event.filename}:${event.lineno}:${event.colno}` : ''
  );
});

window.addEventListener('unhandledrejection', (event) => {
  reportRendererError('unhandledrejection', event.reason || 'Unhandled promise rejection');
});

function copyToClipboard(text, onOk) {
  if (!navigator.clipboard?.writeText) {
    showToast('Clipboard unavailable in this context.', 'warn');
    return;
  }
  navigator.clipboard.writeText(String(text ?? '')).then(
    () => { if (typeof onOk === 'function') onOk(); },
    () => { showToast('Could not copy to clipboard.', 'warn'); }
  );
}

function unescapeBasicEntities(str) {
  return String(str || '')
    .replace(/&quot;/g, '"')
    .replace(/&#39;/g, "'")
    .replace(/&amp;/g, '&');
}

function parseSseDataPayload(frame) {
  const dataLines = [];
  for (const line of frame.split('\n')) {
    if (!line || line.startsWith(':')) continue;
    if (line === 'data' || line.startsWith('data:')) {
      let val = line.length > 5 ? line.slice(5) : '';
      if (val.startsWith(' ')) val = val.slice(1);
      dataLines.push(val);
    }
  }
  return dataLines.length ? dataLines.join('\n') : null;
}

const VALID_THEMES = ['rack', 'barbatos', 'tekkadan', 'nocturne', 'nocturne-paper', 'instrument', 'oled', 'glassos', 'glassos-light', 'fireside', 'obsidian', 'matcha', 'twilight', 'daylight', 'synthwave'];

const VIEW_TITLES = {
  chat: 'Chat',
  memory: 'Memory',
  gateways: 'Channels',
  approvals: 'Approvals',
  rsi: 'Briefing',
  audit: 'Activity Log',
  plugins: 'Connectors & Keys',
  settings: 'Settings',
};

function isAsciiHeaderValue(val) {
  return typeof val === 'string' && val.length > 0 && /^[\x20-\x7e]+$/.test(val);
}

function buildCreateSessionInit() {
  if (!CLIENT_ORIGIN) return { method: 'POST' };
  return {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ origin: CLIENT_ORIGIN }),
  };
}

function buildHeaders(extra) {
  const headers = Object.assign({}, extra || {});
  if (API_TOKEN && !headers.Authorization) {
    headers.Authorization = `Bearer ${API_TOKEN}`;
  }
  if (CSRF_TOKEN && !headers['X-CSRF-Token']) {
    headers['X-CSRF-Token'] = CSRF_TOKEN;
  }
  if (isAsciiHeaderValue(CLIENT_ORIGIN) && !headers['X-Modesty-Client']) {
    headers['X-Modesty-Client'] = CLIENT_ORIGIN;
  }
  const activeScope = window.StudioModules?.ScopeFrame?.getActive?.();
  if (activeScope?.name && !headers['X-Basalt-Scope']) {
    headers['X-Basalt-Scope'] = activeScope.name;
  }
  return headers;
}

function apiFetch(path, opts) {
  const url = /^https?:\/\//i.test(path) ? path : `${API}${path}`;
  const initOpts = Object.assign({}, opts || {});
  initOpts.headers = buildHeaders(initOpts.headers);
  return fetch(url, initOpts);
}

const SSE_CLIENT_STALL_MS = 45000;

function readChunkWithStallWatchdog(reader, stallMs = SSE_CLIENT_STALL_MS) {
  let timer = null;
  return new Promise((resolve, reject) => {
    timer = setTimeout(() => {
      timer = null;
      const err = new Error(`Stream stalled for ${Math.round(stallMs / 1000)}s without keepalive`);
      err.name = 'StreamStallError';
      try { reader.cancel().catch(() => {}); } catch {}
      reject(err);
    }, stallMs);
    reader.read().then(
      (res) => {
        if (timer) { clearTimeout(timer); timer = null; }
        resolve(res);
      },
      (err) => {
        if (timer) { clearTimeout(timer); timer = null; }
        reject(err);
      }
    );
  });
}

async function apiStreamFetch(path, opts = {}) {
  const canUseDesktopStream =
    typeof window !== 'undefined' &&
    typeof window.modestyDesktop?.openStream === 'function' &&
    typeof path === 'string' &&
    path.startsWith('/api/');
  if (!canUseDesktopStream) {
    return apiFetch(path, opts);
  }

  const signal = opts.signal;
  if (signal?.aborted) {
    const abortErr = new Error('The operation was aborted.');
    abortErr.name = 'AbortError';
    throw abortErr;
  }

  const headers = buildHeaders(opts.headers);
  let controllerRef = null;
  let closed = false;
  let streamHandle = null;
  const queued = [];

  const body = new ReadableStream({
    start(controller) {
      controllerRef = controller;
      while (queued.length > 0) {
        controller.enqueue(queued.shift());
      }
    },
    cancel() {
      closed = true;
      streamHandle?.abort?.();
    },
  });

  const onAbort = () => {
    if (closed) return;
    closed = true;
    streamHandle?.abort?.();
    try {
      const abortErr = new Error('The operation was aborted.');
      abortErr.name = 'AbortError';
      controllerRef?.error(abortErr);
    } catch {}
  };
  signal?.addEventListener('abort', onAbort, { once: true });

  try {
    streamHandle = await window.modestyDesktop.openStream(
      {
        path,
        method: opts.method || 'POST',
        headers,
        body: opts.body != null ? String(opts.body) : null,
      },
      {
        onChunk(chunk) {
          if (closed) return;
          const bytes = chunk instanceof Uint8Array ? chunk : new Uint8Array(chunk);
          if (controllerRef) {
            try { controllerRef.enqueue(bytes); } catch {}
          } else {
            queued.push(bytes);
          }
        },
        onEnd() {
          signal?.removeEventListener('abort', onAbort);
          if (closed) return;
          closed = true;
          try { controllerRef?.close(); } catch {}
        },
        onError(message) {
          signal?.removeEventListener('abort', onAbort);
          if (closed) return;
          closed = true;
          try { controllerRef?.error(new Error(message || 'Stream error')); } catch {}
        },
      }
    );
  } catch (err) {
    signal?.removeEventListener('abort', onAbort);
    throw err;
  }

  if (signal?.aborted) {
    onAbort();
    const abortErr = new Error('The operation was aborted.');
    abortErr.name = 'AbortError';
    throw abortErr;
  }

  return {
    ok: streamHandle.ok,
    status: streamHandle.status,
    body,
    async text() {
      const reader = body.getReader();
      const dec = new TextDecoder();
      let out = '';
      while (true) {
        const { done, value } = await reader.read();
        if (done) break;
        out += dec.decode(value, { stream: true });
      }
      out += dec.decode();
      return out;
    },
  };
}

/* ── Studio Event Bus & Ephemeral Calm Toasts ───────────────────────────── */

const studioListeners = new Map();
function studioOn(event, fn) {
  if (!studioListeners.has(event)) studioListeners.set(event, new Set());
  studioListeners.get(event).add(fn);
}
function studioEmit(event, payload) {
  const set = studioListeners.get(event);
  if (!set) return;
  for (const fn of set) {
    try {
      fn(payload);
    } catch (err) {
      reportRendererError(`studioEmit:${event}`, err);
    }
  }
}

function showToast(message, kind = 'info') {
  const stack = $('#studio-toast-stack');
  if (!stack || !message) return;
  const el = document.createElement('div');
  el.className = `studio-toast ${kind}`;
  el.textContent = message;
  stack.appendChild(el);
  requestAnimationFrame(() => el.classList.add('visible'));
  setTimeout(() => {
    el.classList.remove('visible');
    setTimeout(() => el.remove(), 220);
  }, 3600);
}

/* ── Adaptive Split-Canvas Inspector (Ctrl+\) ───────────────────────────── */

const splitState = {
  open: false,
  tab: 'screen', // screen | steps | inside | provenance
  title: 'Inspector',
  subtitle: 'Diffs, previews, steps, and provenance',
  kind: 'empty', // empty | diff | compare | html | image | markdown | melange-screen | terminal
  diff: '',
  html: '',
  image: '',
  markdown: '',
  screenText: '',
  compareA: null,
  compareB: null,
  steps: [],
  currentStep: 0,
  notes: [],
  tree: null,
  provenance: null,
  houseRules: [],
  onApplyDiff: null,
  terminalTaskId: null,
  terminalRunning: false,
  onRefreshTerminal: null,
};

function renderDiffLines(diffText) {
  const lines = String(diffText || '').replace(/\r\n/g, '\n').split('\n');
  return lines.map((line) => {
    let cls = 'diff-ctx';
    if (line.startsWith('+++') || line.startsWith('---')) cls = 'diff-file';
    else if (line.startsWith('@@')) cls = 'diff-hunk';
    else if (line.startsWith('+')) cls = 'diff-add';
    else if (line.startsWith('-')) cls = 'diff-del';
    return `<div class="diff-line ${cls}">${escHtml(line || ' ')}</div>`;
  }).join('');
}

function renderSplitCanvas() {
  const stage = $('#chat-stage');
  const pane = $('#split-inspector');
  const toggleBtn = $('#split-toggle-btn');
  if (!stage || !pane) return;

  stage.classList.toggle('split-open', splitState.open);
  pane.classList.toggle('hidden', !splitState.open);
  toggleBtn?.classList.toggle('active', splitState.open);
  toggleBtn?.setAttribute('aria-pressed', splitState.open ? 'true' : 'false');
  if (!splitState.open) return;

  if ($('#split-title')) $('#split-title').textContent = splitState.title || 'Inspector';
  if ($('#split-subtitle')) $('#split-subtitle').textContent = splitState.subtitle || '';

  $$('#split-tabs .split-tab').forEach((btn) => {
    const isAct = btn.dataset.splitTab === splitState.tab;
    btn.classList.toggle('active', isAct);
    btn.setAttribute('aria-selected', isAct ? 'true' : 'false');
  });

  const body = $('#split-inspector-body');
  if (!body) return;

  body.classList.toggle('split-body--flush', splitState.tab === 'build-watch');
  pane.classList.toggle('split-mode-preview', splitState.tab === 'build-watch');

  if (splitState.tab === 'screen') {
    if (splitState.kind === 'diff' && splitState.diff) {
      body.innerHTML = `
        <div class="split-toolbar">
          <span class="split-kind-pill">Unified Diff</span>
          <div class="split-toolbar-btns">
            <button type="button" class="btn-ghost btn-xs" id="split-copy-diff">Copy Diff</button>
            ${splitState.onApplyDiff ? '<button type="button" class="btn-primary btn-xs" id="split-apply-diff">Apply Verified Diff</button>' : ''}
          </div>
        </div>
        <div class="split-diff-view">${renderDiffLines(splitState.diff)}</div>
      `;
      $('#split-copy-diff').onclick = () => {
        copyToClipboard(splitState.diff, () => showToast('Diff copied to clipboard.', 'ok'));
      };
      if (splitState.onApplyDiff && $('#split-apply-diff')) {
        $('#split-apply-diff').onclick = () => splitState.onApplyDiff();
      }
    } else if (splitState.kind === 'compare' && splitState.compareA && splitState.compareB) {
      const a = splitState.compareA;
      const b = splitState.compareB;
      body.innerHTML = `
        <div class="split-toolbar">
          <span class="split-kind-pill">Side-by-Side Ghost Comparison</span>
          <div class="split-toolbar-btns">
            ${splitState.onApplyDiff ? '<button type="button" class="btn-primary btn-xs" id="split-apply-diff">Apply Winner Diff</button>' : ''}
          </div>
        </div>
        <div class="split-compare-grid">
          <div class="split-compare-col ${a.passed ? 'passed' : 'folded'}">
            <div class="split-compare-head"><strong>${escHtml(a.label)}</strong><span>${escHtml(a.summary || '')}</span></div>
            <div class="split-diff-view">${renderDiffLines(a.diff)}</div>
          </div>
          <div class="split-compare-col ${b.passed ? 'passed' : 'folded'}">
            <div class="split-compare-head"><strong>${escHtml(b.label)}</strong><span>${escHtml(b.summary || '')}</span></div>
            <div class="split-diff-view">${renderDiffLines(b.diff)}</div>
          </div>
        </div>
      `;
      if (splitState.onApplyDiff && $('#split-apply-diff')) {
        $('#split-apply-diff').onclick = () => splitState.onApplyDiff();
      }
    } else if (splitState.kind === 'html' && splitState.html) {
      const fid = 'split_html_' + (++frameSeq);
      const srcdoc = buildSandboxedSrcdoc(splitState.html, fid, /^\s*<svg/i.test(splitState.html));
      body.innerHTML = `
        <div class="split-toolbar">
          <span class="split-kind-pill">Sandboxed Preview</span>
          <button type="button" class="btn-ghost btn-xs" id="split-copy-html">Copy Source</button>
        </div>
        <iframe class="split-html-frame" id="frame_${fid}" sandbox="allow-scripts" srcdoc="${escAttr(srcdoc)}"></iframe>
      `;
      $('#split-copy-html').onclick = () => {
        copyToClipboard(splitState.html, () => showToast('Preview source copied.', 'ok'));
      };
    } else if (splitState.kind === 'image' && splitState.image) {
      body.innerHTML = `
        <div class="split-toolbar"><span class="split-kind-pill">Image Preview</span></div>
        <div class="split-img-wrap"><img src="${escAttr(resolveAssetSrc(splitState.image))}" alt="${escAttr(splitState.title)}" /></div>
      `;
    } else if (splitState.kind === 'melange-screen') {
      body.innerHTML = `
        <div class="split-toolbar">
          <span class="split-kind-pill">Re-drawn from the recording</span>
        </div>
        <pre class="split-melange-screen">${escHtml(splitState.screenText || '(Empty screen at this step)')}</pre>
      `;
    } else if (splitState.kind === 'terminal') {
      const prevPre = $('#split-terminal-log');
      const wasNearBottom = !prevPre || (prevPre.scrollHeight - prevPre.scrollTop - prevPre.clientHeight < 48);
      body.innerHTML = `
        <div class="split-toolbar">
          <span class="split-kind-pill">${splitState.terminalRunning ? 'Live Task Output' : 'Task Output'}</span>
          <div class="split-toolbar-btns">
            ${splitState.onRefreshTerminal ? '<button type="button" class="btn-ghost btn-xs" id="split-refresh-term">Refresh</button>' : ''}
            <button type="button" class="btn-ghost btn-xs" id="split-copy-term">Copy Log</button>
          </div>
        </div>
        <pre class="split-terminal-log" id="split-terminal-log">${escHtml(splitState.screenText || '(No output emitted yet)')}</pre>
      `;
      const termPre = $('#split-terminal-log');
      if (termPre && wasNearBottom) {
        termPre.scrollTop = termPre.scrollHeight;
      }
      if ($('#split-copy-term')) {
        $('#split-copy-term').onclick = () => {
          copyToClipboard(splitState.screenText || '', () => showToast('Task log copied to clipboard.', 'ok'));
        };
      }
      if (splitState.onRefreshTerminal && $('#split-refresh-term')) {
        $('#split-refresh-term').onclick = () => splitState.onRefreshTerminal();
      }
    } else if (splitState.kind === 'subagent') {
      window.StudioModules?.SubagentsPanel?.renderSideWatcher?.(body);
    } else if (splitState.kind === 'markdown' && splitState.markdown) {
      body.innerHTML = `<div class="split-md md">${renderMarkdown(splitState.markdown, false)}</div>`;
    } else {
      body.innerHTML = `
        <div class="split-empty">
          <div class="split-empty-title">Inspector Stage</div>
          <p>Inspect any code diff, <code>/preview</code> artifact, Ghost Race branch, Sentinel Case, or Melange step here side-by-side with chat.</p>
        </div>
      `;
    }
  } else if (splitState.tab === 'build-watch') {
    window.StudioModules?.BuildWatchPanel?.renderInto?.(body);
  } else if (splitState.tab === 'steps') {
    const steps = splitState.steps.length ? splitState.steps : lastTurnSteps;
    if (!steps.length) {
      body.innerHTML = '<div class="split-empty"><p>No steps recorded in this view yet. Run a turn or open the Melange Recording Ribbon (<code>Ctrl+R</code>).</p></div>';
    } else {
      const notesByStep = new Map();
      for (const n of splitState.notes || []) {
        const k = Number(n.at_event || n.step || 0);
        if (!notesByStep.has(k)) notesByStep.set(k, []);
        notesByStep.get(k).push(n.text);
      }
      body.innerHTML = `<div class="split-steps-list">${steps.map((s, idx) => {
        const stepNum = s.index ?? idx + 1;
        const isCurrent = stepNum === splitState.currentStep;
        const stepNotes = notesByStep.get(stepNum) || [];
        return `
          <div class="split-step-row ${isCurrent ? 'current' : ''}">
            <div class="split-step-head">
              <span class="split-step-num">Step ${escHtml(stepNum)}</span>
              <span class="split-step-kind">${escHtml(s.kind || s.tool || 'step')}</span>
              ${s.ms != null ? `<span class="split-step-ms">${Number(s.ms).toFixed(1)}ms</span>` : ''}
            </div>
            <div class="split-step-desc">${escHtml(s.summary || s.label || '')}</div>
            ${stepNotes.map((nt) => `<div class="split-step-note">📝 ${escHtml(nt)}</div>`).join('')}
          </div>
        `;
      }).join('')}</div>`;
    }
  } else if (splitState.tab === 'inside') {
    const hops = lastTurnSteps;
    if (splitState.tree) {
      body.innerHTML = `<pre class="split-melange-screen">${escHtml(JSON.stringify(splitState.tree, null, 2))}</pre>`;
    } else if (hops.length) {
      body.innerHTML = `
        <div class="split-toolbar"><span class="split-kind-pill">TIR &amp; Tool Hop Tree</span></div>
        <div class="split-steps-list">${hops.map((h, i) => `
          <div class="split-step-row">
            <div class="split-step-head">
              <span class="split-step-num">#${i + 1}</span>
              <span class="split-step-kind">${escHtml(h.tool || h.kind || 'hop')}</span>
              <span class="split-step-ms">${h.ok === false ? 'err' : 'ok'}${h.ms != null ? ` · ${Number(h.ms).toFixed(1)}ms` : ''}</span>
            </div>
            <div class="split-step-desc">${escHtml(h.summary || '')}</div>
          </div>
        `).join('')}</div>
      `;
    } else {
      body.innerHTML = '<div class="split-empty"><p>Look inside shows Melange outline parts or live step traces once a step or turn runs.</p></div>';
    }
  } else if (splitState.tab === 'provenance') {
    const prov = splitState.provenance;
    const rules = splitState.houseRules || [];
    body.innerHTML = `
      <div class="split-prov-card">
        <div class="split-prov-k">Where did this come from?</div>
        ${prov
          ? `<div class="split-prov-sentence">${escHtml(prov.sentence || '')}</div>
             ${prov.snippet ? `<div class="split-prov-snip">Selected: <code>${escHtml(prov.snippet)}</code></div>` : ''}`
          : '<div class="muted">Click <strong>Where did this come from?</strong> in the Melange Recording Ribbon (<code>Ctrl+R</code>), then click any word or number in chat or Inspector.</div>'}
      </div>
      <div class="split-prov-card">
        <div class="split-prov-k">House rules</div>
        ${rules.length
          ? rules.map((r) => {
              const broken = r.status === 'broken' || r.ok === false;
              const holding = r.status === 'holding' || r.ok === true;
              const badge = broken
                ? `<span class="rule-chip bad">Broken${r.broken_at != null ? ` at step ${escHtml(r.broken_at)}` : ''}</span>`
                : holding
                  ? '<span class="rule-chip ok">Holding ✓</span>'
                  : '<span class="rule-chip">Not checked</span>';
              return `<div class="mel-rule-row"><span>${escHtml(r.text || r.statement || r.rule || 'Rule')}</span>${badge}</div>`;
            }).join('')
          : '<div class="muted">No House rules loaded for this recording.</div>'}
      </div>
    `;
  }
}

function openSplitCanvas(opts) {
  if (window.StudioModules?.SplitChat?.isOpen?.()) {
    window.StudioModules.SplitChat.close();
  }
  splitState.open = true;
  if (opts && typeof opts === 'object') {
    if (opts.tab) splitState.tab = opts.tab;
    if (opts.title !== undefined) splitState.title = opts.title;
    if (opts.subtitle !== undefined) splitState.subtitle = opts.subtitle;
    if (opts.kind !== undefined) splitState.kind = opts.kind;
    if (opts.diff !== undefined) splitState.diff = opts.diff;
    if (opts.html !== undefined) splitState.html = opts.html;
    if (opts.image !== undefined) splitState.image = opts.image;
    if (opts.markdown !== undefined) splitState.markdown = opts.markdown;
    if (opts.screenText !== undefined) splitState.screenText = opts.screenText;
    if (opts.compareA !== undefined) splitState.compareA = opts.compareA;
    if (opts.compareB !== undefined) splitState.compareB = opts.compareB;
    if (opts.steps !== undefined) splitState.steps = opts.steps;
    if (opts.currentStep !== undefined) splitState.currentStep = opts.currentStep;
    if (opts.notes !== undefined) splitState.notes = opts.notes;
    if (opts.tree !== undefined) splitState.tree = opts.tree;
    if (opts.provenance !== undefined) splitState.provenance = opts.provenance;
    if (opts.houseRules !== undefined) splitState.houseRules = opts.houseRules;
    if (opts.onApplyDiff !== undefined) splitState.onApplyDiff = opts.onApplyDiff;
    if (opts.terminalTaskId !== undefined) splitState.terminalTaskId = opts.terminalTaskId;
    if (opts.terminalRunning !== undefined) splitState.terminalRunning = opts.terminalRunning;
    if (opts.onRefreshTerminal !== undefined) splitState.onRefreshTerminal = opts.onRefreshTerminal;
  }
  renderSplitCanvas();
  studioEmit('split:opened', splitState);
}

function closeSplitCanvas() {
  splitState.open = false;
  renderSplitCanvas();
  studioEmit('split:closed', null);
}

function toggleSplitCanvas() {
  if (splitState.open) closeSplitCanvas();
  else openSplitCanvas({});
}

function setSplitTab(tab) {
  splitState.tab = tab;
  if (tab === 'build-watch') {
    splitState.title = 'Preview Pane';
    splitState.subtitle = 'Live preview, code & diffs';
  }
  renderSplitCanvas();
  studioEmit('split:tab', tab);
}

function initSplitInspectorResizer() {
  const resizer = $('#split-inspector-resizer');
  const pane = $('#split-inspector');
  const stage = $('#chat-stage');
  if (!resizer || !pane || !stage || resizer.dataset.wired === '1') return;
  resizer.dataset.wired = '1';

  const saved = Number(localStorage.getItem('modesty_inspector_width_pct'));
  if (Number.isFinite(saved) && saved >= 24 && saved <= 78) {
    pane.style.width = `${saved}%`;
  }

  let drag = null;
  resizer.addEventListener('pointerdown', (e) => {
    if (e.button !== 0) return;
    e.preventDefault();
    const rect = stage.getBoundingClientRect();
    drag = { stageRight: rect.right, stageW: rect.width };
    resizer.classList.add('dragging');
    document.body.classList.add('is-resizing-split');
    resizer.setPointerCapture?.(e.pointerId);
  });

  resizer.addEventListener('pointermove', (e) => {
    if (!drag || !drag.stageW) return;
    const px = drag.stageRight - e.clientX;
    const pct = Math.max(24, Math.min(78, (px / drag.stageW) * 100));
    pane.style.width = `${pct.toFixed(2)}%`;
  });

  const endDrag = () => {
    if (!drag) return;
    drag = null;
    resizer.classList.remove('dragging');
    document.body.classList.remove('is-resizing-split');
    const cur = parseFloat(pane.style.width);
    if (Number.isFinite(cur)) {
      try { localStorage.setItem('modesty_inspector_width_pct', cur.toFixed(2)); } catch {}
    }
  };
  resizer.addEventListener('pointerup', endDrag);
  resizer.addEventListener('pointercancel', endDrag);
  resizer.addEventListener('dblclick', () => {
    pane.style.width = '50%';
    try { localStorage.removeItem('modesty_inspector_width_pct'); } catch {}
  });
}

function getSplitState() {
  return {
    open: splitState.open,
    tab: splitState.tab,
    kind: splitState.kind,
    terminalTaskId: splitState.terminalTaskId,
    terminalRunning: splitState.terminalRunning,
  };
}

function updateTerminalOutput(taskId, text, subtitle, running) {
  if (!splitState.open || splitState.kind !== 'terminal' || splitState.terminalTaskId !== taskId) {
    return false;
  }
  splitState.screenText = text || '(No output emitted yet)';
  if (subtitle !== undefined) splitState.subtitle = subtitle;
  if (running !== undefined) splitState.terminalRunning = Boolean(running);

  if ($('#split-subtitle') && subtitle !== undefined) {
    $('#split-subtitle').textContent = splitState.subtitle;
  }
  if (splitState.tab === 'screen') {
    const pre = $('#split-terminal-log');
    if (pre) {
      const wasNearBottom = pre.scrollHeight - pre.scrollTop - pre.clientHeight < 48;
      pre.textContent = splitState.screenText;
      if (wasNearBottom) pre.scrollTop = pre.scrollHeight;
    }
    const pill = $('#split-inspector-body .split-kind-pill');
    if (pill) {
      pill.textContent = splitState.terminalRunning ? 'Live Task Output' : 'Task Output';
    }
  }
  return true;
}

function escHtml(s) {
  return String(s ?? '')
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;')
    .replace(/'/g, '&#39;');
}

function escAttr(s) {
  return escHtml(s);
}

function resolveAssetSrc(raw) {
  const s = String(raw || '').trim();
  if (!s) return '';
  if (/^(?:javascript|vbscript|data):/i.test(s)) {
    if (/^data:image\/(?:png|jpeg|jpg|gif|webp|avif);base64,[a-zA-Z0-9+/=\s]+$/i.test(s)) {
      return s;
    }
    return '';
  }
  if (/^(https?:|file:\/\/)/i.test(s)) return s;
  if (/^\/api\//i.test(s)) return `${API}${s}`;
  if (s.startsWith('~/') && HOME_DIR) return 'file://' + encodeURI(HOME_DIR + s.slice(1));
  if (s.startsWith('/')) return 'file://' + encodeURI(s);
  if (/^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(s)) return '';
  return s;
}

/**
 * Split streaming markdown into completed, immutable top-level blocks and a live tail.
 * Never splits inside an open fenced code block, table, list, or blockquote continuation.
 */
function splitStableMarkdownBlocks(raw) {
  const text = String(raw || '').replace(/\r\n/g, '\n');
  const lines = text.split('\n');
  const blocks = [];
  let inFence = false;
  let buf = [];

  const isContinuationLine = (ln) => {
    const t = ln.trim();
    if (!t) return false;
    return (
      /^(?:[-*•](?:\s+|$)|\d+[.)]?(?:\s+|$))/.test(t) ||
      t.startsWith('|') ||
      /^>\s?/.test(t) ||
      /^\s{2,}/.test(ln)
    );
  };

  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    const trimmed = line.trim();
    if (/^```/.test(trimmed)) {
      if (!inFence) {
        if (buf.length && buf.some((l) => l.trim())) {
          blocks.push(buf.join('\n'));
          buf = [];
        }
        inFence = true;
        buf.push(line);
      } else {
        buf.push(line);
        inFence = false;
        blocks.push(buf.join('\n'));
        buf = [];
      }
      continue;
    }

    if (inFence) {
      buf.push(line);
      continue;
    }

    if (trimmed === '') {
      // Look ahead to see if a non-blank line follows to confirm this block is complete
      let nextIdx = i + 1;
      while (nextIdx < lines.length && lines[nextIdx].trim() === '') nextIdx++;
      if (nextIdx < lines.length && buf.some((l) => l.trim()) && !isContinuationLine(lines[nextIdx])) {
        blocks.push(buf.join('\n'));
        buf = [];
        continue;
      }
    }
    buf.push(line);
  }

  return {
    stable: blocks,
    tail: buf.join('\n').replace(/^\n+/, ''),
  };
}

/* ── Sandboxed HTML/SVG Preview & Markdown Renderer ─────────────────────── */

function normalizeInlineViewportUnits(html, vhPx = 6.8) {
  // Prevent runaway iframe height loops when generated HTML uses `100vh`/`60vh`
  // inside an auto-sized inline frame (e.g. `60vh` -> `408px`).
  const replaceVh = (css) =>
    css.replace(/(\d+(?:\.\d+)?)\s*[dsl]?vh\b/gi, (_m, n) => `${Math.round(parseFloat(n) * vhPx)}px`);
  return String(html || '')
    .replace(/(<style\b[^>]*>)([\s\S]*?)(<\/style>)/gi, (_m, open, body, close) => open + replaceVh(body) + close)
    .replace(/(\bstyle\s*=\s*["'])([^"']*)(["'])/gi, (_m, open, body, close) => open + replaceVh(body) + close);
}

function buildSandboxedSrcdoc(htmlCode, frameId, isSvg) {
  const cs = typeof getComputedStyle === 'function' ? getComputedStyle(document.documentElement) : null;
  const fg = (cs?.getPropertyValue('--text') || '#efe6dd').trim() || '#efe6dd';
  const accent = (cs?.getPropertyValue('--accent') || '#e09b52').trim() || '#e09b52';
  const border = (cs?.getPropertyValue('--border') || 'rgba(255,255,255,0.12)').trim() || 'rgba(255,255,255,0.12)';
  const resizeScript = `<script>
(function(){
  var id = ${JSON.stringify(frameId)};
  var last = 0;
  var posts = 0;
  function measure(){
    var b = document.body;
    if (!b) return 0;
    var h = Math.ceil(b.getBoundingClientRect().height);
    var sh = b.scrollHeight || 0;
    return Math.max(h, sh);
  }
  function send(){
    if (posts > 40) return;
    var h = measure();
    if (h > 0 && Math.abs(h - last) > 2) {
      last = h;
      posts++;
      parent.postMessage({ __modestyFrameId: id, height: h }, '*');
    }
  }
  window.addEventListener('load', send);
  window.addEventListener('resize', function(){ posts = Math.min(posts, 30); send(); });
  if (typeof ResizeObserver !== 'undefined' && document.body) {
    new ResizeObserver(send).observe(document.body);
  }
  if (typeof MutationObserver !== 'undefined' && document.body) {
    new MutationObserver(send).observe(document.body, { childList: true, subtree: true });
  }
  setTimeout(send, 40);
  setTimeout(send, 180);
  setTimeout(send, 480);
})();
<` + `/script>`;

  const innerCsp = `<meta http-equiv="Content-Security-Policy" content="default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data: blob:; font-src data:;">`;
  const trimmed = normalizeInlineViewportUnits(String(htmlCode || '').trim(), 6.8);
  if (isSvg && !/^<!doctype|<html/i.test(trimmed)) {
    return `<!doctype html><html><head><meta charset="utf-8">${innerCsp}<style>html,body{margin:0;padding:4px 0;background:transparent;color:${fg};display:flex;justify-content:center;align-items:center;font-family:Inter,system-ui,sans-serif;overflow:hidden;}svg{max-width:100%;height:auto;display:block;}</style></head><body>${trimmed}${resizeScript}</body></html>`;
  }
  if (/^<!doctype|<html/i.test(trimmed)) {
    const flowCss = `<style>html,body{overflow-x:hidden;height:auto!important;min-height:0!important;}</style>`;
    let doc = trimmed;
    if (/<head\b[^>]*>/i.test(doc)) {
      doc = doc.replace(/<head\b[^>]*>/i, (m) => m + innerCsp);
    } else if (/<html\b[^>]*>/i.test(doc)) {
      doc = doc.replace(/<html\b[^>]*>/i, (m) => `${m}<head>${innerCsp}</head>`);
    } else {
      doc = innerCsp + doc;
    }
    doc = /<\/head>/i.test(doc) ? doc.replace(/<\/head>/i, flowCss + '</head>') : flowCss + doc;
    if (/<\/body>/i.test(doc)) {
      return doc.replace(/<\/body>/i, resizeScript + '</body>');
    }
    return doc + resizeScript;
  }
  return `<!doctype html><html><head><meta charset="utf-8">${innerCsp}<style>html,body{margin:0;padding:2px 0;background:transparent;color:${fg};font-family:Inter,-apple-system,Segoe UI,sans-serif;line-height:1.55;overflow:hidden;height:auto!important;}a{color:${accent};}table{border-collapse:collapse;width:100%;}th,td{border:1px solid ${border};padding:6px 10px;text-align:left;}img,svg,canvas{max-width:100%;height:auto;}</style></head><body>${trimmed}${resizeScript}</body></html>`;
}

function renderHtmlCard(lang, code, streaming) {
  const id = 'html_' + (++frameSeq) + '_' + Math.random().toString(36).slice(2, 6);
  const isSvg = lang.toLowerCase() === 'svg';
  const label = isSvg ? 'SVG' : 'HTML';
  if (streaming) {
    return `<div class="html-card seamless-artifact is-streaming"><div class="artifact-streaming-bar"><span class="html-pill">${label}</span><span class="muted">Rendering live…</span></div><pre class="html-source-pre"><code class="language-${isSvg ? 'svg' : 'html'}">${escHtml(code)}</code></pre></div>`;
  }
  const srcdoc = buildSandboxedSrcdoc(code, id, isSvg);
  return `<div class="html-card seamless-artifact" data-html-card="${id}">
    <div class="artifact-float-tools" role="toolbar" aria-label="${label} artifact actions">
      <button type="button" class="html-tab active" data-mode="preview" data-target="${id}">View</button>
      <button type="button" class="html-tab" data-mode="source" data-target="${id}">Source</button>
      <button type="button" class="html-action" data-split-html="${id}" title="Open in Inspector">Inspector</button>
      <button type="button" class="copy-btn" data-copy="src_${id}">Copy</button>
    </div>
    <div class="html-preview-pane" id="prev_${id}">
      <iframe class="html-frame" id="frame_${id}" sandbox="allow-scripts" scrolling="no" srcdoc="${escAttr(srcdoc)}"></iframe>
    </div>
    <div class="html-source-pane hidden" id="srcwrap_${id}">
      <pre><code id="src_${id}" class="language-${isSvg ? 'svg' : 'html'}">${escHtml(code)}</code></pre>
    </div>
  </div>`;
}

function highlightCode(code, lang) {
  let s = escHtml(String(code ?? '').replace(/\u0000/g, ''));
  const l = String(lang || '').toLowerCase();
  if (!['rust', 'rs', 'python', 'py', 'js', 'javascript', 'ts', 'typescript', 'bash', 'sh', 'json', 'toml', 'sql', 'css'].includes(l)) {
    return s;
  }
  const tokens = [];
  const stash = (cls, match) => {
    const idx = tokens.length;
    tokens.push(`<span class="tok-${cls}">${match}</span>`);
    return `\u0000TOK${idx}\u0000`;
  };
  if (['python', 'py', 'bash', 'sh', 'toml'].includes(l)) {
    s = s.replace(/(#[^\n]*)/g, (m) => stash('com', m));
  } else if (['rust', 'rs', 'js', 'javascript', 'ts', 'typescript', 'css'].includes(l)) {
    s = s.replace(/(\/\/[^\n]*|\/\*[\s\S]*?\*\/)/g, (m) => stash('com', m));
  } else if (l === 'sql') {
    s = s.replace(/(--[^\n]*)/g, (m) => stash('com', m));
  }
  s = s.replace(/(&quot;(?:\\.|[^&]|&(?!quot;))*?&quot;|&#39;(?:\\.|[^&]|&(?!#39;))*?&#39;|"(?:\\.|[^"\n])*"|'(?:\\.|[^'\n])*')/g, (m) => stash('str', m));
  if (l === 'json') {
    s = s.replace(/\b(true|false|null)\b/g, (m) => stash('kw', m));
  } else {
    s = s.replace(/\b(fn|let|mut|pub|struct|enum|impl|async|await|match|if|else|for|while|loop|return|use|mod|const|type|trait|where|def|class|import|from|try|except|finally|with|as|pass|raise|yield|lambda|None|True|False|function|var|export|default|new|throw|catch|SELECT|FROM|WHERE|INSERT|INTO|UPDATE|DELETE|CREATE|TABLE|ORDER|BY|GROUP|JOIN|LEFT|LIMIT|true|false|null|undefined)\b/g, (m) => stash('kw', m));
  }
  s = s.replace(/\b(\d+(?:\.\d+)?)\b/g, (m) => stash('num', m));
  return s.replace(/\u0000TOK(\d+)\u0000/g, (_m, i) => tokens[Number(i)]);
}

function renderMarkdown(raw, streaming = false) {
  let text = String(raw || '').replace(/\r\n/g, '\n');
  if (!streaming && !text.includes('```')) {
    if (/^\s*(?:<!doctype\s+html|<html[\s>])/i.test(text)) {
      return renderHtmlCard('html', text, false);
    }
    text = text.replace(/(<svg[\s\S]*?<\/svg>)/gi, '\n```svg\n$1\n```\n');
  }

  let trailingFenceHtml = '';
  const openFenceMatch = streaming ? text.match(/```([a-zA-Z0-9_+-]*)[ \t]*\n([\s\S]*)$/) : null;
  if (openFenceMatch && (text.match(/```/g) || []).length % 2 === 1) {
    text = text.slice(0, openFenceMatch.index);
    const flang = (openFenceMatch[1] || 'text').toLowerCase();
    const fcode = openFenceMatch[2] || '';
    if (flang === 'html' || flang === 'htm' || flang === 'svg') {
      trailingFenceHtml = renderHtmlCard(flang, fcode, true);
    } else {
      trailingFenceHtml = `<div class="code-wrap"><div class="code-head"><span>${escHtml(flang)}</span></div><pre><code class="language-${escAttr(flang || 'text')}">${highlightCode(fcode, flang)}</code></pre></div>`;
    }
  }

  const parts = text.split(/```([a-zA-Z0-9_+-]*)[ \t]*\n([\s\S]*?)```/g);
  let html = '';
  for (let i = 0; i < parts.length; i += 3) {
    html += renderProse(parts[i] || '');
    if (i + 2 < parts.length) {
      const lang = (parts[i + 1] || 'text').trim();
      const langLow = lang.toLowerCase();
      const code = (parts[i + 2] || '').replace(/\n$/, '');
      if (langLow === 'html' || langLow === 'htm' || langLow === 'svg') {
        html += renderHtmlCard(langLow, code, false);
      } else {
        const id = 'code_' + Math.random().toString(36).slice(2, 9);
        const inspectBtn = langLow === 'diff'
          ? `<button class="html-action" data-inspect-diff="${id}">Inspector</button>`
          : '';
        html += `<div class="code-wrap"><div class="code-head"><span>${escHtml(lang || 'text')}</span><div class="code-head-btns">${inspectBtn}<button class="copy-btn" data-copy="${id}">Copy</button></div></div><pre><code id="${id}" class="language-${escAttr(langLow || 'text')}">${highlightCode(code, langLow)}</code></pre></div>`;
      }
    }
  }
  return (html + trailingFenceHtml) || '<p></p>';
}

function isBlockStart(lines, i) {
  const line = lines[i];
  const t = line.trim();
  if (!t) return true;
  if (/^#{1,4}\s+/.test(t)) return true;
  if (/^(?:---+|\*\*\*+|___+)$/.test(t)) return true;
  if (/^>\s?/.test(t)) return true;
  if (/^\s*[-*•]\s+/.test(line)) return true;
  if (/^\s*\d+[.)]\s+/.test(line)) return true;
  if (/^!\[([^\]]*)\]\(([^)]+)\)$/.test(t)) return true;
  if (t.startsWith('|') && i + 1 < lines.length && /^\s*\|?[\s:-]+\|[\s|:-]+\s*$/.test(lines[i + 1])) return true;
  return false;
}

function renderProse(text) {
  const lines = text.split('\n');
  let out = '';
  let i = 0;

  while (i < lines.length) {
    const line = lines[i].trimEnd();
    const trimmed = line.trim();
    if (!trimmed) { i++; continue; }

    if (/^(?:---+|\*\*\*+|___+)$/.test(trimmed)) {
      out += '<hr />';
      i++;
      continue;
    }

    const hMatch = trimmed.match(/^(#{1,4})\s+(.*)$/);
    if (hMatch) {
      const lvl = hMatch[1].length;
      out += `<h${lvl}>${inlineMd(hMatch[2])}</h${lvl}>`;
      i++;
      continue;
    }

    if (
      trimmed.startsWith('|') &&
      i + 1 < lines.length &&
      /^\s*\|?[\s:-]+\|[\s|:-]+\s*$/.test(lines[i + 1])
    ) {
      const parseRow = (r) => r.trim().replace(/^\|/, '').replace(/\|$/, '').split('|').map((c) => c.trim());
      const headers = parseRow(line);
      const aligns = parseRow(lines[i + 1]).map((sep) => {
        if (sep.startsWith(':') && sep.endsWith(':')) return 'center';
        if (sep.endsWith(':')) return 'right';
        return 'left';
      });
      i += 2;
      out += '<div class="table-wrap"><table><thead><tr>' +
        headers.map((h, idx) => `<th style="text-align:${aligns[idx] || 'left'}">${inlineMd(h)}</th>`).join('') +
        '</tr></thead><tbody>';
      while (i < lines.length && lines[i].trim().startsWith('|')) {
        const cells = parseRow(lines[i]);
        out += '<tr>' + headers.map((_h, idx) => `<td style="text-align:${aligns[idx] || 'left'}">${inlineMd(cells[idx] ?? '')}</td>`).join('') + '</tr>';
        i++;
      }
      out += '</tbody></table></div>';
      continue;
    }

    const imgMatch = trimmed.match(/^!\[([^\]]*)\]\(([^)]+)\)$/);
    if (imgMatch) {
      const alt = imgMatch[1] || 'Image';
      const src = resolveAssetSrc(imgMatch[2]);
      out += `<figure class="inline-img-card"><img class="inline-img" src="${escAttr(src)}" alt="${escAttr(alt)}" data-fullsrc="${escAttr(src)}" data-caption="${escAttr(alt)}" loading="lazy" />${alt ? `<figcaption>${escHtml(alt)}</figcaption>` : ''}</figure>`;
      i++;
      continue;
    }

    if (/^>\s?/.test(trimmed)) {
      const bqLines = [];
      while (i < lines.length && /^>\s?/.test(lines[i].trim())) {
        bqLines.push(lines[i].trim().replace(/^>\s?/, ''));
        i++;
      }
      out += `<blockquote>${renderProse(bqLines.join('\n'))}</blockquote>`;
      continue;
    }

    const listMatch = line.match(/^(\s*)(?:([-*•])|(\d+)[.)])\s+(.*)$/);
    if (listMatch) {
      const tag = listMatch[3] ? 'ol' : 'ul';
      const baseIndent = listMatch[1].length;
      out += `<${tag}>`;
      while (i < lines.length) {
        const cur = lines[i].trimEnd();
        const m = cur.match(/^(\s*)(?:([-*•])|(\d+)[.)])\s+(.*)$/);
        if (!m) break;
        const curTag = m[3] ? 'ol' : 'ul';
        const indent = m[1].length;
        if (indent < baseIndent || (indent === baseIndent && curTag !== tag)) break;

        if (indent > baseIndent) {
          const subLines = [];
          while (i < lines.length) {
            const sl = lines[i].trimEnd();
            const sm = sl.match(/^(\s*)(?:[-*•]|\d+[.)])\s+/);
            if (sm && sm[1].length > baseIndent) {
              subLines.push(sl.slice(indent));
              i++;
            } else {
              break;
            }
          }
          if (out.endsWith('</li>')) {
            out = out.slice(0, -5) + renderProse(subLines.join('\n')) + '</li>';
          } else {
            out += renderProse(subLines.join('\n'));
          }
          continue;
        }

        let itemBody = m[4];
        i++;
        while (i < lines.length) {
          const nxt = lines[i].trimEnd();
          if (!nxt.trim() || /^\s*(?:[-*•]|\d+[.)])\s+/.test(nxt)) break;
          if (/^\s{2,}/.test(nxt)) {
            itemBody += ' ' + nxt.trim();
            i++;
          } else {
            break;
          }
        }
        const cb = itemBody.match(/^\[([ xX])\]\s+(.*)$/);
        if (cb) {
          const checked = cb[1].toLowerCase() === 'x';
          out += `<li class="task-li"><span class="task-box ${checked ? 'checked' : ''}">${checked ? '✓' : ''}</span><span>${inlineMd(cb[2])}</span></li>`;
        } else {
          out += `<li>${inlineMd(itemBody)}</li>`;
        }
      }
      out += `</${tag}>`;
      continue;
    }

    const paraLines = [];
    while (i < lines.length) {
      const cur = lines[i].trimEnd();
      if (paraLines.length > 0 && isBlockStart(lines, i)) break;
      paraLines.push(cur.trim());
      i++;
    }
    out += `<p>${paraLines.map((pl) => inlineMd(pl)).join('<br />')}</p>`;
  }

  return out;
}

const INLINE_HTML_TAGS = new Set([
  'b', 'strong', 'em', 'i', 'u', 's', 'del', 'mark', 'small',
  'sub', 'sup', 'code', 'span', 'kbd', 'abbr', 'q'
]);

const SAFE_INLINE_CLASSES = new Set([
  'badge', 'pill', 'tag', 'muted', 'dim', 'accent', 'ok', 'warn', 'err'
]);

function allowInlineHtml(s) {
  // Strip SOH (\u0001) bytes before sentinel substitution so caller-owned NUL sentinels (e.g. \u0000CODE0\u0000) survive.
  const slots = [];
  const withSlots = String(s ?? '').replace(/\u0001/g, '').replace(
    /<\/?([a-zA-Z][a-zA-Z0-9]*)(?:\s[^>]*)?>/g,
    (match, tag) => {
      const t = tag.toLowerCase();
      if (!INLINE_HTML_TAGS.has(t)) return match;
      // Strip any attributes except safe text style / allowlisted badge classes on span/mark.
      const isClose = match.startsWith('</');
      let safe = isClose ? `</${t}>` : `<${t}>`;
      if (!isClose && (t === 'span' || t === 'mark')) {
        const styleMatch = match.match(/style="([^"]*)"/i);
        const clsMatch = match.match(/class="([^"]*)"/i);
        const safeStyle = styleMatch ? safeStyleAttr(styleMatch[1]) : '';
        const safeCls = clsMatch
          ? clsMatch[1]
              .split(/\s+/)
              .map((c) => c.trim())
              .filter((c) => SAFE_INLINE_CLASSES.has(c))
              .join(' ')
          : '';
        const attrs = [];
        if (safeStyle) attrs.push(`style="${safeStyle}"`);
        if (safeCls) attrs.push(`class="${safeCls}"`);
        safe = attrs.length ? `<${t} ${attrs.join(' ')}>` : `<${t}>`;
      }
      slots.push(safe);
      return `\u0001HTML${slots.length - 1}\u0001`;
    }
  );
  const escaped = escHtml(withSlots);
  return escaped.replace(/\u0001HTML(\d+)\u0001/g, (_m, i) => slots[Number(i)]);
}

function safeStyleAttr(style) {
  // Only allow safe inline text styling; block layout/overlay spoofing, url(), expression(), @import, javascript:.
  return String(style)
    .split(';')
    .map((decl) => decl.trim())
    .filter((decl) => /^(color|font-weight|font-style|text-decoration|opacity)\s*:/i.test(decl))
    .filter((decl) => !/(?:url\s*\(|expression\s*\(|@import|javascript:|behavior\s*:)/i.test(decl))
    .map((decl) => decl.replace(/[^a-zA-Z0-9\s:;#%.,()_-]/g, ''))
    .filter(Boolean)
    .join('; ')
    .slice(0, 200);
}

function inlineMd(s) {
  const codeSlots = [];
  const codeRawSlots = [];
  const cleanInput = String(s ?? '').replace(/\u0000/g, '');
  const withCodeSlots = cleanInput.replace(/`([^`\n]+)`/g, (_m, inner) => {
    const idx = codeSlots.length;
    codeRawSlots.push(inner);
    codeSlots.push(`<code>${escHtml(inner)}</code>`);
    return `\u0000CODE${idx}\u0000`;
  });
  const restoreRawCode = (str) =>
    String(str ?? '').replace(/\u0000CODE(\d+)\u0000/g, (_m, i) => codeRawSlots[Number(i)] ?? '');
  let e = allowInlineHtml(withCodeSlots);

  e = e.replace(/!\[([^\]]*)\]\(([^)]+)\)/g, (_m, alt, rawSrc) => {
    const cleanSrc = unescapeBasicEntities(restoreRawCode(rawSrc));
    const cleanAlt = unescapeBasicEntities(restoreRawCode(alt));
    const src = resolveAssetSrc(cleanSrc);
    return `<img class="inline-img inline-img-sm" src="${escAttr(src)}" alt="${escAttr(cleanAlt)}" data-fullsrc="${escAttr(src)}" data-caption="${escAttr(cleanAlt)}" loading="lazy" />`;
  });

  e = e.replace(/\[([^\]]+)\]\(([^)]+)\)/g, (_m, label, rawUrl) => {
    const cleanUrl = unescapeBasicEntities(restoreRawCode(rawUrl));
    const isLocalHtml = /\.(html?|svg)$/i.test(cleanUrl) && !/^https?:\/\//i.test(cleanUrl);
    const previewBtn = isLocalHtml
      ? ` <button class="inline-preview-btn" data-preview-html="${escAttr(cleanUrl)}">Preview</button>`
      : '';
    return `<a class="md-link" href="#" data-open-path="${escAttr(cleanUrl)}">${label}</a>${previewBtn}`;
  });

  e = e.replace(/\*\*\*([^\s*](?:[^*]*[^\s*])?)\*\*\*/g, '<strong><em>$1</em></strong>');
  e = e.replace(/\*\*([^\s*](?:[^*]*[^\s*])?)\*\*/g, '<strong>$1</strong>');
  e = e.replace(/(^|[\s([{"']|&quot;|&#39;)_([^\s_](?:[^_]*[^\s_])?)_(?=[\s)\]}.,!?;:'"]|&quot;|&#39;|$)/g, '$1<em>$2</em>');
  e = e.replace(/(^|[\s([{"']|&quot;|&#39;)\*([^\s*](?:[^*]*[^\s*])?)\*(?=[\s)\]}.,!?;:'"]|&quot;|&#39;|$)/g, '$1<em>$2</em>');
  e = e.replace(/~~([^~]+)~~/g, '<del>$1</del>');

  return e.replace(/\u0000CODE(\d+)\u0000/g, (_m, i) => codeSlots[Number(i)] ?? '');
}

/* ── Global Event Delegation (Iframe Resize, Lightbox, Copy, Shortcuts) ─── */

window.addEventListener('message', (ev) => {
  const d = ev.data;
  if (!d || !d.__modestyFrameId || !d.height) return;
  const iframe = document.getElementById('frame_' + d.__modestyFrameId);
  if (!iframe || ev.source !== iframe.contentWindow || iframe.dataset.expanded === '1') return;
  const targetH = Math.max(64, Math.min(4000, Math.ceil(Number(d.height))));
  if (Math.abs(iframe.offsetHeight - targetH) > 2) {
    iframe.style.height = targetH + 'px';
    if (iframe.closest('#chat')) scrollChat(false);
  }
});

function openLightbox(src, caption) {
  const safeSrc = resolveAssetSrc(src);
  if (!safeSrc) return;
  let lb = document.getElementById('modesty-lightbox');
  const closeLightbox = () => {
    lb.classList.remove('open');
    window.StudioModules?.ModalManager?.close?.(lb);
  };
  if (!lb) {
    lb = document.createElement('div');
    lb.id = 'modesty-lightbox';
    lb.className = 'lightbox';
    lb.setAttribute('role', 'dialog');
    lb.setAttribute('aria-modal', 'true');
    lb.setAttribute('aria-label', 'Image preview');
    lb.innerHTML = `<div class="lightbox-inner"><img id="lb-img" alt="" /><div class="lightbox-bar"><span id="lb-cap"></span><div class="lightbox-btns"><button id="lb-open" class="btn-ghost">Open External</button><button id="lb-close" class="btn-ghost">Close</button></div></div></div>`;
    lb.addEventListener('click', (e) => {
      if (e.target === lb || e.target.id === 'lb-close') {
        lb.classList.remove('open');
        window.StudioModules?.ModalManager?.close?.(lb);
      }
    });
    document.body.appendChild(lb);
  }
  lb.querySelector('#lb-img').src = safeSrc;
  lb.querySelector('#lb-cap').textContent = caption || safeSrc;
  lb.querySelector('#lb-open').onclick = () => {
    if (window.modestyDesktop?.openPath) {
      window.modestyDesktop.openPath(safeSrc);
    } else if (/^https?:\/\//i.test(safeSrc)) {
      window.open(safeSrc, '_blank', 'noopener,noreferrer');
    }
  };
  lb.classList.add('open');
  window.StudioModules?.ModalManager?.open?.(lb, closeLightbox, { initialFocus: '#lb-close' });
}

document.addEventListener('keydown', (e) => {
  if (e.key === 'Escape') {
    if (e.defaultPrevented) return;
    if (window.StudioModules?.WorkbenchOptics?.isMenuOpen?.()) {
      window.StudioModules.WorkbenchOptics.closeMenu();
      return;
    }
    const effPop = document.getElementById('composer-effort-popover');
    if (effPop && !effPop.classList.contains('hidden')) {
      effPop.classList.add('hidden');
      document.getElementById('composer-effort-pill')?.setAttribute('aria-expanded', 'false');
      return;
    }
    if (window.StudioModules?.SubagentsPanel?.isOpen?.()) {
      window.StudioModules.SubagentsPanel.close();
      return;
    }
    if (window.StudioModules?.JobsPanel?.isOpen?.()) {
      window.StudioModules.JobsPanel.close();
      return;
    }
    if (window.StudioModules?.PeersPanel?.isOpen?.()) {
      window.StudioModules.PeersPanel.close();
      return;
    }
    if (window.StudioModules?.SitesPanel?.isOpen?.()) {
      window.StudioModules.SitesPanel.close();
      return;
    }
    for (const mid of ['nocturne-model-modal', 'nocturne-slash-modal', 'nocturne-artifact-modal']) {
      const m = document.getElementById(mid);
      if (m && !m.classList.contains('hidden')) {
        m._cancelPendingSearch?.();
        m.classList.add('hidden');
        return;
      }
    }
    if (window.StudioModules?.Omnibox?.isOpen?.()) {
      window.StudioModules.Omnibox.close();
      return;
    }
    if (window.StudioModules?.HarnessErgonomics?.isTasksPopoverOpen?.()) {
      window.StudioModules.HarnessErgonomics.closeTasksPopover();
      return;
    }
    const scopePop = document.getElementById('scope-popover');
    const auditPop = document.getElementById('audit-seal-popover');
    if ((scopePop && !scopePop.classList.contains('hidden')) || (auditPop && !auditPop.classList.contains('hidden'))) {
      window.StudioModules?.ScopeFrame?.closeAllPopovers?.();
      scopePop?.classList.add('hidden');
      auditPop?.classList.add('hidden');
      return;
    }
    const melPop = document.getElementById('mel-popover');
    if ((melPop && !melPop.classList.contains('hidden')) || window.StudioModules?.MelangeRibbon?.isPopoverOpen?.()) {
      window.StudioModules?.MelangeRibbon?.closePopover?.();
      melPop?.classList.add('hidden');
      return;
    }
    const splitCtx = document.getElementById('split-pane-ctx-menu');
    if (splitCtx && !splitCtx.classList.contains('hidden')) {
      splitCtx.classList.add('hidden');
      return;
    }
    const slashTray = document.getElementById('slash-autocomplete-tray');
    if (slashTray && !slashTray.classList.contains('hidden')) {
      slashTray.classList.add('hidden');
      return;
    }
    // Check ModalManager & any open modal, dialog, lens, or popover before aborting a stream
    if (window.StudioModules?.ModalManager?.closeTop?.()) {
      return;
    }
    const openOverlay = document.querySelector(
      '.nocturne-modal-backdrop:not(.hidden), .modal-backdrop:not(.hidden), .studio-popover:not(.hidden), [role="dialog"].open, [role="dialog"]:not(.hidden):not(#modesty-lightbox)'
    );
    if (openOverlay) {
      openOverlay.classList.add('hidden');
      openOverlay.classList.remove('open');
      return;
    }
    const lb = document.getElementById('modesty-lightbox');
    if (lb?.classList.contains('open')) {
      lb.classList.remove('open');
    } else if (busy) {
      stopSessionStream(currentSession, true);
    } else if (window.StudioModules?.GhostRace?.isRunning?.()) {
      window.StudioModules.GhostRace.abort();
    } else if (window.StudioModules?.SplitChat?.isStreaming?.()) {
      window.StudioModules.SplitChat.abort();
    }
    return;
  }
  if ((e.ctrlKey || e.metaKey) && e.shiftKey) {
    const k = e.key.toLowerCase();
    if (k === 's') {
      e.preventDefault();
      window.StudioModules?.GhostRace?.toggle?.();
    }
    return;
  }
  if ((e.ctrlKey || e.metaKey) && !e.shiftKey) {
    const k = e.key.toLowerCase();
    if (k === 'n') {
      e.preventDefault();
      createNewChat();
    } else if (k === 'k') {
      e.preventDefault();
      if (window.StudioModules?.Omnibox) {
        window.StudioModules.Omnibox.toggle();
      } else {
        $('#sidebar')?.classList.remove('collapsed');
        $('#session-search')?.focus();
      }
    } else if (k === 'b') {
      e.preventDefault();
      toggleSidebar();
    } else if (k === 't') {
      e.preventDefault();
      cycleThinkingEffort();
    } else if (k === 'g') {
      e.preventDefault();
      window.StudioModules?.ScopeFrame?.toggleScopeMenu?.();
    } else if (k === 'r') {
      e.preventDefault();
      window.StudioModules?.MelangeRibbon?.toggle?.();
    } else if (e.key === '\\') {
      e.preventDefault();
      toggleSplitCanvas();
    }
  }
});

document.addEventListener('click', async (ev) => {
  const copyBtn = ev.target.closest('.copy-btn');
  if (copyBtn) {
    const el = document.getElementById(copyBtn.dataset.copy);
    if (el) {
      copyToClipboard(el.textContent || '', () => {
        copyBtn.textContent = 'Copied';
        setTimeout(() => { copyBtn.textContent = 'Copy'; }, 1200);
      });
    }
    return;
  }

  const tabBtn = ev.target.closest('.html-tab');
  if (tabBtn) {
    const id = tabBtn.dataset.target;
    const mode = tabBtn.dataset.mode;
    const card = tabBtn.closest('.html-card');
    card.querySelectorAll('.html-tab').forEach((b) => b.classList.toggle('active', b === tabBtn));
    card.querySelector(`#prev_${id}`)?.classList.toggle('hidden', mode !== 'preview');
    card.querySelector(`#srcwrap_${id}`)?.classList.toggle('hidden', mode !== 'source');
    return;
  }

  const splitHtmlBtn = ev.target.closest('[data-split-html]');
  if (splitHtmlBtn) {
    const id = splitHtmlBtn.dataset.splitHtml;
    const codeEl = document.getElementById('src_' + id);
    if (codeEl) {
      openSplitCanvas({
        tab: 'screen',
        title: 'HTML Preview',
        subtitle: 'Interactive artifact in Inspector',
        kind: 'html',
        html: codeEl.textContent || '',
      });
    }
    return;
  }

  const img = ev.target.closest('.inline-img');
  if (img) {
    openLightbox(img.dataset.fullsrc || img.src, img.dataset.caption || img.alt);
    return;
  }

  const diffBtn = ev.target.closest('[data-inspect-diff]');
  if (diffBtn) {
    const codeEl = document.getElementById(diffBtn.dataset.inspectDiff);
    if (codeEl) {
      openSplitCanvas({
        tab: 'screen',
        title: 'Unified Diff',
        subtitle: 'Inspecting patch in Inspector',
        kind: 'diff',
        diff: codeEl.textContent || '',
      });
    }
    return;
  }

  const prevBtn = ev.target.closest('[data-preview-html]');
  if (prevBtn && window.modestyDesktop?.readHtmlFile) {
    const res = await window.modestyDesktop.readHtmlFile(prevBtn.dataset.previewHtml);
    if (res?.ok) {
      openSplitCanvas({
        tab: 'screen',
        title: res.path.split('/').pop() || 'HTML Preview',
        subtitle: res.path,
        kind: 'html',
        html: res.content,
      });
      addMessage('assistant', `**Inline Preview:** \`${res.path}\`\n\n\`\`\`html\n${res.content}\n\`\`\``);
    } else {
      addMessage('assistant', `> **Preview failed:** ${res?.error || 'Could not read file'}`);
    }
    return;
  }

  const link = ev.target.closest('[data-open-path]');
  if (link) {
    ev.preventDefault();
    const target = link.dataset.openPath || '';
    if (window.modestyDesktop?.openPath) {
      window.modestyDesktop.openPath(target);
    } else if (/^https?:\/\//i.test(target)) {
      window.open(target, '_blank', 'noopener,noreferrer');
    }
  }
});

/* ── App State & Initialization ─────────────────────────────────────────── */

let pendingCount = 0;
let autoApproveEnabled = false;
let liveTirEnabled = true;
let defaultSystemPrompt = '';
let activeModel = 'qwen4-35b-a3b';
let activeThinkingLevel = 'high';
let availableModels = [];
let lastUserPrompt = '';
const EFFORT_ORDER = ['off', 'low', 'medium', 'high', 'max'];
const EFFORT_LABELS = { off: 'Off', low: 'Low', medium: 'Med', high: 'High', max: 'Max' };
let promptHistory = [];
let promptHistoryIdx = -1;
try {
  const savedHist = JSON.parse(sessionStorage.getItem('modesty_prompt_history') || '[]');
  if (Array.isArray(savedHist)) promptHistory = savedHist.slice(-40);
} catch {}

function recordPromptHistory(text) {
  const clean = String(text || '').trim();
  if (!clean) return;
  lastUserPrompt = clean;
  if (promptHistory[promptHistory.length - 1] !== clean) {
    promptHistory.push(clean);
    if (promptHistory.length > 40) promptHistory = promptHistory.slice(-40);
    try { sessionStorage.setItem('modesty_prompt_history', JSON.stringify(promptHistory)); } catch {}
  }
  promptHistoryIdx = -1;
}

function syncEffortPillUi() {
  const lbl = $('#composer-effort-label');
  if (lbl) lbl.textContent = EFFORT_LABELS[activeThinkingLevel] || activeThinkingLevel;
  $$('#composer-effort-popover [data-effort-pick]').forEach((btn) => {
    btn.classList.toggle('active', btn.dataset.effortPick === activeThinkingLevel);
  });
}

function cycleThinkingEffort() {
  const idx = EFFORT_ORDER.indexOf(activeThinkingLevel);
  const next = EFFORT_ORDER[(idx + 1) % EFFORT_ORDER.length];
  selectModelOrThinking(null, next);
}

function syncComposerScopeChip(scope) {
  const chip = $('#composer-scope-chip');
  const ta = $('#msg');
  const sc = scope || window.StudioModules?.ScopeFrame?.getActive?.();
  if (!sc) return;
  const isVaulted = Boolean(sc.no_rsi_export);
  const isNonDefault = sc.name && sc.name !== 'code' && sc.name !== 'default';
  if (chip) {
    if (isVaulted || isNonDefault) {
      chip.classList.remove('hidden');
      chip.classList.toggle('vaulted', isVaulted);
      chip.textContent = isVaulted ? `🔒 ${sc.label || sc.name} · Private` : `${sc.label || sc.name}`;
    } else {
      chip.classList.add('hidden');
    }
  }
  if (ta) {
    ta.placeholder = isVaulted
      ? `Ask Modesty in ${sc.label || sc.name} (Private · No RSI export)…`
      : 'Ask Modesty anything… (drop or paste files & images)';
  }
}

function syncEmptyChatLayout() {
  const pane = $('#chat-pane');
  const chat = $('#chat');
  if (!pane || !chat) return;
  const hasMessages = Boolean(chat.querySelector('.msg-row'));
  pane.classList.toggle('is-empty', !hasMessages);
  window.StudioModules?.WorkbenchOptics?.syncChat?.();
}

function toggleSidebar() {
  const sidebar = $('#sidebar');
  if (!sidebar) return;
  const collapsed = sidebar.classList.toggle('collapsed');
  $('#sidebar-toggle')?.setAttribute('aria-pressed', collapsed ? 'true' : 'false');
  localStorage.setItem('modesty_sidebar_collapsed', collapsed ? '1' : '0');
}

function applyTheme(name) {
  const t = VALID_THEMES.includes(name) ? name : 'rack';
  document.documentElement.dataset.theme = t;
  document.body.dataset.theme = t;
  $$('[data-pick-theme]').forEach((el) => el.classList.toggle('active', el.dataset.pickTheme === t));
  studioEmit('theme:changed', t);
}

function applyReadingPrefs(fontSize, colWidth, liveTir, defaultTrace) {
  const pxNum = Math.min(22, Math.max(12, parseFloat(fontSize) || 15));
  const pxStr = `${Number(pxNum.toFixed(1))}px`;
  const uiPxStr = `${Number(Math.max(11, pxNum - 1).toFixed(1))}px`;
  document.documentElement.style.setProperty('--chat-font-size', pxStr);
  document.documentElement.style.setProperty('--ui-font-size', uiPxStr);
  document.body.style.setProperty('--chat-font-size', pxStr);
  document.body.style.setProperty('--ui-font-size', uiPxStr);
  document.documentElement.style.setProperty('--chat-max-width', colWidth || '820px');
  liveTirEnabled = liveTir !== false;
  if ($('#show-thinking')) $('#show-thinking').checked = Boolean(defaultTrace);
}

function renderAutoExecBtn() {
  const btn = $('#auto-exec-btn');
  const lbl = $('#auto-exec-label');
  if (!btn || !lbl) return;
  btn.classList.toggle('on', autoApproveEnabled);
  btn.setAttribute('aria-pressed', autoApproveEnabled ? 'true' : 'false');
  lbl.textContent = autoApproveEnabled ? 'Auto' : 'Confirm';
}

async function setAutoApprove(enabled) {
  try {
    const r = await apiFetch('/api/policy/auto-approve', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ enabled }),
    });
    if (!r.ok) return;
    const d = await r.json();
    autoApproveEnabled = Boolean(d.auto_approve);
    renderAutoExecBtn();
    const setAuto = $('#set-auto-approve');
    if (setAuto) setAuto.checked = autoApproveEnabled;
  } catch {}
}

function setStreamingUi(isStreaming) {
  const wasBusy = busy;
  busy = isStreaming;
  if (!isStreaming) {
    document.body.dataset.workMode = 'idle';
    if (wasBusy) window.ObsidianMouseHologram?.celebrate?.();
  } else if (!document.body.dataset.workMode || document.body.dataset.workMode === 'idle') {
    document.body.dataset.workMode = 'thinking';
  }
  const sendBtn = $('#send');
  if (sendBtn) {
    sendBtn.classList.toggle('streaming', isStreaming);
    sendBtn.title = isStreaming ? 'Stop generating (Esc)' : 'Send (Enter)';
  }
  $('#send-ico')?.classList.toggle('hidden', isStreaming);
  $('#stop-ico')?.classList.toggle('hidden', !isStreaming);
  updateSysState();
}

function updateSysState() {
  const mode = pendingCount > 0 ? 'alert' : busy ? 'busy' : 'normal';
  document.body.dataset.sysState = mode;
  const cond = $('#condition-pill');
  if (!cond) return;
  if (mode === 'alert') cond.textContent = `Approval (${pendingCount})`;
  else if (mode === 'busy') cond.textContent = 'Thinking…';
  else cond.textContent = 'Ready';
}

async function createNewChat() {
  sessionEpoch++;
  const myEpoch = sessionEpoch;
  try {
    const r = await apiFetch('/api/sessions', buildCreateSessionInit());
    if (myEpoch !== sessionEpoch) return;
    if (r.ok) {
      const d = await r.json();
      currentSession = d.id;
    } else {
      currentSession = null;
    }
  } catch {
    if (myEpoch !== sessionEpoch) return;
    currentSession = null;
  }
  currentSessionTitle = 'New chat';
  syncCurrentSessionStreamUi();
  resetChatView();
  switchView('chat');
  $('#header-title').textContent = currentSessionTitle;
  studioEmit('session:changed', currentSession);
  await refreshSessions();
  $('#msg')?.focus();
}

function resetChatView() {
  const banner = $('#morning-brief-banner');
  const empty = $('#empty-state');
  const chat = $('#chat');
  chat.innerHTML = '';
  lastUserPrompt = '';
  renderedSessionSig = '';
  if (banner) chat.appendChild(banner);
  if (empty) {
    empty.classList.remove('hidden');
    chat.appendChild(empty);
  }
  syncEmptyChatLayout();
}

const SETTINGS_SUBVIEWS = new Set(['settings', 'memory', 'rsi', 'gateways', 'plugins', 'audit', 'approvals']);

function switchView(name) {
  const inSettingsHub = SETTINGS_SUBVIEWS.has(name);
  document.body.dataset.activeView = name;
  $$('.nav-item').forEach((b) => {
    const v = b.dataset.view;
    b.classList.toggle('active', v === name || (inSettingsHub && v === 'settings'));
  });
  $$('.subnav-tab').forEach((t) => t.classList.toggle('active', t.dataset.subview === name));
  const subnav = $('#settings-subnav');
  if (subnav) subnav.classList.toggle('hidden', !inSettingsHub);
  $$('.view').forEach((v) => v.classList.toggle('active', v.id === `view-${name}`));
  $('#workbench-optics-bar')?.classList.toggle('hidden', name !== 'chat');
  if (name === 'chat') {
    $('#header-title').textContent = currentSession ? (currentSessionTitle || 'Chat') : 'Chat';
  } else {
    $('#header-title').textContent = VIEW_TITLES[name] || 'Modesty';
  }
  if (name === 'memory') loadMemory();
  if (name === 'gateways') loadGateways();
  if (name === 'approvals') loadApprovals();
  if (name === 'rsi') {
    window.StudioModules?.MorningDesk?.load?.();
    loadRsi();
  }
  if (name === 'audit') loadAudit();
  if (name === 'plugins') loadPluginsAndVault();
  if (name === 'settings') loadSettings();
}

/* ── Status & Sessions ──────────────────────────────────────────────────── */

let lastModelOptionsSig = '';

function renderModelAndThinking() {
  const sel = $('#composer-model-select');
  if (sel) {
    const list = availableModels.length
      ? availableModels
      : [{ id: activeModel, loaded: true }];
    const hasActive = list.some((m) => m.id === activeModel);
    const items = hasActive ? list : [{ id: activeModel, loaded: false }, ...list];
    const sig = items.map((m) => `${m.id}:${m.loaded ? 1 : 0}:${m.provider || ''}`).join('|');
    if (sig !== lastModelOptionsSig) {
      lastModelOptionsSig = sig;
      sel.innerHTML = '';
      const groups = { local: [], nous: [], openrouter: [], gemini: [], other: [] };
      for (const m of items) {
        const p = (m.provider || (m.id.startsWith('nous/') ? 'nous' : m.id.startsWith('openrouter/') ? 'openrouter' : m.id.startsWith('gemini/') ? 'gemini' : 'local')).toLowerCase();
        (groups[p] || groups.other).push(m);
      }
      const labels = [
        ['local', 'Local GPU'],
        ['nous', 'Nous Portal'],
        ['openrouter', 'OpenRouter'],
        ['gemini', 'Google Gemini'],
        ['other', 'Other'],
      ];
      const multiGroup = labels.filter(([k]) => groups[k].length > 0).length > 1;
      for (const [k, lbl] of labels) {
        if (!groups[k].length) continue;
        const container = multiGroup ? document.createElement('optgroup') : sel;
        if (multiGroup) container.label = lbl;
        for (const m of groups[k]) {
          const opt = document.createElement('option');
          opt.value = m.id;
          const shortName = m.id.includes('/') ? m.id.split('/').slice(-1)[0] : m.id;
          opt.textContent = m.loaded ? `${shortName} ●` : shortName;
          container.appendChild(opt);
        }
        if (multiGroup) sel.appendChild(container);
      }
    }
    if (document.activeElement !== sel || sel.value !== activeModel) {
      sel.value = activeModel;
    }
  }
  $$('#composer-think-seg .think-opt').forEach((btn) => {
    btn.classList.toggle('active', btn.dataset.think === activeThinkingLevel);
  });
  syncEffortPillUi();
  if ($('#model-label')) $('#model-label').textContent = activeModel;
  if ($('#set-model') && document.activeElement !== $('#set-model')) {
    $('#set-model').value = activeModel;
  }
  if ($('#set-thinking-level')) {
    $('#set-thinking-level').value = activeThinkingLevel;
  }
}

let loadModelsInFlight = false;
window.loadModels = loadModels;
window.apiFetch = apiFetch;
window.loadPluginsAndVault = loadPluginsAndVault;
async function loadModels(force = false) {
  if (!force && document.hidden) return true;
  if (loadModelsInFlight) return true;
  loadModelsInFlight = true;
  try {
    const r = await apiFetch('/api/models');
    if (!r.ok) return false;
    const d = await r.json();
    lastModelsData = d;
    if (d.active_model) activeModel = d.active_model;
    if (d.thinking_level) activeThinkingLevel = d.thinking_level;
    if (Array.isArray(d.models)) availableModels = d.models;
    renderModelAndThinking();
    studioEmit('models:updated', d);
    return true;
  } catch {
    return false;
  } finally {
    loadModelsInFlight = false;
  }
}

async function selectModelOrThinking(model, thinkingLevel) {
  const payload = {};
  if (model) {
    activeModel = model;
    payload.model = model;
  }
  if (thinkingLevel) {
    activeThinkingLevel = thinkingLevel;
    payload.thinking_level = thinkingLevel;
  }
  renderModelAndThinking();
  studioEmit('model:changed', { active_model: activeModel, thinking_level: activeThinkingLevel });
  try {
    const r = await apiFetch('/api/model', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(payload),
    });
    if (r.ok) {
      const d = await r.json();
      if (d.active_model) activeModel = d.active_model;
      if (d.thinking_level) activeThinkingLevel = d.thinking_level;
      renderModelAndThinking();
      studioEmit('model:changed', { active_model: activeModel, thinking_level: activeThinkingLevel });
    }
  } catch {}
}

let activeCtxTokens = 262144;
let activeKvTokens = 0;
let activeKvHitPct = null;
let kvPulseTimer = null;

function formatCompactTokens(n) {
  const v = Math.max(0, Math.round(Number(n || 0)));
  if (v === 0) return '0%';
  if (v >= 10240) return `${Math.round(v / 1024)}K`;
  if (v >= 1024) return `${(v / 1024).toFixed(1)}K`;
  return `${v}`;
}

function updateKvMeter(opts = {}) {
  if (typeof opts.ctx === 'number' && opts.ctx > 0) activeCtxTokens = opts.ctx;
  if (typeof opts.tokens === 'number') activeKvTokens = Math.max(0, Math.round(opts.tokens));
  if (typeof opts.delta === 'number') activeKvTokens = Math.max(0, Math.round(activeKvTokens + opts.delta));
  if (typeof opts.hitPct === 'number' && !Number.isNaN(opts.hitPct)) activeKvHitPct = opts.hitPct;

  const fill = $('#kv-fill');
  const lbl = $('#kv-label');
  const row = $('#kv-meter-row');
  if (!fill) return;

  const rawPct = activeCtxTokens > 0 ? (activeKvTokens / activeCtxTokens) * 100 : 0;
  const clamped = Math.min(100, Math.max(0, rawPct));
  fill.style.width = `${clamped.toFixed(2)}%`;
  fill.classList.toggle('warn', clamped >= 75 && clamped < 90);
  fill.classList.toggle('hot', clamped >= 90);

  if (opts.pulse) {
    fill.classList.add('pulse');
    clearTimeout(kvPulseTimer);
    kvPulseTimer = setTimeout(() => fill.classList.remove('pulse'), 1400);
  }

  if (lbl) {
    lbl.textContent = activeKvTokens > 0 ? formatCompactTokens(activeKvTokens) : '0%';
  }
  if (row) {
    const ctxK = Math.round(activeCtxTokens / 1024);
    const hitStr = activeKvHitPct != null ? ` · ${Math.round(activeKvHitPct)}% cache hit` : '';
    row.title = `KV Cache: ${activeKvTokens.toLocaleString()} / ${ctxK}K ctx (${clamped.toFixed(1)}%)${hitStr}`;
  }
}

let pollStatusInFlight = false;
async function pollStatus(force = false) {
  if (!force && document.hidden) return true;
  if (pollStatusInFlight) return true;
  pollStatusInFlight = true;
  try {
    const r = await apiFetch('/api/status');
    if (!r.ok) throw new Error(`HTTP ${r.status}`);
    const d = await r.json();
    const b = d.basalt || {};
    if (d.active_model) activeModel = d.active_model;
    else if (b.model) activeModel = b.model;
    if (d.thinking_level) activeThinkingLevel = d.thinking_level;
    $('#conn-dot')?.classList.toggle('online', Boolean(b.reachable));
    $('#gpu-conn-dot')?.classList.toggle('online', Boolean(b.reachable));
    renderModelAndThinking();
    $('#temp-label').textContent = b.temp_c ? `${Math.round(b.temp_c)}°C` : '—°C';
    window.ObsidianMouseHologram?.setEnvironment?.({
      gpuTempC: Number.isFinite(Number(b.temp_c)) && Number(b.temp_c) > 0 ? Number(b.temp_c) : null,
      gpuUtil: Number.isFinite(Number(b.util_pct)) ? Number(b.util_pct) : 0,
      subagents: Number(d.active_subagents || 0),
    });
    $('#ctx-label').textContent = b.ctx ? `${Math.round(b.ctx / 1024)}K` : '—';
    if (b.ctx) updateKvMeter({ ctx: Number(b.ctx) });
    $('#plugins-chip').textContent = `${d.plugins || 0} MCP`;

    const used = Number(b.vram_used_mib || 0);
    const total = Number(b.vram_total_mib || 0);
    const pct = total > 0 ? Math.min(100, (used / total) * 100) : 0;
    $('#vram-label').textContent = total > 0
      ? `${(used / 1024).toFixed(1)} / ${(total / 1024).toFixed(1)} GiB`
      : (b.reachable ? (b.telemetry === false ? 'Remote · no telemetry' : 'Online') : 'Offline');
    $('#vram-fill').style.width = `${pct.toFixed(1)}%`;

    pendingCount = d.pending_approvals || 0;
    autoApproveEnabled = Boolean(d.auto_approve);
    renderAutoExecBtn();
    const badge = $('#approval-count');
    if (badge) {
      badge.textContent = pendingCount;
      badge.classList.toggle('hidden', pendingCount === 0);
    }
    const sideAlert = $('#sidebar-approvals-alert');
    const sideCount = $('#sidebar-approval-count');
    if (sideAlert && sideCount) {
      sideCount.textContent = pendingCount;
      sideAlert.classList.toggle('hidden', pendingCount === 0);
    }
    const nextActive = Array.isArray(d.active_sessions) ? d.active_sessions : [];
    const nextSet = new Set(nextActive);
    const finishedSessions = [];
    for (const prevSid of backendActiveSessions) {
      if (!nextSet.has(prevSid)) finishedSessions.push(prevSid);
    }
    let activeChanged = finishedSessions.length > 0 || nextSet.size !== backendActiveSessions.size;
    if (activeChanged) {
      backendActiveSessions.clear();
      for (const sid of nextSet) backendActiveSessions.add(sid);
      syncCurrentSessionStreamUi();
      window.StudioModules?.SplitChat?.onBackendActiveSessionsChanged?.(nextActive, finishedSessions);
      const shouldReconcileCurrent = Boolean(
        currentSession &&
        finishedSessions.includes(currentSession) &&
        !getSessionStream(currentSession)
      );
      refreshSessions().then((ok) => {
        if (ok && shouldReconcileCurrent) {
          syncOpenSessionFromPoll();
        }
      });
    }
    updateSysState();
    return true;
  } catch {
    $('#conn-dot')?.classList.remove('online');
    $('#gpu-conn-dot')?.classList.remove('online');
    $('#vram-label').textContent = 'Offline';
    return false;
  } finally {
    pollStatusInFlight = false;
  }
}

function sessionDayBucket(isoTs) {
  if (!isoTs) return 'Older';
  const d = new Date(isoTs);
  if (Number.isNaN(d.getTime())) return 'Older';
  const now = new Date();
  const startOfToday = new Date(now.getFullYear(), now.getMonth(), now.getDate());
  const startOfItem = new Date(d.getFullYear(), d.getMonth(), d.getDate());
  const diffDays = Math.round((startOfToday.getTime() - startOfItem.getTime()) / 86400000);
  if (diffDays <= 0) return 'Today';
  if (diffDays === 1) return 'Yesterday';
  if (diffDays <= 7) return 'Previous 7 Days';
  if (diffDays <= 30) return 'Previous 30 Days';
  try {
    return d.toLocaleDateString(undefined, { month: 'long', year: 'numeric' });
  } catch {
    return `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, '0')}`;
  }
}

let lastSessionsSig = '';
let renderedSessionSig = '';

function syncRenderedSessionSig() {
  const s = cachedSessions.find((x) => x.id === currentSession);
  renderedSessionSig = s ? `${s.message_count}:${s.updated_at}` : '';
}

// MOD-39: refresh the open conversation when another device changed it.
// Never touches the composer (#msg lives outside #chat) and never runs
// while a local stream is busy, so nothing in progress gets clobbered.
async function syncOpenSessionFromPoll() {
  if (!currentSession || busy) return;
  const q = ($('#session-search')?.value || '').trim();
  const s = cachedSessions.find((x) => x.id === currentSession);
  if (!s) {
    // A filtered list can legitimately omit the open session; only treat
    // a miss as a remote delete when no search query is active.
    if (q) return;
    // Deleted on another device: close the open chat, same as the local delete path.
    sessionEpoch++;
    if (busy && activeAbort) activeAbort.abort();
    currentSession = null;
    currentSessionTitle = '';
    resetChatView();
    $('#header-title').textContent = 'Chat';
    studioEmit('session:changed', null);
    return;
  }
  const sig = `${s.message_count}:${s.updated_at}`;
  if (sig === renderedSessionSig) return;
  if (!$('#view-chat')?.classList.contains('active')) return;
  const sc = $('#chat-scroll');
  const wasPinned = chatPinnedToBottom;
  const prevTop = sc ? sc.scrollTop : 0;
  await selectSession(currentSession);
  if (sc && !wasPinned) {
    chatPinnedToBottom = false;
    sc.scrollTop = prevTop;
    updateScrollLatestPill();
  }
}
async function refreshSessions(force = false) {
  try {
    const q = ($('#session-search')?.value || '').trim();
    const url = q ? `/api/sessions?q=${encodeURIComponent(q)}` : '/api/sessions';
    const r = await apiFetch(url);
    if (!r.ok) return false;
    const list = await r.json().catch(() => null);
    if (!Array.isArray(list)) return false;
    cachedSessions = list;
    const el = $('#sessions');
    if (!el) return true;
    if (!force && el.querySelector('.session-rename-input')) {
      window.StudioModules?.SplitChat?.refreshSessions?.();
      return true;
    }
    const todayKey = new Date().toDateString();
    const sig = `${todayKey}|${q}|${currentSession || ''}|` + cachedSessions.map((s) => `${s.id}:${s.title || ''}:${s.origin || ''}:${s.message_count || 0}:${isSessionRunning(s.id) ? 1 : 0}:${sessionDayBucket(s.updated_at)}`).join(';');
    if (!force && sig === lastSessionsSig && el.children.length > 0) {
      window.StudioModules?.SplitChat?.refreshSessions?.();
      return true;
    }
    lastSessionsSig = sig;
    const prevScrollTop = el.scrollTop;
    const frag = document.createDocumentFragment();
    let lastBucket = '';
    for (const s of cachedSessions) {
      const bucket = sessionDayBucket(s.updated_at);
      if (bucket !== lastBucket) {
        lastBucket = bucket;
        const div = document.createElement('div');
        div.className = 'session-day-divider';
        div.textContent = bucket;
        frag.appendChild(div);
      }
      const cnt = s.message_count || 0;
      const rawTitle = (s.title || '').trim();
      const label = (!rawTitle || rawTitle === 'New session') ? 'New chat' : rawTitle;
      if (s.id === currentSession && label && label !== 'New chat' && label !== currentSessionTitle) {
        currentSessionTitle = label;
        if ($('#view-chat')?.classList.contains('active')) {
          $('#header-title').textContent = currentSessionTitle;
        }
      }
      const origin = typeof s.origin === 'string' ? s.origin.trim() : '';
      const running = isSessionRunning(s.id);
      const item = document.createElement('div');
      item.dataset.sessionId = s.id;
      item.className = 'session-item'
        + (s.id === currentSession ? ' active' : '')
        + (running ? ' running' : '')
        + (cnt === 0 ? ' empty-sess' : '')
        + (origin ? ' has-origin' : '');

      if (running) {
        const dot = document.createElement('span');
        dot.className = 'session-running-dot';
        dot.title = 'Session running';
        dot.setAttribute('aria-label', 'Running');
        item.appendChild(dot);
      }

      const metaWrap = document.createElement('div');
      metaWrap.className = 'session-meta';

      const titleSpan = document.createElement('span');
      titleSpan.className = 'session-title';
      titleSpan.textContent = label;
      titleSpan.title = label;
      metaWrap.appendChild(titleSpan);

      if (origin) {
        const originSpan = document.createElement('span');
        originSpan.className = 'session-origin';
        originSpan.textContent = origin;
        originSpan.title = origin;
        metaWrap.appendChild(originSpan);
      }

      const actions = document.createElement('div');
      actions.className = 'session-actions';

      const splitBtn = document.createElement('button');
      splitBtn.className = 'sess-act-btn';
      splitBtn.title = 'Open side-by-side (or drag onto chat)';
      splitBtn.textContent = '▥';
      splitBtn.onclick = (ev) => {
        ev.stopPropagation();
        window.StudioModules?.SplitChat?.open?.(s.id, label);
      };

      const renBtn = document.createElement('button');
      renBtn.className = 'sess-act-btn';
      renBtn.title = 'Rename thread';
      renBtn.textContent = '✎';
      renBtn.onclick = (ev) => {
        ev.stopPropagation();
        if (item.querySelector('.session-rename-input')) return;
        const inp = document.createElement('input');
        inp.type = 'text';
        inp.className = 'session-rename-input';
        inp.value = label;
        titleSpan.replaceWith(inp);
        inp.focus();
        inp.select();
        let committed = false;
        const finish = async (save) => {
          if (committed) return;
          committed = true;
          const next = inp.value.trim();
          if (save && next && next !== label) {
            try {
              const r = await apiFetch(`/api/sessions/${encodeURIComponent(s.id)}`, {
                method: 'PATCH',
                headers: { 'Content-Type': 'application/json' },
                body: JSON.stringify({ title: next }),
              });
              if (!r.ok) {
                showToast(`Rename failed (HTTP ${r.status}).`, 'warn');
              } else if (s.id === currentSession) {
                currentSessionTitle = next;
                if ($('#view-chat')?.classList.contains('active')) {
                  $('#header-title').textContent = next;
                }
              }
            } catch (err) {
              showToast(`Rename failed: ${err.message}`, 'warn');
            }
          }
          refreshSessions(true);
        };
        inp.onclick = (e) => e.stopPropagation();
        inp.onkeydown = (e) => {
          if (e.key === 'Enter') { e.preventDefault(); finish(true); }
          else if (e.key === 'Escape') { e.preventDefault(); finish(false); }
        };
        inp.onblur = () => finish(true);
      };

      const delBtn = document.createElement('button');
      delBtn.className = 'sess-act-btn del';
      delBtn.title = 'Delete thread';
      delBtn.textContent = '×';
      delBtn.onclick = async (ev) => {
        ev.stopPropagation();
        try {
          const r = await apiFetch(`/api/sessions/${encodeURIComponent(s.id)}`, { method: 'DELETE' });
          if (!r.ok) {
            showToast(`Delete failed (HTTP ${r.status}).`, 'warn');
            return;
          }
        } catch (err) {
          showToast(`Delete failed: ${err.message}`, 'warn');
          return;
        }
        window.StudioModules?.SplitChat?.onSessionDeleted?.(s.id);
        const deletedStream = getSessionStream(s.id);
        if (deletedStream) {
          activeSessionStreams.delete(s.id);
          deletedStream.abort.abort();
        }
        if (s.id === currentSession) {
          sessionEpoch++;
          currentSession = null;
          currentSessionTitle = '';
          syncCurrentSessionStreamUi();
          resetChatView();
          $('#header-title').textContent = 'Chat';
          studioEmit('session:changed', null);
        }
        refreshSessions(true);
      };

      actions.appendChild(splitBtn);
      actions.appendChild(renBtn);
      actions.appendChild(delBtn);
      item.appendChild(metaWrap);
      item.appendChild(actions);
      item.onclick = () => {
        if (window.StudioModules?.SplitChat?.routeSessionClick?.(s.id, label)) return;
        selectSession(s.id, label);
      };
      window.StudioModules?.SplitChat?.attachDragToSessionItem?.(item, s.id, label);
      frag.appendChild(item);
    }
    el.innerHTML = '';
    el.appendChild(frag);
    el.scrollTop = prevScrollTop;
    window.StudioModules?.SplitChat?.refreshSessions?.();
    return true;
  } catch {
    return false;
  }
}

function extractMessageTextAndImages(m) {
  let text = '';
  const images = [];
  const rawContent = m?.content;
  if (typeof rawContent === 'string') {
    text = rawContent;
  } else if (Array.isArray(rawContent)) {
    const textParts = [];
    for (const part of rawContent) {
      if (typeof part === 'string') {
        textParts.push(part);
      } else if (part && typeof part === 'object') {
        if (part.type === 'text' && typeof part.text === 'string') {
          textParts.push(part.text);
        } else if (part.type === 'image_url') {
          const url = typeof part.image_url === 'string'
            ? part.image_url
            : part.image_url?.url;
          if (url) images.push(url);
        } else if (part.type === 'image' && (part.url || part.data)) {
          images.push(part.url || part.data);
        }
      }
    }
    text = textParts.join('\n');
  } else if (rawContent != null) {
    text = String(rawContent);
  }
  if (Array.isArray(m?.images)) {
    for (const img of m.images) {
      const url = typeof img === 'string' ? img : (img?.url || img?.image_url?.url);
      if (url && !images.includes(url)) images.push(url);
    }
  }
  return { text, images };
}

async function selectSession(id, label) {
  const switching = id !== currentSession;
  if (switching) {
    sessionEpoch++;
  } else if (getSessionStream(id)) {
    switchView('chat');
    syncCurrentSessionStreamUi();
    scrollChat(true);
    return;
  }
  const myEpoch = sessionEpoch;
  const hadLiveStreamBeforeFetch = Boolean(getSessionStream(id));
  currentSession = id;
  if (label) currentSessionTitle = label;
  syncCurrentSessionStreamUi();
  switchView('chat');
  if (label) $('#header-title').textContent = label;
  let foundInList = false;
  $$('#sessions .session-item').forEach((item) => {
    const isAct = item.dataset.sessionId === id;
    if (isAct) foundInList = true;
    item.classList.toggle('active', isAct);
  });
  if (!foundInList) {
    await refreshSessions();
  } else {
    lastSessionsSig = '';
    window.StudioModules?.SplitChat?.refreshSessions?.();
  }
  const fetchSessionMessages = async () => {
    try {
      const r = await apiFetch(`/api/sessions/${encodeURIComponent(id)}/messages`);
      if (r.ok) {
        const parsed = await r.json().catch(() => []);
        if (Array.isArray(parsed)) return parsed;
      }
    } catch {}
    return [];
  };
  let msgs = await fetchSessionMessages();
  if (currentSession !== id || myEpoch !== sessionEpoch) return;
  let liveStream = getSessionStream(id);
  if (hadLiveStreamBeforeFetch && !liveStream) {
    // The background turn completed while /messages was in flight; re-fetch
    // once so the newly persisted assistant reply is guaranteed to appear.
    msgs = await fetchSessionMessages();
    if (currentSession !== id || myEpoch !== sessionEpoch) return;
    liveStream = getSessionStream(id);
  }
  const banner = $('#morning-brief-banner');
  const empty = $('#empty-state');
  const chat = $('#chat');
  chat.innerHTML = '';
  if (banner) chat.appendChild(banner);
  if (empty) {
    empty.classList.add('hidden');
    chat.appendChild(empty);
  }
  let rendered = 0;
  let estChars = 0;
  const assistantRows = [];
  for (const m of msgs) {
    if (m.role === 'system' || m.role === 'tool') continue;
    const { text: rawText, images: imgs } = extractMessageTextAndImages(m);
    const body = rawText.trim();
    const reasoning = (m.reasoning_content || '').trim();
    if (m.role === 'assistant' && !body && !reasoning && imgs.length === 0) continue;
    estChars += body.length + reasoning.length;
    const atts = imgs.map((url, idx) => ({
      kind: 'image',
      name: `image-${idx + 1}`,
      dataUrl: resolveAssetSrc(url),
    }));
    const row = addMessage(m.role === 'user' ? 'user' : 'assistant', rawText, false, atts, { deferLayout: true });
    if (m.role === 'user' && body) {
      lastUserPrompt = body;
    }
    if (m.role === 'assistant') {
      if (Array.isArray(m.tir_hops) && m.tir_hops.length > 0) {
        const act = ensureTirBar(row);
        for (const hop of m.tir_hops) {
          renderTirHopChip(act, hop);
        }
      }
      if (reasoning) {
        const panel = createReasoningPanel(false);
        panel.setComplete(reasoning, 0, null);
        row.insertBefore(panel.el, row.querySelector('.bubble'));
      }
      assistantRows.push(row);
    }
    rendered++;
  }
  liveStream = getSessionStream(id);
  if (liveStream) {
    if (empty) empty.classList.add('hidden');
    if (liveStream.userRow && rendered <= (liveStream.baseRenderedCount ?? -1)) {
      chat.appendChild(liveStream.userRow);
      rendered++;
    }
    if (liveStream.userText) {
      lastUserPrompt = liveStream.userText;
    }
    if (liveStream.row) {
      chat.appendChild(liveStream.row);
      rendered++;
    }
    if (Array.isArray(liveStream.extraNodes)) {
      for (const node of liveStream.extraNodes) {
        if (node && !node.dataset?.dismissed) {
          chat.appendChild(node);
        }
      }
    }
    liveStream.flushRender?.();
    syncEmptyChatLayout();
    updateKvMeter({ tokens: Math.round(estChars / 4) });
    scrollChat(true);
    requestAnimationFrame(() => scrollChat(true));
    syncCurrentSessionStreamUi();
  } else if (rendered === 0) {
    resetChatView();
    updateKvMeter({ tokens: 0 });
  } else {
    syncEmptyChatLayout();
    updateKvMeter({ tokens: Math.round(estChars / 4) });
    const lastAssist = assistantRows[assistantRows.length - 1];
    if (lastAssist && lastUserPrompt) {
      let foot = lastAssist.querySelector('.msg-footer');
      if (!foot) {
        foot = document.createElement('div');
        foot.className = 'msg-footer';
        lastAssist.appendChild(foot);
      }
      attachRetryButton(foot, lastUserPrompt);
    }
    scrollChat(true);
    requestAnimationFrame(() => scrollChat(true));
  }
  const curSess = cachedSessions.find((x) => x.id === id);
  renderedSessionSig = curSess ? `${curSess.message_count}:${curSess.updated_at}` : '';
  studioEmit('session:changed', id);

  // Restore Undo Turn checkpoint buttons across session reloads
  if (assistantRows.length > 0) {
    try {
      const cpRes = await apiFetch(`/api/checkpoints/${encodeURIComponent(id)}`);
      if (cpRes.ok && currentSession === id) {
        const cpData = await cpRes.json().catch(() => ({}));
        const cps = Array.isArray(cpData) ? cpData : (Array.isArray(cpData.checkpoints) ? cpData.checkpoints : []);
        if (cps.length > 0) {
          const count = Math.min(cps.length, assistantRows.length);
          const cpSlice = cps.slice(cps.length - count);
          const rowSlice = assistantRows.slice(assistantRows.length - count);
          for (let i = 0; i < count; i++) {
            const row = rowSlice[i];
            let foot = row.querySelector('.msg-footer');
            if (!foot) {
              foot = document.createElement('div');
              foot.className = 'msg-footer';
              row.appendChild(foot);
            }
            window.StudioModules?.HarnessErgonomics?.attachUndoCheckpointButton?.(foot, cpSlice[i], id);
          }
        }
      }
    } catch {}
  }
}

/* ── Chat UI Components (ReasoningPanel, TIR Pills, Approvals) ──────────── */

let chatPinnedToBottom = true;
let lastChatScrollTop = 0;
let lastProgrammaticScrollTop = -1;
let programmaticScrollUntil = 0;

function unpinChatScroll() {
  chatPinnedToBottom = false;
  programmaticScrollUntil = 0;
  lastProgrammaticScrollTop = -1;
}

function updateScrollLatestPill() {
  const sc = $('#chat-scroll');
  const pill = $('#scroll-latest-btn');
  if (!sc || !pill) return;
  const distFromBottom = sc.scrollHeight - sc.scrollTop - sc.clientHeight;
  const now = performance.now();
  const isProgrammatic =
    now < programmaticScrollUntil &&
    lastProgrammaticScrollTop >= 0 &&
    Math.abs(sc.scrollTop - lastProgrammaticScrollTop) <= 4;
  if (distFromBottom <= 36) {
    chatPinnedToBottom = true;
  } else if (!isProgrammatic && sc.scrollTop < lastChatScrollTop - 2) {
    chatPinnedToBottom = false;
  }
  lastChatScrollTop = sc.scrollTop;
  pill.classList.toggle('hidden', chatPinnedToBottom || distFromBottom <= 48);
}

function scrollChat(force = false) {
  const sc = $('#chat-scroll');
  if (!sc) return;
  if (force || chatPinnedToBottom) {
    chatPinnedToBottom = true;
    sc.scrollTop = sc.scrollHeight;
    lastChatScrollTop = sc.scrollTop;
    lastProgrammaticScrollTop = sc.scrollTop;
    programmaticScrollUntil = performance.now() + 80;
    $('#scroll-latest-btn')?.classList.add('hidden');
  } else {
    updateScrollLatestPill();
  }
}

/* ── Reactive Synthwave Hairline & Liquid-Ink DOM Prism Helpers ──────────── */

let hairlineRippleTimer = null;
let cachedMsgWidth = 680;
function triggerHairlineRipple(ta) {
  const hl = $('#composer-hairline');
  if (!hl) return;
  const pos = ta?.selectionStart ?? 0;
  const lineStart = (ta?.value || '').lastIndexOf('\n', Math.max(0, pos - 1)) + 1;
  const col = Math.max(0, pos - lineStart);
  const estCols = Math.max(24, Math.floor((cachedMsgWidth - 16) / 8.2));
  const pct = Math.max(4, Math.min(96, (col / estCols) * 100));
  hl.style.setProperty('--ripple-x', `${pct.toFixed(1)}%`);
  if (typeof hl.animate === 'function') {
    hl.animate([{ opacity: 1 }, { opacity: 0.35 }], { duration: 420, easing: 'ease-out' });
  } else {
    hl.classList.add('ripple');
    clearTimeout(hairlineRippleTimer);
    hairlineRippleTimer = setTimeout(() => hl.classList.remove('ripple'), 440);
  }
}

let hairlineSweepTimer = null;
function triggerHairlineSweep() {
  const hl = $('#composer-hairline');
  if (!hl) return;
  hl.classList.remove('done-breath', 'send-sweep');
  void hl.offsetWidth;
  hl.classList.add('send-sweep');
  clearTimeout(hairlineSweepTimer);
  hairlineSweepTimer = setTimeout(() => hl.classList.remove('send-sweep'), 500);
}

let hairlineDoneTimer = null;
function triggerHairlineDone() {
  const hl = $('#composer-hairline');
  if (!hl) return;
  hl.classList.remove('send-sweep', 'done-breath');
  void hl.offsetWidth;
  hl.classList.add('done-breath');
  clearTimeout(hairlineDoneTimer);
  hairlineDoneTimer = setTimeout(() => hl.classList.remove('done-breath'), 680);
}

function decorateInkTip(bub, cooling = false) {
  if (!bub) return;
  const walker = document.createTreeWalker(bub, NodeFilter.SHOW_TEXT);
  let lastInlineText = null;
  let lastAnyText = null;
  let node;
  while ((node = walker.nextNode())) {
    if (!node.nodeValue || !node.nodeValue.trim()) continue;
    lastAnyText = node;
    const parent = node.parentElement;
    if (parent && !parent.closest('pre, code, button, .html-card, .code-wrap, script, style')) {
      lastInlineText = node;
    }
  }

  if (lastInlineText && lastInlineText === lastAnyText) {
    const val = lastInlineText.nodeValue;
    const trailLen = Math.min(28, val.length);
    const splitAt = val.length - trailLen;
    const frag = document.createDocumentFragment();
    if (splitAt > 0) {
      frag.appendChild(document.createTextNode(val.slice(0, splitAt)));
    }
    const wake = document.createElement('span');
    wake.className = cooling ? 'ink-wake cooling' : 'ink-wake';
    wake.textContent = val.slice(splitAt);
    frag.appendChild(wake);
    if (!cooling) {
      const cur = document.createElement('span');
      cur.className = 'ink-cursor';
      frag.appendChild(cur);
    }
    lastInlineText.parentNode.replaceChild(frag, lastInlineText);
  } else if (!cooling && lastAnyText && lastAnyText.parentElement) {
    const cur = document.createElement('span');
    cur.className = 'ink-cursor';
    lastAnyText.parentElement.appendChild(cur);
  }
}

let pendingAttachments = [];
function fmtAttachSize(n) {
  if (n < 1024) return `${n} B`;
  if (n < 1048576) return `${(n / 1024).toFixed(1)} KB`;
  return `${(n / 1048576).toFixed(1)} MB`;
}
function readFileDataUrl(file) {
  return new Promise((resolve, reject) => {
    const r = new FileReader();
    r.onload = () => resolve(String(r.result || ''));
    r.onerror = () => reject(r.error);
    r.readAsDataURL(file);
  });
}
async function compressImageAttachment(file, dataUrl) {
  if (file.size <= 1200000 || file.type === 'image/gif') {
    return { dataUrl, mime: file.type || 'image/png' };
  }
  try {
    const img = await new Promise((resolve, reject) => {
      const el = new Image();
      el.onload = () => resolve(el);
      el.onerror = reject;
      el.src = dataUrl;
    });
    const maxDim = 1600;
    const scale = Math.min(1, maxDim / Math.max(img.width, img.height));
    const canvas = document.createElement('canvas');
    canvas.width = Math.max(1, Math.round(img.width * scale));
    canvas.height = Math.max(1, Math.round(img.height * scale));
    canvas.getContext('2d').drawImage(img, 0, 0, canvas.width, canvas.height);
    return { dataUrl: canvas.toDataURL('image/jpeg', 0.86), mime: 'image/jpeg' };
  } catch {
    return { dataUrl, mime: file.type || 'image/png' };
  }
}
function renderAttachTray() {
  const tray = $('#attach-tray');
  if (!tray) return;
  tray.innerHTML = '';
  tray.classList.toggle('hidden', pendingAttachments.length === 0);
  pendingAttachments.forEach((a, idx) => {
    const remove = () => { pendingAttachments.splice(idx, 1); renderAttachTray(); };
    if (a.kind === 'image') {
      const box = document.createElement('div');
      box.className = 'att-thumb';
      const img = document.createElement('img');
      img.src = a.dataUrl;
      img.alt = a.name;
      img.onclick = () => openLightbox?.(a.dataUrl, a.name);
      const x = document.createElement('button');
      x.className = 'att-x';
      x.type = 'button';
      x.textContent = '×';
      x.onclick = remove;
      box.appendChild(img);
      box.appendChild(x);
      tray.appendChild(box);
    } else {
      const chip = document.createElement('div');
      chip.className = 'att-file';
      chip.innerHTML = `<span>📎</span><span class="att-name">${escHtml(a.name)}</span><span class="att-size">${escHtml(a.sizeLabel)}</span>`;
      const x = document.createElement('button');
      x.className = 'att-x';
      x.type = 'button';
      x.textContent = '×';
      x.onclick = remove;
      chip.appendChild(x);
      tray.appendChild(chip);
    }
  });
}
async function ingestDroppedOrPickedFiles(fileList) {
  const list = Array.from(fileList || []);
  for (const file of list) {
    if (pendingAttachments.length >= 8) break;
    if (file.size > 100 * 1024 * 1024) continue;
    try {
      const rawUrl = await readFileDataUrl(file);
      const isImg = (file.type || '').startsWith('image/') || /\.(png|jpe?g|webp|gif|bmp)$/i.test(file.name);
      if (isImg) {
        const { dataUrl, mime } = await compressImageAttachment(file, rawUrl);
        pendingAttachments.push({ kind: 'image', name: file.name || 'image.png', mime, dataUrl, sizeLabel: fmtAttachSize(file.size) });
      } else {
        pendingAttachments.push({ kind: 'file', name: file.name || 'file.bin', mime: file.type || 'application/octet-stream', dataUrl: rawUrl, sizeLabel: fmtAttachSize(file.size) });
      }
    } catch {}
  }
  renderAttachTray();
}

function attachRetryButton(foot, promptText) {
  if (!foot || !promptText || foot.querySelector('.retry-btn')) return;
  const retryBtn = document.createElement('button');
  retryBtn.type = 'button';
  retryBtn.className = 'fb-btn retry-btn';
  retryBtn.title = 'Regenerate response';
  retryBtn.textContent = '↻ Retry';
  retryBtn.onclick = () => {
    if (busy) return;
    const ta = $('#msg');
    if (!ta) return;
    ta.value = promptText;
    ta.dispatchEvent(new Event('input', { bubbles: true }));
    send();
  };
  foot.appendChild(retryBtn);
}

function addMessage(role, content, animate = false, attachments = [], opts = {}) {
  const detached = Boolean(opts.detached);
  if (!detached) {
    const empty = $('#empty-state');
    if (empty) empty.classList.add('hidden');
  }
  const chat = $('#chat');
  const row = document.createElement('div');
  row.className = `msg-row ${role}` + (animate ? ' entering' : '');
  const bubble = document.createElement('div');
  bubble.className = 'bubble' + (role === 'assistant' ? ' md' : '');
  if (attachments && attachments.length) {
    const attBox = document.createElement('div');
    attBox.className = 'msg-attachments';
    for (const a of attachments) {
      if (a.kind === 'image' && a.dataUrl) {
        const img = document.createElement('img');
        img.className = 'msg-att-img';
        img.src = a.dataUrl;
        img.alt = a.name || 'image';
        img.onclick = () => openLightbox?.(a.dataUrl, a.name || 'image');
        attBox.appendChild(img);
      } else {
        const chip = document.createElement('span');
        chip.className = 'msg-att-chip';
        chip.textContent = `📎 ${a.name || 'file'}${a.sizeLabel ? ` · ${a.sizeLabel}` : ''}`;
        attBox.appendChild(chip);
      }
    }
    bubble.appendChild(attBox);
  }
  if (role === 'assistant') {
    if (!content && !(attachments && attachments.length)) {
      bubble.classList.add('hidden');
    } else if (content) {
      bubble.innerHTML = renderMarkdown(content, false);
    }
  } else if (content) {
    const txt = document.createElement('div');
    txt.textContent = content;
    bubble.appendChild(txt);
  }
  row.appendChild(bubble);

  if (role === 'user' && content && content.trim()) {
    const actions = document.createElement('div');
    actions.className = 'user-actions';
    const copyBtn = document.createElement('button');
    copyBtn.type = 'button';
    copyBtn.className = 'fb-btn';
    copyBtn.textContent = 'Copy';
    copyBtn.title = 'Copy prompt';
    copyBtn.onclick = () => {
      copyToClipboard(content, () => {
        copyBtn.textContent = 'Copied';
        setTimeout(() => { copyBtn.textContent = 'Copy'; }, 1200);
      });
    };
    const editBtn = document.createElement('button');
    editBtn.type = 'button';
    editBtn.className = 'fb-btn';
    editBtn.textContent = 'Edit';
    editBtn.title = 'Load into composer to edit & re-run';
    editBtn.onclick = () => {
      const ta = $('#msg');
      if (!ta) return;
      ta.value = content;
      ta.dispatchEvent(new Event('input', { bubbles: true }));
      ta.focus();
      ta.setSelectionRange(ta.value.length, ta.value.length);
    };
    actions.appendChild(copyBtn);
    actions.appendChild(editBtn);
    row.appendChild(actions);
  }

  if (!detached) {
    chat.appendChild(row);
    if (!opts.deferLayout) {
      syncEmptyChatLayout();
      scrollChat(animate || role === 'user');
    }
  }
  if (animate) {
    setTimeout(() => row.classList.remove('entering'), 620);
  }
  return row;
}

function createReasoningPanel(autoOpen) {
  const el = document.createElement('div');
  el.className = 'reasoning-panel thinking' + (autoOpen ? ' open' : '');
  const head = document.createElement('button');
  head.className = 'reasoning-head';
  head.type = 'button';
  head.innerHTML = `<span class="reason-pulse"></span><span class="reason-label">Thinking…</span><span class="reason-chev">▸</span>`;
  const body = document.createElement('div');
  body.className = 'reasoning-body';
  let userToggled = false;
  head.onclick = () => {
    userToggled = true;
    el.classList.toggle('open');
  };
  el.appendChild(head);
  el.appendChild(body);
  const labelEl = head.querySelector('.reason-label');
  let pendingChunks = [];
  let reasonRaf = null;

  const flushPending = () => {
    reasonRaf = null;
    if (!pendingChunks.length) return;
    const text = pendingChunks.join('');
    pendingChunks = [];
    body.appendChild(document.createTextNode(text));
    if (el.classList.contains('open')) {
      body.scrollTop = body.scrollHeight;
    }
  };

  return {
    el,
    append(chunk) {
      if (!chunk) return;
      pendingChunks.push(chunk);
      if (!reasonRaf) {
        reasonRaf = requestAnimationFrame(flushPending);
      }
    },
    setLabel(text, whisper = '') {
      if (whisper) {
        labelEl.innerHTML = `${escHtml(text)}<span class="reason-whisper">— ${escHtml(whisper)}</span>`;
      } else {
        labelEl.textContent = text;
      }
    },
    setComplete(fullText, hopCount, elapsedSec) {
      if (reasonRaf) {
        cancelAnimationFrame(reasonRaf);
        reasonRaf = null;
      }
      el.classList.remove('thinking');
      if (fullText != null) {
        pendingChunks = [];
        body.textContent = fullText;
      } else {
        flushPending();
      }
      const parts = [];
      if (elapsedSec != null) parts.push(`Thought for ${elapsedSec}s`);
      else parts.push('Reasoning');
      if (hopCount > 0) parts.push(`${hopCount} step${hopCount === 1 ? '' : 's'}`);
      labelEl.textContent = parts.join(' · ');
      if (!userToggled) el.classList.remove('open');
    },
  };
}

function ensureTirBar(row) {
  let wrap = row.querySelector('.tir-activity');
  if (!wrap) {
    wrap = document.createElement('div');
    wrap.className = 'tir-activity';
    wrap._stats = { hops: 0, hopMs: 0, tools: 0, rollbacks: 0, folds: 0, batches: new Map() };

    const headRow = document.createElement('div');
    headRow.className = 'tir-activity-head';

    const summaryBtn = document.createElement('button');
    summaryBtn.type = 'button';
    summaryBtn.className = 'tir-summary-pill';
    summaryBtn.setAttribute('aria-expanded', 'false');
    summaryBtn.innerHTML = '<span class="tir-sum-text">⚡ Activity</span><span class="tir-sum-chev">▸</span>';
    summaryBtn.onclick = () => {
      const open = wrap.classList.toggle('expanded');
      summaryBtn.setAttribute('aria-expanded', open ? 'true' : 'false');
    };

    const splitBtn = document.createElement('button');
    splitBtn.type = 'button';
    splitBtn.className = 'tir-split-link';
    splitBtn.textContent = 'Inspector';
    splitBtn.title = 'Inspect steps in Inspector';
    splitBtn.onclick = () => openSplitCanvas({ tab: 'inside', title: 'TIR & Tool Trace', subtitle: 'Inner-loop hops and outer effects' });

    headRow.appendChild(summaryBtn);
    headRow.appendChild(splitBtn);

    const tray = document.createElement('div');
    tray.className = 'tir-chips-tray';

    wrap.appendChild(headRow);
    wrap.appendChild(tray);
    row.insertBefore(wrap, row.querySelector('.bubble'));

    wrap._refreshSummary = () => {
      const s = wrap._stats;
      const parts = [];
      const batchCount = s.batches ? s.batches.size : 0;
      if (s.hops > 0) {
        if (batchCount > 0) {
          parts.push(
            `⚡ ${s.hops} step${s.hops === 1 ? '' : 's'} (${batchCount} batch${batchCount === 1 ? '' : 'es'}) · ${s.hopMs.toFixed(0)}ms`
          );
        } else {
          parts.push(`⚡ ${s.hops} step${s.hops === 1 ? '' : 's'} · ${s.hopMs.toFixed(0)}ms`);
        }
      }
      if (s.tools > 0) parts.push(`${s.tools} change${s.tools === 1 ? '' : 's'}`);
      if (s.rollbacks > 0) parts.push(`${s.rollbacks} rollback${s.rollbacks === 1 ? '' : 's'}`);
      if (s.folds > 0) parts.push(`${s.folds} compacted`);
      const label = summaryBtn.querySelector('.tir-sum-text');
      if (label) label.textContent = parts.join(' · ') || '⚡ Activity';
    };
  }
  return wrap;
}

function renderTirHopChip(act, ev) {
  const ms = Number(ev.latency_ms || 0);
  const ok = ev.ok !== false;
  const tool = ev.tool || 'tir';
  const summary = ev.summary || '';
  const tray = act.querySelector('.tir-chips-tray');
  if (!tray) return;

  act._stats.hops += 1;
  act._stats.hopMs += ms;

  const batchId = ev.batch_id ? String(ev.batch_id).trim() : '';
  if (batchId) {
    let group = act._stats.batches.get(batchId);
    if (!group) {
      const details = document.createElement('details');
      details.className = 'tir-batch-group';
      details.dataset.batchId = batchId;

      const sum = document.createElement('summary');
      sum.className = 'tir-chip tir-batch-summary ok';

      const list = document.createElement('div');
      list.className = 'tir-batch-calls';

      details.appendChild(sum);
      details.appendChild(list);
      tray.appendChild(details);

      group = {
        id: batchId,
        count: 0,
        parallel: 0,
        serialized: 0,
        errCount: 0,
        sumMs: 0,
        maxMs: 0,
        wallMs: null,
        details,
        sum,
        list,
      };
      act._stats.batches.set(batchId, group);
    }

    group.count += 1;
    group.sumMs += ms;
    if (ms > group.maxMs) group.maxMs = ms;
    if (!ok) group.errCount += 1;
    if (ev.execution_mode === 'parallel') group.parallel += 1;
    else if (ev.execution_mode === 'serialized') group.serialized += 1;
    if (ev.batch_wall_ms != null && Number.isFinite(Number(ev.batch_wall_ms))) {
      group.wallMs = Number(ev.batch_wall_ms);
    }

    const callItem = document.createElement('div');
    callItem.className = 'tir-batch-call ' + (ok ? 'ok' : 'err');
    const modeTag = ev.execution_mode
      ? `<span class="tir-batch-mode ${escHtml(ev.execution_mode)}">${escHtml(ev.execution_mode)}</span>`
      : '';
    const callTag = ev.call_id
      ? `<span class="tir-batch-call-id">${escHtml(ev.call_id)}</span>`
      : '';
    callItem.innerHTML =
      `<span class="tir-batch-call-tool">${ok ? '✓' : '✗'} ${escHtml(tool)}</span>` +
      modeTag +
      callTag +
      `<span class="tir-chip-ms">${ms.toFixed(1)}ms</span>` +
      (summary ? `<span class="tir-chip-sum">${escHtml(summary)}</span>` : '');
    callItem.title = `${tool}${ev.call_id ? ` [${ev.call_id}]` : ''}: ${summary}`;
    group.list.appendChild(callItem);

    const displayMs = group.wallMs != null ? group.wallMs : group.maxMs;
    const modeSummary = [];
    if (group.parallel > 0) modeSummary.push(`${group.parallel} parallel`);
    if (group.serialized > 0) modeSummary.push(`${group.serialized} serial`);
    if (group.errCount > 0) modeSummary.push(`${group.errCount} err`);
    const metaStr = modeSummary.length ? ` · ${modeSummary.join(', ')}` : '';
    group.sum.className = 'tir-chip tir-batch-summary ' + (group.errCount > 0 ? 'err' : 'ok');
    group.sum.innerHTML =
      `<span>⚡ Batch (${group.count} call${group.count === 1 ? '' : 's'}${escHtml(metaStr)})</span>` +
      `<span class="tir-chip-ms">${displayMs.toFixed(1)}ms</span>`;
  } else {
    const chip = document.createElement('span');
    chip.className = 'tir-chip ' + (ok ? 'ok' : 'err');
    chip.title = `${tool}: ${summary}`;
    chip.innerHTML = `<span>⚡ ${escHtml(tool)}</span><span class="tir-chip-ms">${ms.toFixed(1)}ms</span>${summary ? `<span class="tir-chip-sum">${escHtml(summary)}</span>` : ''}`;
    tray.appendChild(chip);
  }
  act._refreshSummary();
}

function ensureFileAttachBar(row) {
  let bar = row.querySelector('.file-attach-bar');
  if (!bar) {
    bar = document.createElement('div');
    bar.className = 'file-attach-bar';
    row.insertBefore(bar, row.querySelector('.bubble'));
  }
  return bar;
}

async function consumeSseStream(res, onToolExecuted, streamCtx = null) {
  const streamEpoch = streamCtx?.streamEpoch ?? sessionEpoch;
  const streamEntry = streamCtx?.streamEntry || null;
  let streamSessionId = streamEntry?.sessionId ?? streamCtx?.streamSessionId ?? currentSession;
  const getStreamSessionId = () => streamEntry?.sessionId || streamSessionId || null;
  const isCancelledStream = () => Boolean(streamEntry?.abort?.signal?.aborted);
  const isVisibleSession = () => {
    if (isCancelledStream()) return false;
    const sid = getStreamSessionId();
    if (sid) return currentSession === sid;
    return streamEpoch === sessionEpoch;
  };
  const stepList = streamEntry?.steps || lastTurnSteps;

  if (!res || !res.ok) {
    let detail = res ? `HTTP ${res.status}` : 'No response from backend';
    try {
      const txt = await res.text();
      if (txt) {
        try {
          const parsed = JSON.parse(txt);
          detail = parsed.error || parsed.message || detail;
        } catch {
          detail = txt.trim().slice(0, 300) || detail;
        }
      }
    } catch {}
    if (isVisibleSession()) {
      addMessage('assistant', `> **Request failed:** ${detail}`);
    } else if (!isCancelledStream()) {
      showToast(`Background session failed: ${detail}`, 'warn');
    }
    return { sawDone: false, sawError: true };
  }
  if (!res.body) {
    if (isVisibleSession()) {
      addMessage('assistant', '> **Stream error:** Backend returned an empty response body.');
    }
    return { sawDone: false, sawError: true };
  }

  const row = addMessage('assistant', '', false, [], { detached: !isVisibleSession() });
  const showThinking = Boolean($('#show-thinking')?.checked);
  const reasoning = createReasoningPanel(showThinking);
  row.insertBefore(reasoning.el, row.querySelector('.bubble'));
  if (streamEntry) {
    streamEntry.row = row;
  }

  let rawMarkdown = '';
  let rawReasoning = '';
  let hopCount = 0;
  let hopMs = 0;
  let subagentCount = 0;
  let turnCheckpoint = null;
  let turnFooter = null;
  let collapsedOnContent = false;
  let sawDone = false;
  let sawError = false;
  const startedAt = performance.now();

  const latestReasoningWhisper = () => {
    if (!rawReasoning) return '';
    const lines = rawReasoning.split('\n');
    for (let i = lines.length - 1; i >= 0; i--) {
      const s = lines[i].trim();
      if (s) return s.length > 56 ? '…' + s.slice(-56) : s;
    }
    return '';
  };

  const elapsedTimer = setInterval(() => {
    const sec = ((performance.now() - startedAt) / 1000).toFixed(1);
    const hopStr = hopCount > 0 ? ` · ${hopCount} TIR (${hopMs.toFixed(0)}ms)` : '';
    if (!rawMarkdown) {
      reasoning.setLabel(`Thinking · ${sec}s${hopStr}`, latestReasoningWhisper());
    }
  }, 150);

  let lastPaintTs = 0;
  let lastRenderedLen = 0;
  let finalizedMarkdown = false;
  let committedBlockTexts = [];
  let inkRaf = null;
  let inkTimer = null;
  const STREAM_FRAME_MS = 33; // ~30Hz calm incremental paint cadence

  const ensureStreamContainers = (bub) => {
    let stableWrap = bub.querySelector(':scope > .md-stable');
    let tailWrap = bub.querySelector(':scope > .md-tail');
    if (!stableWrap) {
      bub.innerHTML = '';
      stableWrap = document.createElement('div');
      stableWrap.className = 'md-stable';
      tailWrap = document.createElement('div');
      tailWrap.className = 'md-tail';
      bub.appendChild(stableWrap);
      bub.appendChild(tailWrap);
    }
    return { stableWrap, tailWrap };
  };

  const paintMarkdownFrame = (isStreaming, cooling = false) => {
    if (!rawMarkdown) return;
    if (!isStreaming) finalizedMarkdown = true;
    const bub = row.querySelector('.bubble');
    bub.classList.remove('hidden');

    // Standalone raw HTML / raw inline SVG documents need full-doc handling on final paint
    if (!isStreaming && !rawMarkdown.includes('```') &&
        (/^\s*(?:<!doctype\s+html|<html[\s>])/i.test(rawMarkdown) || /<svg[\s\S]*?<\/svg>/i.test(rawMarkdown))) {
      bub.innerHTML = renderMarkdown(rawMarkdown, false);
      decorateInkTip(bub, cooling);
      if (isVisibleSession()) scrollChat();
      return;
    }

    const { stableWrap, tailWrap } = ensureStreamContainers(bub);
    const { stable, tail } = splitStableMarkdownBlocks(rawMarkdown);

    // Reconcile committed blocks monotonically from the first divergent index so a
    // mid-stream block merge (e.g. partial list marker) can never duplicate or drop content.
    let divergeIdx = 0;
    while (
      divergeIdx < committedBlockTexts.length &&
      divergeIdx < stable.length &&
      committedBlockTexts[divergeIdx] === stable[divergeIdx]
    ) {
      divergeIdx++;
    }
    while (stableWrap.children.length > divergeIdx) {
      stableWrap.removeChild(stableWrap.lastElementChild);
    }
    committedBlockTexts.length = divergeIdx;
    for (let idx = divergeIdx; idx < stable.length; idx++) {
      const blockEl = document.createElement('div');
      blockEl.className = 'md-block';
      blockEl.dataset.mdIdx = String(idx);
      blockEl.innerHTML = renderMarkdown(stable[idx], false);
      stableWrap.appendChild(blockEl);
      committedBlockTexts.push(stable[idx]);
    }

    if (tail.trim()) {
      tailWrap.innerHTML = renderMarkdown(tail, isStreaming);
      decorateInkTip(tailWrap, cooling);
    } else {
      tailWrap.innerHTML = '';
      if (cooling && stableWrap.lastElementChild) {
        decorateInkTip(stableWrap.lastElementChild, true);
      }
    }
    if (isVisibleSession()) scrollChat();
  };

  const runPaintTick = (ts) => {
    inkRaf = null;
    if (rawMarkdown.length === lastRenderedLen) return;
    const elapsed = ts - lastPaintTs;
    if (elapsed < STREAM_FRAME_MS) {
      if (!inkTimer) {
        inkTimer = setTimeout(() => {
          inkTimer = null;
          scheduleMarkdownRender();
        }, Math.max(8, STREAM_FRAME_MS - elapsed));
      }
      return;
    }
    lastPaintTs = ts;
    lastRenderedLen = rawMarkdown.length;
    paintMarkdownFrame(true, false);
  };

  const scheduleMarkdownRender = () => {
    if (!inkRaf && !inkTimer) {
      inkRaf = requestAnimationFrame(runPaintTick);
    }
  };

  const flushMarkdown = (streaming) => {
    if (inkRaf) { cancelAnimationFrame(inkRaf); inkRaf = null; }
    if (inkTimer) { clearTimeout(inkTimer); inkTimer = null; }
    if (!rawMarkdown) return;
    lastRenderedLen = rawMarkdown.length;
    paintMarkdownFrame(streaming, !streaming);
  };
  if (streamEntry) {
    streamEntry.flushRender = () => {
      if (rawMarkdown) flushMarkdown(true);
    };
  }

  const reader = res.body.getReader();
  const dec = new TextDecoder();
  let buf = '';
  let pendingCr = false;
  let firstChunk = true;
  let bwToolHtmlActive = false;
  let bwInlineHtmlActive = false;
  let bwLastInlinePush = 0;

  const extractStreamingHtmlFence = (md) => {
    const openRe = /```(html?|svg)[ \t]*\n/gi;
    let m;
    let last = null;
    while ((m = openRe.exec(md)) !== null) {
      last = { lang: (m[1] || 'html').toLowerCase(), start: m.index + m[0].length };
    }
    if (!last) return null;
    const rest = md.slice(last.start);
    const closeIdx = rest.indexOf('\n```');
    const html = closeIdx === -1 ? rest : rest.slice(0, closeIdx);
    if (html.trim().length < 32) return null;
    return { lang: last.lang, html, closed: closeIdx !== -1 };
  };

  const dispatchSseFrame = async (frame) => {
    if (isCancelledStream()) return;
    const payload = parseSseDataPayload(frame);
    if (payload === null) return;
    let ev;
    try { ev = JSON.parse(payload); } catch { return; }
    const kind = ev.event || ev.type;
    const activeSid = getStreamSessionId();

    if (kind === 'reasoning_delta') {
      if (isVisibleSession()) document.body.dataset.workMode = 'thinking';
      const chunk = ev.text || '';
      if (chunk) {
        rawReasoning += chunk;
        reasoning.append(chunk);
      }
    } else if (kind === 'content_delta') {
      const chunk = ev.text || '';
      if (chunk) {
        if (!collapsedOnContent) {
          collapsedOnContent = true;
          const sec = ((performance.now() - startedAt) / 1000).toFixed(1);
          reasoning.setComplete(null, hopCount, sec);
        }
        rawMarkdown += chunk;
        if (isVisibleSession()) {
          const inCodeFence = ((rawMarkdown.match(/```/g) || []).length % 2) === 1;
          document.body.dataset.workMode = inCodeFence ? 'coding' : 'writing';
        }
        scheduleMarkdownRender();
        if (!bwToolHtmlActive && isVisibleSession()) {
          const nowMs = performance.now();
          if (nowMs - bwLastInlinePush >= 260) {
            const fence = extractStreamingHtmlFence(rawMarkdown);
            if (fence) {
              bwLastInlinePush = nowMs;
              bwInlineHtmlActive = true;
              window.StudioModules?.BuildWatchPanel?.pushLiveHtml?.({
                session: activeSid || currentSession,
                path: fence.lang === 'svg' ? 'chat-preview.svg' : 'chat-preview.html',
                html: fence.html,
                bytes: fence.html.length,
                tool: 'chat',
                streaming: !fence.closed,
                keepAfterDone: true,
              });
            }
          }
        }
      }
    } else if (kind === 'tool_call_progress') {
      if (isVisibleSession()) {
        const H = window.ObsidianMouseHologram;
        const m = H?.classifyToolMode ? H.classifyToolMode(ev.tool || '') : 'coding';
        H?.setWorkMode ? H.setWorkMode(m, { tool: ev.tool || '' }) : (document.body.dataset.workMode = m);
      }
      const kb = (Number(ev.bytes || 0) / 1024).toFixed(1);
      reasoning.setLabel(`Drafting ${ev.tool || 'tool'} (${kb} KB)…`);
      if (typeof ev.preview_html === 'string' && ev.preview_html.length >= 48 && isVisibleSession()) {
        bwToolHtmlActive = true;
        window.StudioModules?.BuildWatchPanel?.pushLiveHtml?.({
          session: activeSid || currentSession,
          path: ev.preview_path || 'live-preview.html',
          html: ev.preview_html,
          bytes: Number(ev.bytes || ev.preview_html.length),
          tool: ev.tool || 'write_file',
          streaming: true,
          keepAfterDone: false,
        });
      }
    } else if (kind === 'tir_hop') {
      if (isVisibleSession()) {
        const H = window.ObsidianMouseHologram;
        const m = H?.classifyToolMode ? H.classifyToolMode(ev.tool || '') : 'coding';
        H?.setWorkMode ? H.setWorkMode(m, { tool: ev.tool || '' }) : (document.body.dataset.workMode = m);
      }
      hopCount += 1;
      const ms = Number(ev.latency_ms || 0);
      hopMs += ms;
      stepList.push({
        index: stepList.length + 1,
        kind: 'TIR hop',
        tool: ev.tool || 'tir',
        ms,
        ok: ev.ok !== false,
        summary: ev.summary || '',
      });
      if (liveTirEnabled) {
        const act = ensureTirBar(row);
        renderTirHopChip(act, ev);
        window.StudioModules?.WorkbenchOptics?.recordHop?.(row, {
          kind: 'tir_hop',
          tool: ev.tool || 'tir',
          ms,
          ok: ev.ok !== false,
          summary: ev.summary || '',
          batch_id: ev.batch_id || null,
          execution_mode: ev.execution_mode || null,
        });
      }
    } else if (kind === 'kv_rollback') {
      const reclaimed = Number(ev.tokens_reclaimed || ev.tokens || ev.tokens_saved || 0);
      if (isVisibleSession()) {
        updateKvMeter({ delta: -reclaimed, pulse: true });
        window.ObsidianMouseHologram?.triggerEmote?.('startle');
      }
      if (liveTirEnabled) {
        const act = ensureTirBar(row);
        act._stats.rollbacks += 1;
        const chip = document.createElement('span');
        chip.className = 'tir-chip warn';
        chip.textContent = `↩ KV rollback -${reclaimed} tok`;
        act.querySelector('.tir-chips-tray').appendChild(chip);
        act._refreshSummary();
        window.StudioModules?.WorkbenchOptics?.recordHop?.(row, {
          kind: 'kv_rollback',
          tool: 'kv_rollback',
          ms: 2,
          ok: true,
          tokens: reclaimed,
        });
      }
    } else if (kind === 'kv_fold') {
      const saved = Number(ev.tokens_saved || ev.tokens || 0);
      if (isVisibleSession()) updateKvMeter({ delta: -saved, pulse: true });
      if (liveTirEnabled) {
        const act = ensureTirBar(row);
        act._stats.folds += 1;
        const chip = document.createElement('span');
        chip.className = 'tir-chip ok';
        chip.textContent = `⤓ KV fold -${saved} tok`;
        act.querySelector('.tir-chips-tray').appendChild(chip);
        act._refreshSummary();
        window.StudioModules?.WorkbenchOptics?.recordHop?.(row, {
          kind: 'kv_fold',
          tool: 'kv_fold',
          ms: 1,
          ok: true,
          tokens: saved,
        });
      }
    } else if (kind === 'file_attached') {
      const bar = ensureFileAttachBar(row);
      const filePath = String(ev.path || '');
      const chip = document.createElement('a');
      chip.className = 'tir-chip ok';
      chip.href = `${API}/api/file?path=${encodeURIComponent(filePath)}`;
      chip.target = '_blank';
      chip.rel = 'noopener';
      chip.textContent = '📎 ' + (ev.label || ev.name || 'file');
      chip.title = filePath;
      bar.appendChild(chip);
      // Seamlessly flow attached HTML / SVG files directly into the chat page (size-capped)
      if (/\.(html?|svg)$/i.test(filePath)) {
        const ext = /\.svg$/i.test(filePath) ? 'svg' : 'html';
        apiFetch(`/api/file?path=${encodeURIComponent(filePath)}`)
          .then((r) => {
            if (!r.ok) return '';
            const cl = Number(r.headers.get('content-length') || 0);
            if (cl > MAX_HTML_PREVIEW_BYTES) return '';
            return r.text();
          })
          .then((htmlTxt) => {
            if (isCancelledStream() || !htmlTxt || !htmlTxt.trim()) return;
            if (new Blob([htmlTxt]).size > MAX_HTML_PREVIEW_BYTES) return;
            const slot = document.createElement('div');
            slot.className = 'inline-attached-artifact';
            slot.innerHTML = renderHtmlCard(ext, htmlTxt, false);
            const foot = row.querySelector('.msg-footer');
            if (foot) row.insertBefore(slot, foot);
            else row.appendChild(slot);
            if (isVisibleSession()) scrollChat();
          })
          .catch(() => {});
      }
    } else if (kind === 'tool_executed' && ev.outcome) {
      if (isVisibleSession() && ev.outcome.ok === false) {
        window.ObsidianMouseHologram?.setWorkMode?.('error');
        window.ObsidianMouseHologram?.triggerEmote?.('startle');
      }
      if (onToolExecuted) {
        onToolExecuted(ev.tool, ev.outcome);
      } else if (liveTirEnabled) {
        const act = ensureTirBar(row);
        act._stats.tools += 1;
        const chip = document.createElement('span');
        chip.className = 'tir-chip ' + (ev.outcome.ok ? 'ok' : 'err');
        chip.title = (ev.outcome.output || '').slice(0, 400);
        chip.textContent = `${ev.outcome.ok ? '✓' : '✗'} ${ev.tool}`;
        act.querySelector('.tir-chips-tray').appendChild(chip);
        act._refreshSummary();
      }
      window.StudioModules?.WorkbenchOptics?.recordEffect?.(row, {
        tool: ev.tool,
        ok: ev.outcome.ok !== false,
        status: ev.outcome.status || (ev.outcome.ok ? 'applied' : 'failed'),
        output: ev.outcome.output || '',
      });
      if (/^(write_file|edit_file|create_file|patch|write|edit|apply_verified_diff|apply_patch)$/i.test(String(ev.tool || ''))) {
        if (bwToolHtmlActive) {
          bwToolHtmlActive = false;
          window.StudioModules?.BuildWatchPanel?.clearLiveHtml?.(activeSid || currentSession, { keepAfterDone: false });
        }
        window.StudioModules?.BuildWatchPanel?.pollNow?.();
        setTimeout(() => window.StudioModules?.BuildWatchPanel?.pollNow?.(), 800);
      }
    } else if (kind === 'tool_call_pending' && ev.approval) {
      if (isVisibleSession()) window.ObsidianMouseHologram?.setWorkMode?.('alert');
      reasoning.setLabel(`Waiting for approval (${ev.approval.request?.kind || 'effect'})`);
      const targetBox = isVisibleSession() ? $('#chat') : (streamEntry?.extraHost || null);
      if (targetBox) {
        const apCard = makeApprovalCard(ev.approval, targetBox, activeSid);
        if (apCard && streamEntry?.extraNodes) {
          streamEntry.extraNodes.push(apCard);
        }
      }
      pollStatus(true);
    } else if (kind === 'todo_updated') {
      if (isVisibleSession()) {
        window.StudioModules?.HarnessErgonomics?.handleTodoUpdated?.(ev);
      }
    } else if (kind === 'ask_user') {
      if (isVisibleSession()) window.ObsidianMouseHologram?.setWorkMode?.('alert');
      reasoning.setLabel('Waiting for your clarification…');
      const targetBox = isVisibleSession() ? $('#chat') : (streamEntry?.extraHost || null);
      if (targetBox) {
        const askCard = window.StudioModules?.HarnessErgonomics?.handleAskUser?.(ev, targetBox);
        if (askCard && streamEntry?.extraNodes) {
          streamEntry.extraNodes.push(askCard);
        }
      }
    } else if (kind === 'subagent_start') {
      subagentCount += 1;
      if (isVisibleSession()) {
        window.ObsidianMouseHologram?.setWorkMode?.('swarm', { subagents: subagentCount });
      }
      stepList.push({
        index: stepList.length + 1,
        id: ev.id || null,
        kind: 'Subagent',
        tool: ev.role || ev.agent || ev.specialist || ev.name || 'specialist',
        ok: true,
        summary: ev.prompt_preview || ev.task || ev.goal || ev.summary || 'running…',
      });
      window.StudioModules?.SubagentsPanel?.handleSubagentStart?.(
        { ...ev, parent_session_id: ev.parent_session_id || activeSid || currentSession },
        row
      );
    } else if (kind === 'subagent_progress') {
      if (subagentCount === 0) subagentCount = 1;
      window.StudioModules?.SubagentsPanel?.handleSubagentProgress?.(
        { ...ev, parent_session_id: ev.parent_session_id || activeSid || currentSession },
        row
      );
    } else if (kind === 'subagent_done') {
      if (subagentCount === 0) subagentCount = 1;
      const stepEntry = stepList.find((s) => s.kind === 'Subagent' && ev.id && s.id === ev.id);
      if (stepEntry) {
        const st = String(ev.status || '').toLowerCase();
        stepEntry.ok = st === 'done' || st === 'ok' || st === 'completed' || st === 'stopped';
        stepEntry.summary = ev.summary || `${st} (${ev.tir_hops || 0} hops)`;
      }
      window.StudioModules?.SubagentsPanel?.handleSubagentDone?.(
        { ...ev, parent_session_id: ev.parent_session_id || activeSid || currentSession },
        row
      );
    } else if (kind === 'checkpoint_created') {
      turnCheckpoint = ev;
      if (turnFooter) {
        window.StudioModules?.HarnessErgonomics?.attachUndoCheckpointButton?.(turnFooter, turnCheckpoint, activeSid || currentSession);
      }
    } else if (kind === 'error') {
      sawError = true;
      rawMarkdown += `\n\n> **Error:** ${ev.message || 'unknown'}`;
      flushMarkdown(false);
    } else if (kind === 'done' && ev.trace) {
      sawDone = true;
      const resolvedSid = ev.trace.session_id || activeSid;
      if (ev.trace.session_id) {
        streamSessionId = ev.trace.session_id;
        if (streamEntry) {
          const prevKey = streamEntry.key;
          streamEntry.sessionId = ev.trace.session_id;
          if (prevKey && prevKey !== ev.trace.session_id && activeSessionStreams.get(prevKey) === streamEntry) {
            activeSessionStreams.delete(prevKey);
            streamEntry.key = ev.trace.session_id;
            activeSessionStreams.set(ev.trace.session_id, streamEntry);
          }
        }
        if (streamEpoch === sessionEpoch && !currentSession) {
          currentSession = ev.trace.session_id;
        }
      }
      const visibleAtDone = isVisibleSession();
      const totalSec = ((performance.now() - startedAt) / 1000).toFixed(1);
      if (!rawReasoning.trim() && hopCount === 0 && subagentCount === 0) {
        reasoning.el.remove();
      } else {
        reasoning.setComplete(null, hopCount, totalSec);
      }
      if (rawMarkdown) {
        flushMarkdown(false);
        if (!bwToolHtmlActive && visibleAtDone) {
          const fence = extractStreamingHtmlFence(rawMarkdown);
          if (fence) {
            window.StudioModules?.BuildWatchPanel?.pushLiveHtml?.({
              session: resolvedSid || currentSession,
              path: fence.lang === 'svg' ? 'chat-preview.svg' : 'chat-preview.html',
              html: fence.html,
              bytes: fence.html.length,
              tool: 'chat',
              streaming: false,
              keepAfterDone: true,
            });
          }
        }
      }
      if (bwToolHtmlActive) {
        bwToolHtmlActive = false;
        window.StudioModules?.BuildWatchPanel?.clearLiveHtml?.(resolvedSid || currentSession, { keepAfterDone: false });
        window.StudioModules?.BuildWatchPanel?.pollNow?.();
      } else if (bwInlineHtmlActive) {
        bwInlineHtmlActive = false;
      }
      if (visibleAtDone) {
        triggerHairlineDone();
        const trPrompt = Number(ev.trace.prompt_tokens || 0);
        const trComp = Number(ev.trace.completion_tokens || 0);
        const trCtx = Number(ev.trace.context_tokens || 0) || (trPrompt + trComp);
        const trCached = Number(ev.trace.cached_prompt_tokens || 0);
        if (trCtx > 0) {
          updateKvMeter({
            tokens: trCtx,
            hitPct: trPrompt > 0 ? (trCached / trPrompt) * 100 : undefined,
          });
        }
      }
      window.StudioModules?.WorkbenchOptics?.onTurnComplete?.(row, ev.trace, totalSec);

      const foot = document.createElement('div');
      foot.className = 'msg-footer';
      turnFooter = foot;
      const tokS = Number(ev.trace.decode_tok_s || 0).toFixed(0);
      const meta = document.createElement('span');
      meta.className = 'meta-txt';
      const stepCount = ev.trace.tir_hops?.length || 0;
      meta.textContent = `${stepCount} step${stepCount === 1 ? '' : 's'} · ${tokS} tok/s · ${totalSec}s`;
      foot.appendChild(meta);

      if (rawMarkdown.trim()) {
        const copyAns = document.createElement('button');
        copyAns.className = 'fb-btn';
        copyAns.title = 'Copy response';
        copyAns.textContent = 'Copy';
        copyAns.onclick = () => {
          copyToClipboard(rawMarkdown, () => {
            copyAns.textContent = 'Copied';
            setTimeout(() => { copyAns.textContent = 'Copy'; }, 1200);
          });
        };
        foot.appendChild(copyAns);
      }

      const retryPrompt = streamEntry?.userText || (visibleAtDone ? lastUserPrompt : '');
      if (retryPrompt) {
        attachRetryButton(foot, retryPrompt);
      }

      const rsiLocked = Boolean(window.StudioModules?.ScopeFrame?.isRsiExportLocked?.());
      const lockReason = window.StudioModules?.ScopeFrame?.getLockReason?.()
        || 'RSI feedback is disabled in vaulted scopes.';
      const up = document.createElement('button');
      up.className = 'fb-btn' + (rsiLocked ? ' btn-locked' : '');
      up.title = rsiLocked ? lockReason : 'Good response';
      up.textContent = rsiLocked ? '🔒 👍' : '👍';
      const down = document.createElement('button');
      down.className = 'fb-btn' + (rsiLocked ? ' btn-locked' : '');
      down.title = rsiLocked ? lockReason : 'Needs improvement';
      down.textContent = rsiLocked ? '🔒 👎' : '👎';
      const fbSessionId = resolvedSid || currentSession;
      const sendFb = async (fb, btn) => {
        if (window.StudioModules?.ScopeFrame?.isRsiExportLocked?.()) {
          showToast(window.StudioModules.ScopeFrame.getLockReason() || lockReason, 'info');
          return;
        }
        try {
          const r = await apiFetch('/api/rsi/feedback', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ session_id: fbSessionId, feedback: fb }),
          });
          if (!r.ok) {
            showToast(`Feedback failed (HTTP ${r.status}).`, 'warn');
            return;
          }
          btn.style.borderColor = fb === 'good' ? 'var(--green)' : 'var(--red)';
          loadRsi();
        } catch (err) {
          showToast(`Feedback failed: ${err.message}`, 'warn');
        }
      };
      up.onclick = () => sendFb('good', up);
      down.onclick = () => sendFb('bad', down);
      foot.appendChild(up);
      foot.appendChild(down);

      const cp = turnCheckpoint || ev.trace.checkpoint || null;
      if (cp) {
        window.StudioModules?.HarnessErgonomics?.attachUndoCheckpointButton?.(foot, cp, fbSessionId);
      }

      row.appendChild(foot);

      studioEmit('turn:completed', ev.trace);
      if (visibleAtDone && splitState.open && (splitState.tab === 'steps' || splitState.tab === 'inside')) {
        renderSplitCanvas();
      }
      await Promise.all([refreshSessions(), loadRsi(), pollStatus(true)]);
      // Pick up async model-generated thread title right after turn completion
      setTimeout(() => { refreshSessions(); }, 1500);
      if (isVisibleSession()) {
        syncRenderedSessionSig();
      }
    }
  };

  const appendAndDrainSse = async (rawChunk, isEof) => {
    let textChunk = rawChunk || '';
    if (firstChunk && textChunk.length > 0) {
      firstChunk = false;
      if (textChunk.charCodeAt(0) === 0xfeff) textChunk = textChunk.slice(1);
    }
    if (pendingCr) {
      textChunk = '\r' + textChunk;
      pendingCr = false;
    }
    if (!isEof && textChunk.endsWith('\r')) {
      pendingCr = true;
      textChunk = textChunk.slice(0, -1);
    }
    buf += textChunk.replace(/\r\n/g, '\n').replace(/\r/g, '\n');
    if (buf.length > MAX_SSE_BUFFER_CHARS) {
      throw new Error('SSE buffer exceeded maximum size limit');
    }
    let start = 0;
    let idx;
    while ((idx = buf.indexOf('\n\n', start)) !== -1) {
      const frame = buf.slice(start, idx);
      start = idx + 2;
      await dispatchSseFrame(frame);
      if (isCancelledStream()) break;
    }
    if (start > 0) buf = buf.slice(start);
    if (isEof && buf.trim() && !isCancelledStream()) {
      for (const tailFrame of buf.split('\n\n')) {
        if (tailFrame.trim()) {
          await dispatchSseFrame(tailFrame);
          if (isCancelledStream()) break;
        }
      }
      buf = '';
    }
  };

  try {
    while (true) {
      const { done, value } = await readChunkWithStallWatchdog(reader);
      if (done) {
        const tailText = dec.decode(new Uint8Array(0), { stream: false });
        await appendAndDrainSse(tailText, true);
        break;
      }
      const chunkText = dec.decode(value, { stream: true });
      await appendAndDrainSse(chunkText, false);
      if (isCancelledStream()) {
        try { await reader.cancel(); } catch {}
        break;
      }
    }
  } finally {
    clearInterval(elapsedTimer);
    if (inkRaf) { cancelAnimationFrame(inkRaf); inkRaf = null; }
    if (inkTimer) { clearTimeout(inkTimer); inkTimer = null; }
    if (!isCancelledStream()) {
      if (rawMarkdown && (!finalizedMarkdown || lastRenderedLen < rawMarkdown.length)) {
        flushMarkdown(false);
      }
      const totalSec = ((performance.now() - startedAt) / 1000).toFixed(1);
      if (!rawReasoning.trim() && hopCount === 0 && subagentCount === 0 && reasoning.el.parentNode) {
        reasoning.el.remove();
      } else if (reasoning.el.classList.contains('thinking')) {
        reasoning.setComplete(null, hopCount, totalSec);
      }
    }
  }
  return { sawDone, sawError };
}

function makeApprovalCard(ap, container, ownerSessionId = null) {
  const card = document.createElement('div');
  card.className = 'approval-card';
  const h = document.createElement('h4');
  h.textContent = `Approval required · ${(ap.risk || 'medium').toUpperCase()} · ${ap.request?.kind || 'effect'}`;
  const pre = document.createElement('pre');
  pre.textContent = ap.summary || JSON.stringify(ap.request, null, 2);
  const actions = document.createElement('div');
  actions.className = 'approval-actions';

  const ok = document.createElement('button');
  ok.className = 'btn-approve';
  ok.textContent = 'Approve';
  const okAuto = document.createElement('button');
  okAuto.className = 'btn-primary';
  okAuto.textContent = 'Approve & Auto';
  const no = document.createElement('button');
  no.className = 'btn-deny';
  no.textContent = 'Deny';

  const decide = async (approve, enableAuto = false) => {
    const streamSessionId = ap.session_id || ownerSessionId || currentSession;
    if (getSessionStream(streamSessionId)) {
      showToast('Wait for the active stream in this session to finish or stop it before approving.', 'info');
      return;
    }
    ok.disabled = true;
    okAuto.disabled = true;
    no.disabled = true;
    if (enableAuto) await setAutoApprove(true);
    actions.textContent = approve ? 'Executing & continuing…' : 'Denied — notifying model…';
    const streamEpoch = sessionEpoch;
    const myAbort = new AbortController();
    const streamKey = streamSessionId || `__pending_${++pendingStreamSeq}`;
    const streamEntry = {
      key: streamKey,
      sessionId: streamSessionId,
      abort: myAbort,
      row: null,
      userRow: null,
      userText: '',
      baseRenderedCount: null,
      extraNodes: [],
      extraHost: document.createElement('div'),
      steps: [],
      flushRender: null,
    };
    activeSessionStreams.set(streamKey, streamEntry);
    syncCurrentSessionStreamUi();
    refreshSessions();
    let decided = false;
    let streamResult = null;
    let streamFailed = false;
    try {
      const r = await apiStreamFetch(`/api/approvals/${encodeURIComponent(ap.id)}/decide-stream`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ approve }),
        signal: myAbort.signal,
      });
      if (r.ok) decided = true;
      streamResult = await consumeSseStream(
        r,
        (tool, outcome) => {
          decided = true;
          const preview = (outcome.output || outcome.status || '').trim();
          const clipped = preview.length > 220 ? preview.slice(0, 220) + '…' : preview;
          actions.textContent = (approve ? `✓ Approved (${tool}: ${outcome.status})` : `✗ Denied (${tool})`)
            + (clipped ? ` — ${clipped}` : '');
        },
        { streamEpoch, streamSessionId, streamEntry }
      );
    } catch (err) {
      streamFailed = true;
      if (err.name !== 'AbortError') {
        actions.textContent = `⚠ Error continuing turn: ${err.message}`;
      }
    } finally {
      if (activeSessionStreams.get(streamEntry.key) === streamEntry) {
        activeSessionStreams.delete(streamEntry.key);
      }
      if (streamEntry.sessionId && activeSessionStreams.get(streamEntry.sessionId) === streamEntry) {
        activeSessionStreams.delete(streamEntry.sessionId);
      }
      await pollStatus(true);
      syncCurrentSessionStreamUi();
      if (decided) {
        card.dataset.dismissed = '1';
      }
      if (decided && container && container.id === 'approvals-list') {
        card.remove();
        await loadApprovals();
      } else if (decided && $('#view-approvals')?.classList.contains('active')) {
        await loadApprovals();
      }
      await refreshSessions();
      const isStillVisible = streamEntry.sessionId
        ? currentSession === streamEntry.sessionId
        : streamEpoch === sessionEpoch;
      if (isStillVisible && (!streamResult?.sawDone || streamFailed) && currentSession) {
        await syncOpenSessionFromPoll();
      }
    }
  };
  ok.onclick = () => decide(true, false);
  okAuto.onclick = () => decide(true, true);
  no.onclick = () => decide(false, false);
  actions.appendChild(ok);
  actions.appendChild(okAuto);
  actions.appendChild(no);
  card.appendChild(h);
  card.appendChild(pre);
  card.appendChild(actions);
  container.appendChild(card);
  if (container === $('#chat')) {
    scrollChat();
  }
  return card;
}

async function send() {
  if (busy) {
    stopSessionStream(currentSession, true);
    return;
  }
  const input = $('#msg');
  const text = input.value.trim();
  const atts = pendingAttachments.slice();
  if (!text && atts.length === 0) return;
  if (text) recordPromptHistory(text);
  input.value = '';
  input.style.height = 'auto';
  pendingAttachments = [];
  renderAttachTray();

  if (text.startsWith('/preview ')) {
    const target = text.slice(9).trim();
    addMessage('user', text);
    if (/\.(png|jpe?g|webp|gif)$/i.test(target)) {
      openSplitCanvas({
        tab: 'screen',
        title: target.split('/').pop() || 'Image Preview',
        subtitle: target,
        kind: 'image',
        image: target,
      });
      addMessage('assistant', `![${target.split('/').pop()}](${target})`);
    } else if (window.modestyDesktop?.readHtmlFile) {
      const res = await window.modestyDesktop.readHtmlFile(target);
      if (res?.ok) {
        addMessage('assistant', `**${res.path.split('/').pop() || 'HTML Preview'}**\n\n\`\`\`html\n${res.content}\n\`\`\``);
      } else {
        addMessage('assistant', `> **Preview failed:** ${res?.error || 'Could not load file'}`);
      }
    }
    input.focus();
    return;
  }

  // Speculative K=4 Ghost Tournament trigger (via composer toggle or /speculate)
  const isSlashSpec = text.startsWith('/speculate ');
  const specPrompt = isSlashSpec ? text.slice(11).trim() : text;
  if ((isSlashSpec || window.StudioModules?.GhostRace?.isEnabled?.()) && window.StudioModules?.GhostRace) {
    if (!specPrompt) {
      input.focus();
      return;
    }
    setStreamingUi(true);
    triggerHairlineSweep();
    try {
      await window.StudioModules.GhostRace.run(specPrompt);
    } finally {
      setStreamingUi(false);
      input.focus();
    }
    return;
  }

  const sendStartEpoch = sessionEpoch;
  let streamSessionId = currentSession;
  if (!streamSessionId) {
    try {
      const r = await apiFetch('/api/sessions', buildCreateSessionInit());
      if (r.ok) {
        const d = await r.json().catch(() => null);
        if (d?.id) {
          streamSessionId = d.id;
          if (sendStartEpoch === sessionEpoch && !currentSession) {
            currentSession = d.id;
            currentSessionTitle = 'New chat';
            studioEmit('session:changed', currentSession);
          }
        }
      }
    } catch {}
  }

  const streamEpoch = sendStartEpoch;
  const stillOnTarget = streamSessionId ? currentSession === streamSessionId : streamEpoch === sessionEpoch;
  const baseRenderedCount = stillOnTarget ? $$('#chat .msg-row').length : 0;
  const userRow = addMessage('user', text, true, atts, { detached: !stillOnTarget });
  if (text && stillOnTarget) lastUserPrompt = text;

  const myAbort = new AbortController();
  const streamKey = streamSessionId || `__pending_${++pendingStreamSeq}`;
  const streamEntry = {
    key: streamKey,
    sessionId: streamSessionId,
    abort: myAbort,
    row: null,
    userRow,
    userText: text,
    baseRenderedCount,
    extraNodes: [],
    extraHost: document.createElement('div'),
    steps: [],
    flushRender: null,
  };
  lastTurnSteps = streamEntry.steps;
  activeSessionStreams.set(streamKey, streamEntry);
  syncCurrentSessionStreamUi();
  triggerHairlineSweep();
  refreshSessions();

  const payloadImages = atts.filter((a) => a.kind === 'image').map((a) => a.dataUrl);
  const payloadFiles = atts
    .filter((a) => a.kind === 'file')
    .map((a) => ({ name: a.name, mime: a.mime, data: a.dataUrl }));

  let streamResult = null;
  let streamFailed = false;
  try {
    const chatPayload = {
      session_id: streamSessionId,
      message: text,
      model: activeModel,
      thinking_level: activeThinkingLevel,
      scope: window.StudioModules?.ScopeFrame?.getActive?.()?.name || 'code',
      images: payloadImages,
      files: payloadFiles,
    };
    if (!streamSessionId && CLIENT_ORIGIN) {
      chatPayload.origin = CLIENT_ORIGIN;
    }
    const res = await apiStreamFetch('/api/chat', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(chatPayload),
      signal: myAbort.signal,
    });
    streamResult = await consumeSseStream(res, null, { streamEpoch, streamSessionId, streamEntry });
  } catch (err) {
    streamFailed = true;
    const isStillVisible = streamEntry.sessionId
      ? currentSession === streamEntry.sessionId
      : streamEpoch === sessionEpoch;
    if (err.name !== 'AbortError') {
      if (isStillVisible) {
        addMessage('assistant', `> **Connection error:** ${err.message}`);
      } else {
        showToast(`Background session connection error: ${err.message}`, 'warn');
      }
    }
  } finally {
    if (activeSessionStreams.get(streamEntry.key) === streamEntry) {
      activeSessionStreams.delete(streamEntry.key);
    }
    if (streamEntry.sessionId && activeSessionStreams.get(streamEntry.sessionId) === streamEntry) {
      activeSessionStreams.delete(streamEntry.sessionId);
    }
    const isStillVisible = streamEntry.sessionId
      ? currentSession === streamEntry.sessionId
      : streamEpoch === sessionEpoch;
    if (isStillVisible || activeAbort === myAbort) {
      syncCurrentSessionStreamUi();
    }
    if (!streamResult?.sawDone || streamFailed) {
      await pollStatus(true);
    }
    await refreshSessions();
    if (isStillVisible) {
      if (!streamFailed && streamResult?.sawDone) {
        // Only stamp the rendered signature when the stream cleanly delivered its
        // terminal `done` event. If the stream dropped, stalled, or hit EOF early,
        // immediately reconcile the open session so any server-persisted reply
        // shows up instead of being masked by a matching signature.
        syncRenderedSessionSig();
      } else if (currentSession) {
        await syncOpenSessionFromPoll();
      }
      input.focus();
    }
  }
}

/* ── Memory View ────────────────────────────────────────────────────────── */

async function loadMemory() {
  try {
    const r = await apiFetch('/api/memory');
    if (!r.ok) return;
    const m = await r.json();
    $('#mem-soul').value = m.soul || '';
    $('#mem-user').value = m.user || '';
    $('#mem-memory').value = m.memory || '';
    const hs = $('#hindsight-state');
    if (hs) {
      const ok = Boolean(m.hindsight?.healthy);
      hs.textContent = ok
        ? `Hindsight: Live (${m.hindsight.bank || 'default'})`
        : 'Hindsight: Offline';
      hs.className = 'state-pill' + (ok ? ' live' : '');
    }
  } catch {}
}

async function saveMemory() {
  const msg = $('#mem-msg');
  msg.textContent = 'Saving…';
  try {
    const r = await apiFetch('/api/memory', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        soul: $('#mem-soul').value,
        user: $('#mem-user').value,
        memory: $('#mem-memory').value,
      }),
    });
    msg.textContent = r.ok ? 'Saved to ~/.modesty/!' : `⚠ Save failed (${r.status})`;
  } catch (err) {
    msg.textContent = `⚠ ${err.message}`;
  }
}

/* ── Gateways ───────────────────────────────────────────────────────────── */

async function loadGateways() {
  try {
    const r = await apiFetch('/api/gateways');
    if (!r.ok) return;
    const g = await r.json();
    let active = 0;

    const tgPill = $('#tg-state');
    const tgMsg = $('#tg-msg');
    if (g.telegram?.last_error) {
      tgPill.textContent = 'Error';
      tgPill.className = 'state-pill';
      if (tgMsg && !tgMsg.textContent) tgMsg.textContent = g.telegram.last_error;
    } else if (g.telegram?.running) {
      tgPill.textContent = g.telegram.bot_username ? `Live (@${g.telegram.bot_username})` : 'Live';
      tgPill.className = 'state-pill live';
      active++;
    } else if (g.telegram?.configured) {
      tgPill.textContent = 'Paused';
      tgPill.className = 'state-pill';
    } else {
      tgPill.textContent = 'Offline';
      tgPill.className = 'state-pill';
    }
    if (g.telegram?.allowed_chat_ids != null) $('#tg-chats').value = g.telegram.allowed_chat_ids;
    if (g.telegram?.parse_mode != null && g.telegram.parse_mode !== '') {
      const pm = String(g.telegram.parse_mode).toLowerCase();
      const map = { html: 'rich', rich: 'rich', markdown: 'markdown', md: 'markdown', mark: 'markdown', plain: 'plain', none: 'plain' };
      $('#tg-parse').value = map[pm] || 'rich';
    }

    const dcPill = $('#dc-state');
    if (g.discord?.running) {
      dcPill.textContent = 'Live';
      dcPill.className = 'state-pill live';
      active++;
    } else if (g.discord?.configured) {
      dcPill.textContent = 'Paused';
      dcPill.className = 'state-pill';
    } else {
      dcPill.textContent = 'Offline';
      dcPill.className = 'state-pill';
    }
    if (g.discord?.channel_ids != null) $('#dc-channels').value = g.discord.channel_ids;
    if (g.discord?.allowed_user_ids != null) $('#dc-users').value = g.discord.allowed_user_ids;

    const smsPill = $('#sms-state');
    if (g.sms?.configured) {
      smsPill.textContent = 'Configured';
      smsPill.className = 'state-pill live';
      active++;
    } else {
      smsPill.textContent = 'Webhook Ready';
      smsPill.className = 'state-pill';
    }
    if (g.sms?.from_number) $('#sms-from').value = g.sms.from_number;
    if (g.sms?.allowed_from != null) $('#sms-allowed').value = g.sms.allowed_from;

    const badge = $('#gw-active-count');
    badge.textContent = active;
    badge.classList.toggle('hidden', active === 0);
  } catch {}
}

async function saveTelegram(enable) {
  const msg = $('#tg-msg');
  msg.textContent = enable ? 'Validating token…' : 'Disconnecting…';
  try {
    const r = await apiFetch('/api/gateways/telegram', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        bot_token: $('#tg-token').value,
        allowed_chat_ids: $('#tg-chats').value,
        parse_mode: $('#tg-parse').value,
        enable,
      }),
    });
    const d = await r.json().catch(() => ({ ok: false }));
    $('#tg-token').value = '';
    if (!r.ok) {
      msg.textContent = `⚠ ${d.error || `HTTP ${r.status}`}`;
    } else {
      msg.textContent = d.running
        ? (d.bot_username ? `Connected as @${d.bot_username}` : 'Connected!')
        : (!enable ? 'Disconnected' : `⚠ ${d.error || 'Connection failed'}`);
    }
  } catch (err) {
    msg.textContent = `⚠ ${err.message}`;
  }
  loadGateways();
}

async function saveDiscord(enable) {
  const msg = $('#dc-msg');
  msg.textContent = 'Saving…';
  try {
    const r = await apiFetch('/api/gateways/discord', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        bot_token: $('#dc-token').value,
        channel_ids: $('#dc-channels').value,
        allowed_user_ids: $('#dc-users').value,
        enable,
      }),
    });
    const d = await r.json().catch(() => ({}));
    $('#dc-token').value = '';
    if (!r.ok) {
      msg.textContent = `⚠ ${d.error || `HTTP ${r.status}`}`;
    } else {
      msg.textContent = d.running ? 'Connected!' : (enable ? 'Saved' : 'Disconnected');
    }
  } catch (err) {
    msg.textContent = `⚠ ${err.message}`;
  }
  loadGateways();
}

async function saveSms() {
  const msg = $('#sms-msg');
  msg.textContent = 'Saving…';
  try {
    const r = await apiFetch('/api/gateways/sms', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        account_sid: $('#sms-sid').value,
        auth_token: $('#sms-token').value,
        from_number: $('#sms-from').value,
        allowed_from: $('#sms-allowed').value,
      }),
    });
    const d = await r.json().catch(() => ({}));
    if (!r.ok || d.ok === false) {
      msg.textContent = `⚠ ${d.error || `Save failed (HTTP ${r.status})`}`;
      return;
    }
    $('#sms-token').value = '';
    msg.textContent = 'Saved in encrypted vault!';
    loadGateways();
  } catch (err) {
    msg.textContent = `⚠ ${err.message}`;
  }
}

/* ── Approvals, RSI, Audit, Vault & Settings ────────────────────────────── */

async function loadApprovals() {
  const el = $('#approvals-list');
  el.innerHTML = '';
  try {
    const r = await apiFetch('/api/approvals');
    if (!r.ok) {
      el.innerHTML = `<div class="panel-card muted">Could not load approvals (HTTP ${escHtml(r.status)}).</div>`;
      return;
    }
    const list = await r.json().catch(() => []);
    const count = Array.isArray(list) ? list.length : 0;
    pendingCount = count;
    const badge = $('#approval-count');
    if (badge) {
      badge.textContent = count;
      badge.classList.toggle('hidden', count === 0);
    }
    const sideAlert = $('#sidebar-approvals-alert');
    const sideCount = $('#sidebar-approval-count');
    if (sideAlert && sideCount) {
      sideCount.textContent = count;
      sideAlert.classList.toggle('hidden', count === 0);
    }
    updateSysState();
    if (!Array.isArray(list) || !list.length) {
      el.innerHTML = '<div class="panel-card muted">No pending approvals. Verified shadow diffs auto-apply with backup snapshots.</div>';
      return;
    }
    for (const ap of list) makeApprovalCard(ap, el);
  } catch (err) {
    el.innerHTML = `<div class="panel-card muted">Could not load approvals: ${escHtml(err.message)}</div>`;
  }
}

async function loadRsi() {
  try {
    const r = await apiFetch('/api/rsi');
    if (!r.ok) return;
    const sc = await r.json();
    const topTools = (sc.top_tir_tools || []).map(([t, n]) => `${t} (${n})`).join(' · ') || 'none yet';
    $('#rsi-body').innerHTML = `
      <div class="stat-grid">
        <div class="stat-card"><div class="k">Total Turns</div><div class="v">${Number(sc.total_turns || 0)}</div><div class="s">👍 ${Number(sc.feedback_good || 0)} · 👎 ${Number(sc.feedback_bad || 0)}</div></div>
        <div class="stat-card"><div class="k">Step Efficiency</div><div class="v">${Number(sc.tir_efficiency_pct || 0).toFixed(1)}%</div><div class="s">${Number(sc.total_tir_hops || 0)} steps (${Number(sc.tir_ok_hops || 0)} ok)</div></div>
        <div class="stat-card"><div class="k">Memory Cache Hit</div><div class="v">${Number(sc.kv_cache_hit_pct || 0).toFixed(1)}%</div><div class="s">${Number(sc.total_kv_folds || 0)} folds · ${Number(sc.total_kv_rollbacks || 0)} rollbacks</div></div>
        <div class="stat-card"><div class="k">Median Speed</div><div class="v">${Number(sc.median_decode_tok_s || 0).toFixed(0)} tok/s</div><div class="s">Verified diffs: ${Number(sc.verified_diffs_applied || 0)}</div></div>
        <div class="stat-card"><div class="k">Tools / Turn</div><div class="v">${Number(sc.mean_client_tools_per_turn || 0).toFixed(2)}</div><div class="s">Baseline 9.9 · p90 ${Number(sc.p90_client_tools_per_turn || 0)}</div></div>
        <div class="stat-card"><div class="k">Flagged Turns</div><div class="v">${Number(sc.anomalous_turns || 0)}</div><div class="s">Prioritized for review</div></div>
      </div>
      <div class="panel-card">
        <div class="card-sub">Most Used Tools</div>
        <div style="font-family:var(--font-mono);font-size:12.5px;">${escHtml(topTools)}</div>
      </div>
    `;
  } catch {}
}

async function exportRsi() {
  if (window.StudioModules?.ScopeFrame?.isRsiExportLocked?.()) {
    const reason = window.StudioModules.ScopeFrame.getLockReason()
      || 'Training export is locked in this vaulted scope so private data never enters rsi.db.';
    showToast(reason, 'info');
    return;
  }
  const out = $('#rsi-export-out');
  out.classList.remove('hidden');
  out.innerHTML = '<div class="card-sub">Exporting zero-PII traces…</div>';
  try {
    const r = await apiFetch('/api/rsi/export', { method: 'POST' });
    const d = await r.json().catch(() => ({}));
    if (!r.ok || d.ok === false) {
      throw new Error(d.locked_reason || d.error || `HTTP ${r.status}`);
    }
    out.innerHTML = `
      <div class="card-head"><h3>Exported ${Number(d.exported_traces || 0)} Traces</h3><span class="state-pill live">Dry-Run Ready</span></div>
      <div class="card-sub">Dataset: <code>${escHtml(d.dataset_path || '')}</code></div>
      <div class="code-wrap"><div class="code-head"><span>Trainer Command</span><button class="copy-btn" data-copy="rsi_cmd_code">Copy</button></div><pre><code id="rsi_cmd_code">${escHtml(d.dry_run_command || '')}</code></pre></div>
    `;
  } catch (err) {
    out.innerHTML = `<div class="card-sub">⚠ Export failed: ${escHtml(err.message)}</div>`;
  }
}

async function loadAudit() {
  const el = $('#audit-list');
  el.innerHTML = '';
  try {
    const r = await apiFetch('/api/audit');
    if (!r.ok) {
      el.innerHTML = `<div class="panel-card muted">Could not load audit log (HTTP ${escHtml(r.status)}).</div>`;
      return;
    }
    const rows = await r.json().catch(() => []);
    if (!Array.isArray(rows) || !rows.length) {
      el.innerHTML = '<div class="panel-card muted">No audit records yet.</div>';
      return;
    }
    for (const row of rows) {
      const div = document.createElement('div');
      div.className = 'audit-row';
      div.innerHTML = `<div class="audit-head"><span>[${escHtml(row.decision)}] ${escHtml(row.kind)} (${row.ok ? 'ok' : 'err'})</span><span class="muted">${escHtml(row.ts)}</span></div><div class="muted"></div>`;
      div.querySelectorAll('.muted')[1].textContent = row.summary;
      el.appendChild(div);
    }
  } catch (err) {
    el.innerHTML = `<div class="panel-card muted">Could not load audit log: ${escHtml(err.message)}</div>`;
  }
}

async function loadPluginsAndVault() {
  try {
    const [pRes, sRes] = await Promise.all([
      apiFetch('/api/plugins'),
      apiFetch('/api/secrets'),
    ]);
    if (!pRes.ok || !sRes.ok) return;
    const [pr, sr] = await Promise.all([
      pRes.json().catch(() => ({})),
      sRes.json().catch(() => ({})),
    ]);
    const sl = $('#secrets-list');
    sl.innerHTML = '';
    const handles = sr.handles || [];
    if (!handles.length) {
      sl.innerHTML = '<div class="muted">Vault is empty.</div>';
    } else {
      for (const h of handles) {
        const row = document.createElement('div');
        row.className = 'secret-row';
        const span = document.createElement('span');
        span.textContent = h;
        const del = document.createElement('button');
        del.className = 'btn-ghost';
        del.textContent = 'Revoke';
        del.onclick = async () => {
          del.disabled = true;
          try {
            const rest = h.replace(/^secret:\/\//, '');
            const slashIdx = rest.indexOf('/');
            const scope = slashIdx === -1 ? rest : rest.slice(0, slashIdx);
            const name = slashIdx === -1 ? '' : rest.slice(slashIdx + 1);
            const r = await apiFetch(`/api/secrets/${encodeURIComponent(scope)}/${encodeURIComponent(name)}`, { method: 'DELETE' });
            if (!r.ok) {
              const d = await r.json().catch(() => ({}));
              throw new Error(d.error || `HTTP ${r.status}`);
            }
            showToast(`Revoked ${h}.`, 'ok');
            loadPluginsAndVault();
            loadGateways();
          } catch (err) {
            del.disabled = false;
            showToast(`Failed to revoke secret: ${err.message}`, 'err');
          }
        };
        row.appendChild(span);
        row.appendChild(del);
        sl.appendChild(row);
      }
    }

    if (window.ModestyConnectors && typeof window.ModestyConnectors.refresh === 'function') {
      await window.ModestyConnectors.refresh();
    } else {
      const pl = $('#plugins-list');
      pl.innerHTML = '';
      const manifests = pr.manifests || [];
      const tools = pr.tools || [];
      if (!manifests.length && !tools.length) {
        pl.innerHTML = '<div class="muted">No MCP plugins installed in ~/.modesty/plugins yet.</div>';
      } else {
        for (const m of manifests) {
          const div = document.createElement('div');
          div.className = 'audit-row';
          div.innerHTML = `<div class="audit-head"><span>${escHtml(m.name)}</span><span>${m.enabled ? 'enabled' : 'disabled'}</span></div><div class="muted">scopes: ${escHtml((m.secret_scopes || []).join(', ') || 'none')}</div>`;
          pl.appendChild(div);
        }
        for (const t of tools) {
          const div = document.createElement('div');
          div.className = 'audit-row';
          div.innerHTML = `<div class="audit-head"><span>${escHtml(t.qualified_name)}</span></div><div class="muted">${escHtml(t.description || '')}</div>`;
          pl.appendChild(div);
        }
      }
    }
  } catch {}
}

async function saveSecretHandle() {
  const msg = $('#sec-msg');
  msg.textContent = 'Sealing…';
  try {
    const r = await apiFetch('/api/secrets', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        scope: $('#sec-scope').value,
        name: $('#sec-name').value,
        value: $('#sec-value').value,
      }),
    });
    const d = await r.json().catch(() => ({ ok: false }));
    if (r.ok && d.ok) {
      $('#sec-value').value = '';
      msg.textContent = `Sealed ${d.handle}`;
      loadPluginsAndVault();
      loadGateways();
    } else {
      msg.textContent = `⚠ ${d.error || `Failed (HTTP ${r.status})`}`;
    }
  } catch (err) {
    msg.textContent = `⚠ ${err.message}`;
  }
}

async function loadSettings() {
  try {
    const r = await apiFetch('/api/settings');
    if (!r.ok) return;
    const d = await r.json();
    const cfg = d.config || {};
    const pol = cfg.policy || {};
    defaultSystemPrompt = d.default_system_prompt || '';

    $('#set-git-rev').textContent = `git ${d.git_rev || 'dev'}`;
    $('#set-cfg-path').textContent = `Config: ${d.config_path || '~/.modesty/config.toml'}`;
    $('#set-base-url').value = cfg.base_url || '';
    $('#set-model').value = cfg.model || '';
    if ($('#set-thinking-level')) $('#set-thinking-level').value = cfg.thinking_level || 'high';
    $('#set-tir-mode').value = cfg.tir_mode || 'kernel_merge';
    $('#set-cwd').value = cfg.cwd || '';
    $('#set-system-prompt').value = cfg.system_prompt || '';

    $('#set-auto-approve').checked = Boolean(cfg.auto_approve);
    $('#set-auto-diff').checked = pol.auto_apply_verified_diff !== false;
    $('#set-pol-write').value = pol.write_file || 'confirm';
    $('#set-pol-exec').value = pol.exec_command || 'confirm';
    if ($('#set-pol-plugin-read')) $('#set-pol-plugin-read').value = pol.plugin_tool_read || 'auto';
    $('#set-pol-plugin').value = pol.plugin_tool || 'confirm';
    $('#set-pol-msg').value = pol.send_message || 'confirm';
    $('#set-workspaces').value = (pol.allowed_workspaces || []).join('\n');
    $('#set-deny-patterns').value = (pol.deny_command_patterns || []).join('\n');
    loadNousUsage();
  } catch {}
}


/* ── Nous Portal usage (gateway snapshot collected on Omarchy) ─────────── */
function nousUsd(v) {
  return typeof v === 'number' && isFinite(v) ? `$${v.toFixed(2)}` : '—';
}
function nousNum(v) {
  return typeof v === 'number' && isFinite(v) ? v.toLocaleString('en-US') : '—';
}
async function loadNousUsage() {
  const body = $('#nous-body');
  if (!body) return;
  try {
    const r = await apiFetch('/api/nous/usage');
    if (!r.ok) throw new Error('http ' + r.status);
    const d = await r.json();
    const acct = d.account || {};
    if (d.available === false || acct.available === false) {
      $('#nous-fetched').textContent = 'unavailable';
      body.innerHTML = '<p class="card-sub">Nous usage is unavailable right now — the collector snapshot has not arrived yet.</p>';
      return;
    }
    const when = d.fetched_at ? new Date(d.fetched_at * 1000).toLocaleString() : '—';
    $('#nous-fetched').textContent = (d.stale ? 'stale · ' : '') + when;
    const rows = [];
    rows.push(`<div class="form-grid two-col">
      <label><span>Plan</span><div>${escHtml(acct.plan || '—')}${acct.monthly_charge_usd ? ` · ${nousUsd(acct.monthly_charge_usd)}/mo` : ''}</div></label>
      <label><span>Usable credits</span><div>${nousUsd(acct.total_usable_credits_usd)}</div></label>
      <label><span>Member spend (period)</span><div>${nousUsd(acct.member_spend_usd)}</div></label>
      <label><span>Renews</span><div>${acct.renews_at ? escHtml(String(acct.renews_at).slice(0, 10)) : '—'}</div></label>
    </div>`);
    for (const w of acct.windows || []) {
      const pct = Math.max(0, Math.min(100, Number(w.used_percent) || 0));
      rows.push(`<div style="margin-top:10px">
        <div class="row-between"><span>${escHtml(w.label || w.id || 'Window')}</span><span>${pct.toFixed(2)}% used</span></div>
        <div style="height:6px;border-radius:3px;background:rgba(127,127,127,.25);overflow:hidden"><div style="height:100%;width:${pct}%;background:#e5b454"></div></div>
      </div>`);
    }
    const models = (d.usage && d.usage.last_30d && d.usage.last_30d.length ? d.usage.last_30d : (d.usage || {}).all_time || []).slice(0, 5);
    if (models.length) {
      const period = d.usage.last_30d && d.usage.last_30d.length ? 'last 30 days' : 'all time';
      rows.push(`<h4 style="margin:14px 0 6px">Hermes calls by model (${period})</h4>` +
        models.map(m => `<div class="row-between"><span>${escHtml(m.model)}</span><span>${nousNum(m.api_calls)} calls · ${nousNum((Number(m.input_tokens) || 0) + (Number(m.cache_read_tokens) || 0))} in · ${nousNum(m.output_tokens)} out</span></div>`).join(''));
    }
    body.innerHTML = rows.join('');
  } catch (e) {
    $('#nous-fetched').textContent = 'unavailable';
    body.innerHTML = '<p class="card-sub">Nous usage is unavailable right now.</p>';
  }
}

async function saveModelSettings() {
  const msg = $('#set-model-msg');
  msg.textContent = 'Saving…';
  try {
    const r = await apiFetch('/api/settings', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        base_url: $('#set-base-url').value,
        model: $('#set-model').value,
        thinking_level: $('#set-thinking-level')?.value || activeThinkingLevel,
        tir_mode: $('#set-tir-mode').value,
        cwd: $('#set-cwd').value,
        system_prompt: $('#set-system-prompt').value,
      }),
    });
    const d = await r.json().catch(() => ({}));
    if (!r.ok) {
      msg.textContent = `⚠ ${d.error || `Save failed (HTTP ${r.status})`}`;
      return;
    }
    await loadModels(true);
    msg.textContent = d.restart_needed
      ? 'Saved (restart modesty service to apply endpoint/TIR changes)'
      : 'Saved & applied live!';
  } catch (err) {
    msg.textContent = `⚠ ${err.message}`;
  }
}

async function savePolicySettings() {
  const msg = $('#set-policy-msg');
  msg.textContent = 'Saving…';
  const splitLines = (s) => s.split('\n').map((x) => x.trim()).filter(Boolean);
  try {
    const r = await apiFetch('/api/settings', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        auto_approve: $('#set-auto-approve').checked,
        auto_apply_verified_diff: $('#set-auto-diff').checked,
        write_file: $('#set-pol-write').value,
        exec_command: $('#set-pol-exec').value,
        plugin_tool_read: $('#set-pol-plugin-read')?.value || 'auto',
        plugin_tool: $('#set-pol-plugin').value,
        send_message: $('#set-pol-msg').value,
        allowed_workspaces: splitLines($('#set-workspaces').value),
        deny_command_patterns: splitLines($('#set-deny-patterns').value),
      }),
    });
    const d = await r.json().catch(() => ({}));
    if (!r.ok) {
      msg.textContent = `⚠ ${d.error || `Save failed (HTTP ${r.status})`}`;
      return;
    }
    autoApproveEnabled = Boolean(d.auto_approve);
    renderAutoExecBtn();
    const setAuto = $('#set-auto-approve');
    if (setAuto) setAuto.checked = autoApproveEnabled;
    msg.textContent = 'Safety policy applied live & saved!';
  } catch (err) {
    msg.textContent = `⚠ ${err.message}`;
  }
}

/* ── Boot ───────────────────────────────────────────────────────────────── */

async function init() {
  let desktopCfg = null;
  if (window.modestyDesktop?.getConfig) {
    try {
      desktopCfg = await window.modestyDesktop.getConfig();
    } catch {
      desktopCfg = null;
    }
    if (desktopCfg?.apiBase) API = String(desktopCfg.apiBase).replace(/\/+$/, '');
    if (desktopCfg?.homeDir) HOME_DIR = desktopCfg.homeDir;
    if (desktopCfg?.clientOrigin) CLIENT_ORIGIN = String(desktopCfg.clientOrigin).trim();
    if (desktopCfg?.apiToken) API_TOKEN = desktopCfg.apiToken;
    if (desktopCfg?.csrfToken) CSRF_TOKEN = desktopCfg.csrfToken;
  }
  const csrfMeta = document.querySelector('meta[name="csrf-token"]');
  if (csrfMeta?.content && !CSRF_TOKEN) CSRF_TOKEN = csrfMeta.content;

  // Split-Canvas controls
  $('#split-toggle-btn')?.addEventListener('click', toggleSplitCanvas);
  $('#split-close-btn')?.addEventListener('click', closeSplitCanvas);
  $('#split-tabs-close-btn')?.addEventListener('click', closeSplitCanvas);
  $$('#split-tabs .split-tab').forEach((btn) => {
    btn.addEventListener('click', () => setSplitTab(btn.dataset.splitTab));
  });

  // Wire Sovereign Studio host & initialize all 6 zero-build modules
  const studioHost = {
    getApi: () => API,
    getClientOrigin: () => CLIENT_ORIGIN,
    getHeaders: buildHeaders,
    apiFetch,
    getSessionId: () => currentSession,
    setSessionId: (id) => { currentSession = id; },
    getActiveScope: () => window.StudioModules?.ScopeFrame?.getActive?.() || { name: 'code', label: 'Code', no_rsi_export: false },
    getModel: () => activeModel,
    getThinkingLevel: () => activeThinkingLevel,
    cycleThinkingEffort,
    getLastModelsData: () => lastModelsData,
    loadPluginsAndVault,
    escHtml,
    escAttr,
    renderMarkdown,
    switchView,
    selectSession,
    createNewChat,
    getSessions: () => cachedSessions,
    refreshSessions,
    pollStatus: () => pollStatus(true),
    isBackendSessionActive: (id) => Boolean(id && backendActiveSessions.has(id)),
    loadRsi,
    loadAudit,
    openSplitCanvas,
    closeSplitCanvas,
    toggleSplitCanvas,
    setSplitTab,
    getSplitState,
    updateTerminalOutput,
    isSplitOpen: () => splitState.open,
    addMessage,
    scrollChat,
    showToast,
    apiStreamFetch,
    readChunkWithStallWatchdog,
    buildSandboxedSrcdoc,
    copyToClipboard,
    splitStableMarkdownBlocks,
    on: studioOn,
    emit: studioEmit,
  };
  window.StudioHost = studioHost;

  window.StudioModules?.ScopeFrame?.init?.(studioHost);
  window.StudioModules?.GhostRace?.init?.(studioHost);
  window.StudioModules?.MelangeRibbon?.init?.(studioHost);
  window.StudioModules?.MorningDesk?.init?.(studioHost);
  window.StudioModules?.Omnibox?.init?.(studioHost);
  window.StudioModules?.HarnessErgonomics?.init?.(studioHost);
  window.StudioModules?.SubagentsPanel?.init?.(studioHost);
  window.StudioModules?.BuildWatchPanel?.init?.(studioHost);
  initSplitInspectorResizer();
  window.StudioModules?.JobsPanel?.init?.(studioHost);
  window.StudioModules?.PeersPanel?.init?.(studioHost);
  window.StudioModules?.SitesPanel?.init?.(studioHost);
  window.StudioModules?.WorkbenchOptics?.init?.(studioHost);
  window.StudioModules?.SplitChat?.init?.(studioHost);
  window.StudioModules?.UpdatesPanel?.init?.(studioHost);

  $$('.nav-item').forEach((b) => { b.onclick = () => switchView(b.dataset.view); });
  $$('.subnav-tab').forEach((b) => { b.onclick = () => switchView(b.dataset.subview); });

  $('#new-session').onclick = createNewChat;
  $('#top-new-chat').onclick = createNewChat;
  $('#sidebar-toggle').onclick = toggleSidebar;
  if (localStorage.getItem('modesty_sidebar_collapsed') === '1') {
    $('#sidebar')?.classList.add('collapsed');
    $('#sidebar-toggle')?.setAttribute('aria-pressed', 'true');
  }
  const chatScrollEl = $('#chat-scroll');
  const chatColEl = $('#chat');
  chatScrollEl?.addEventListener('scroll', updateScrollLatestPill, { passive: true });
  chatScrollEl?.addEventListener('wheel', (e) => {
    if (e.deltaY < 0) {
      unpinChatScroll();
      const dist = chatScrollEl.scrollHeight - chatScrollEl.scrollTop - chatScrollEl.clientHeight;
      if (dist > 48) {
        $('#scroll-latest-btn')?.classList.remove('hidden');
      }
    }
  }, { passive: true });
  chatScrollEl?.addEventListener('pointerdown', (e) => {
    if (e.offsetX >= chatScrollEl.clientWidth - 18) {
      unpinChatScroll();
    }
  }, { passive: true });
  document.addEventListener('keydown', (e) => {
    const tag = (e.target?.tagName || '').toLowerCase();
    if (tag === 'input' || tag === 'textarea' || tag === 'select' || e.target?.isContentEditable) return;
    if (e.key === 'PageUp' || e.key === 'ArrowUp' || e.key === 'Home') {
      unpinChatScroll();
    }
  });
  if (typeof ResizeObserver !== 'undefined' && chatColEl) {
    new ResizeObserver(() => {
      if (chatPinnedToBottom) scrollChat(false);
    }).observe(chatColEl);
  }
  $('#scroll-latest-btn')?.addEventListener('click', () => scrollChat(true));

  const ta = $('#msg');
  $('#composer-card')?.addEventListener('mousedown', (e) => {
    if (e.target === ta) return;
    if (e.target.closest('button, a, input, select, textarea, label, [role="button"], .composer-popover')) return;
    e.preventDefault();
    ta?.focus();
  });
  ta.addEventListener('input', () => {
    ta.style.height = 'auto';
    ta.style.height = Math.min(ta.scrollHeight, 180) + 'px';
    triggerHairlineRipple(ta);
  });
  ta.addEventListener('keydown', (e) => {
    if (e.key === 'Enter' && !e.shiftKey) {
      e.preventDefault();
      send();
      return;
    }
    const slashOpen = !$('#slash-autocomplete-tray')?.classList.contains('hidden');
    if (!slashOpen && e.key === 'ArrowUp' && (ta.value === '' || (promptHistoryIdx !== -1 && ta.selectionStart === 0))) {
      if (promptHistory.length > 0) {
        e.preventDefault();
        promptHistoryIdx = promptHistoryIdx === -1 ? promptHistory.length - 1 : Math.max(0, promptHistoryIdx - 1);
        ta.value = promptHistory[promptHistoryIdx];
        ta.dispatchEvent(new Event('input', { bubbles: true }));
        ta.setSelectionRange(ta.value.length, ta.value.length);
      }
    } else if (!slashOpen && e.key === 'ArrowDown' && promptHistoryIdx !== -1) {
      e.preventDefault();
      if (promptHistoryIdx < promptHistory.length - 1) {
        promptHistoryIdx += 1;
        ta.value = promptHistory[promptHistoryIdx];
      } else {
        promptHistoryIdx = -1;
        ta.value = '';
      }
      ta.dispatchEvent(new Event('input', { bubbles: true }));
      ta.setSelectionRange(ta.value.length, ta.value.length);
    }
  });
  $('#send').onclick = send;
  $('#attach-btn')?.addEventListener('click', () => $('#file-picker')?.click());
  $('#file-picker')?.addEventListener('change', (e) => {
    if (e.target.files?.length) ingestDroppedOrPickedFiles(e.target.files);
    e.target.value = '';
  });
  ta.addEventListener('paste', (e) => {
    const files = e.clipboardData?.files;
    if (files && files.length) {
      e.preventDefault();
      ingestDroppedOrPickedFiles(files);
    }
  });
  let dropDepth = 0;
  let dropVeilEl = null;
  const ensureDropVeil = () => {
    if (!dropVeilEl) {
      dropVeilEl = document.createElement('div');
      dropVeilEl.className = 'drop-veil hidden';
      dropVeilEl.innerHTML = '<span>✦ Drop images or files to attach</span>';
      document.body.appendChild(dropVeilEl);
    }
    return dropVeilEl;
  };
  const hasActiveModalForDrop = () => Boolean(
    window.StudioModules?.ModalManager?.hasOpenModal?.()
    || document.querySelector('.nocturne-modal-backdrop:not(.hidden)')
  );
  // A drag that starts inside the page (e.g. an <img>, which Chromium reports as
  // carrying 'Files') is not an external file drop and must not offer to attach.
  let internalDrag = false;
  window.addEventListener('dragstart', () => { internalDrag = true; }, true);
  window.addEventListener('dragend', () => { internalDrag = false; }, true);
  window.addEventListener('dragenter', (e) => {
    if (hasActiveModalForDrop() || internalDrag) return;
    if (Array.from(e.dataTransfer?.types || []).includes('Files')) {
      dropDepth++;
      ensureDropVeil().classList.remove('hidden');
    }
  });
  window.addEventListener('dragleave', () => {
    if (hasActiveModalForDrop()) {
      dropDepth = 0;
      if (dropVeilEl) dropVeilEl.classList.add('hidden');
      return;
    }
    dropDepth = Math.max(0, dropDepth - 1);
    if (dropDepth === 0 && dropVeilEl) dropVeilEl.classList.add('hidden');
  });
  window.addEventListener('dragover', (e) => { e.preventDefault(); });
  window.addEventListener('drop', (e) => {
    if (hasActiveModalForDrop()) {
      dropDepth = 0;
      if (dropVeilEl) dropVeilEl.classList.add('hidden');
      return;
    }
    e.preventDefault();
    dropDepth = 0;
    if (dropVeilEl) dropVeilEl.classList.add('hidden');
    if (internalDrag) return;
    if (e.dataTransfer?.files?.length) ingestDroppedOrPickedFiles(e.dataTransfer.files);
  });
  $('#auto-exec-btn').onclick = () => setAutoApprove(!autoApproveEnabled);

  $('#composer-model-select')?.addEventListener('change', (e) => {
    selectModelOrThinking(e.target.value, null);
  });
  $$('#composer-think-seg .think-opt').forEach((btn) => {
    btn.onclick = () => selectModelOrThinking(null, btn.dataset.think);
  });

  // Compact single-click Effort popover / Shift+click cycler
  const effPill = $('#composer-effort-pill');
  const effPop = $('#composer-effort-popover');
  effPill?.addEventListener('click', (e) => {
    e.stopPropagation();
    if (e.shiftKey) {
      cycleThinkingEffort();
      return;
    }
    const opening = effPop?.classList.toggle('hidden') === false;
    effPill.setAttribute('aria-expanded', opening ? 'true' : 'false');
  });
  $$('#composer-effort-popover [data-effort-pick]').forEach((btn) => {
    btn.onclick = (e) => {
      e.stopPropagation();
      selectModelOrThinking(null, btn.dataset.effortPick);
      effPop?.classList.add('hidden');
      effPill?.setAttribute('aria-expanded', 'false');
    };
  });
  document.addEventListener('click', (e) => {
    if (effPop && !effPop.classList.contains('hidden') && !e.target.closest('#composer-effort-wrap')) {
      effPop.classList.add('hidden');
      effPill?.setAttribute('aria-expanded', 'false');
    }
  });
  $('#composer-scope-chip')?.addEventListener('click', () => {
    window.StudioModules?.ScopeFrame?.toggleScopeMenu?.();
  });
  studioOn('scope:changed', (sc) => syncComposerScopeChip(sc));
  syncComposerScopeChip();
  syncEffortPillUi();
  syncEmptyChatLayout();

  // Theme selection (dots + settings cards — Fireside default, GlassOS & all themes supported)
  const savedTheme = localStorage.getItem('modesty_theme') || 'rack';
  applyTheme(savedTheme);
  $$('[data-pick-theme]').forEach((el) => {
    el.onclick = () => {
      const t = el.dataset.pickTheme;
      applyTheme(t);
      localStorage.setItem('modesty_theme', t);
    };
  });

  // Electron GlassOS Desktop Window Translucency toggle (reuse awaited desktopCfg)
  const glassCheckbox = $('#set-glass-window');
  const glassRelaunchBtn = $('#relaunch-glass-btn');
  const glassRow = $('#glass-window-row');
  const cfgUiScale = Number(desktopCfg?.uiScale) || 1;
  if (window.modestyDesktop?.getConfig && desktopCfg) {
    if (desktopCfg.glassWindow) document.body.classList.add('glass-window');
    if (glassCheckbox) glassCheckbox.checked = Boolean(desktopCfg.glassWindowSaved ?? desktopCfg.glassWindow);
    if (glassRelaunchBtn) {
      glassRelaunchBtn.classList.toggle('hidden', Boolean(desktopCfg.glassWindowSaved) === Boolean(desktopCfg.glassWindow));
    }
    if (glassCheckbox) {
      glassCheckbox.onchange = async () => {
        try {
          const res = await window.modestyDesktop.setGlassWindow(glassCheckbox.checked);
          const curTheme = document.documentElement.dataset.theme;
          if (glassCheckbox.checked && curTheme !== 'glassos' && curTheme !== 'glassos-light') {
            applyTheme('glassos');
            localStorage.setItem('modesty_theme', 'glassos');
          }
          if (glassRelaunchBtn) glassRelaunchBtn.classList.toggle('hidden', !res?.needsRelaunch);
          showToast(
            res?.needsRelaunch
              ? 'Saved — click Relaunch to apply desktop translucency.'
              : 'Desktop translucency preference updated.',
            'info'
          );
        } catch (err) {
          showToast(`Could not save window preference: ${err.message}`, 'warn');
        }
      };
    }
    if (glassRelaunchBtn) {
      glassRelaunchBtn.onclick = () => window.modestyDesktop?.relaunch?.();
    }
  } else if (glassRow) {
    glassRow.classList.add('hidden');
  }

  // Reading preferences
  const fontSelect = $('#set-font-size');
  const colWidthSelect = $('#set-col-width');
  const liveTirCheck = $('#set-live-tir');
  const defTraceCheck = $('#set-default-trace');
  const uiScaleSelect = $('#set-ui-scale');

  const syncSelectOption = (sel, val, label) => {
    if (!sel) return;
    const strVal = String(val);
    let existing = Array.from(sel.options).find((o) => o.value === strVal);
    if (!existing) {
      let custom = sel.querySelector('option[data-custom-scale="1"]');
      if (!custom) {
        custom = document.createElement('option');
        custom.dataset.customScale = '1';
        sel.appendChild(custom);
      }
      custom.value = strVal;
      custom.textContent = label;
      existing = custom;
    }
    sel.value = existing.value;
  };

  let scaleHudTimer = null;
  const showScaleHud = (scale, fontPx) => {
    let pill = $('#scale-hud-pill');
    if (!pill) {
      pill = document.createElement('div');
      pill.id = 'scale-hud-pill';
      pill.className = 'scale-hud-pill';
      pill.setAttribute('role', 'status');
      pill.setAttribute('aria-live', 'polite');
      document.body.appendChild(pill);
    }
    pill.textContent = `UI ${Math.round(scale * 100)}% · Text ${Number(fontPx.toFixed(1))}px`;
    pill.classList.add('show');
    if (scaleHudTimer) clearTimeout(scaleHudTimer);
    scaleHudTimer = setTimeout(() => {
      pill.classList.remove('show');
    }, 1150);
  };

  let activeFontPx = Math.min(22, Math.max(12, parseFloat(localStorage.getItem('modesty_font_size')) || 15));
  let activeUiScale = Math.min(1.6, Math.max(0.8, Number(cfgUiScale) || Number(localStorage.getItem('modesty_ui_scale')) || 1));
  const savedWidth = localStorage.getItem('modesty_col_width') || '820px';
  const savedLiveTir = localStorage.getItem('modesty_live_tir') !== '0';
  const savedDefTrace = localStorage.getItem('modesty_default_trace') !== '0';

  const commitFontPx = (nextPx, showHud = false) => {
    activeFontPx = Math.min(22, Math.max(12, Math.round(nextPx * 2) / 2));
    const pxStr = `${activeFontPx}px`;
    localStorage.setItem('modesty_font_size', pxStr);
    applyReadingPrefs(pxStr, colWidthSelect?.value || savedWidth, liveTirCheck ? liveTirCheck.checked : savedLiveTir, defTraceCheck ? defTraceCheck.checked : savedDefTrace);
    syncSelectOption(fontSelect, pxStr, `Custom (${pxStr})`);
    if (showHud) showScaleHud(activeUiScale, activeFontPx);
  };

  const commitUiScale = async (nextScale, showHud = false) => {
    activeUiScale = Math.min(1.6, Math.max(0.8, Math.round(nextScale * 20) / 20));
    localStorage.setItem('modesty_ui_scale', String(activeUiScale));
    syncSelectOption(uiScaleSelect, String(activeUiScale), `Custom (${Math.round(activeUiScale * 100)}%)`);
    if (showHud) showScaleHud(activeUiScale, activeFontPx);
    if (window.modestyDesktop?.setUiScale) {
      try {
        await window.modestyDesktop.setUiScale(activeUiScale);
      } catch (err) {
        showToast(`Could not save interface scale: ${err.message}`, 'warn');
      }
    } else {
      document.documentElement.style.zoom = String(activeUiScale);
    }
  };

  applyReadingPrefs(`${activeFontPx}px`, savedWidth, savedLiveTir, savedDefTrace);
  syncSelectOption(fontSelect, `${activeFontPx}px`, `Custom (${activeFontPx}px)`);
  if (colWidthSelect) colWidthSelect.value = savedWidth;
  if (liveTirCheck) liveTirCheck.checked = savedLiveTir;
  if (defTraceCheck) defTraceCheck.checked = savedDefTrace;

  const onFontSelectChange = () => {
    const val = parseFloat(fontSelect.value);
    if (Number.isFinite(val)) commitFontPx(val, true);
  };
  if (fontSelect) {
    fontSelect.oninput = onFontSelectChange;
    fontSelect.onchange = onFontSelectChange;
  }
  if (colWidthSelect) {
    colWidthSelect.onchange = () => {
      localStorage.setItem('modesty_col_width', colWidthSelect.value);
      applyReadingPrefs(`${activeFontPx}px`, colWidthSelect.value, liveTirCheck?.checked, defTraceCheck?.checked);
    };
  }

  // Interface scale (Electron zoom factor, with CSS zoom fallback in browser)
  if (uiScaleSelect) {
    syncSelectOption(uiScaleSelect, String(activeUiScale), `Custom (${Math.round(activeUiScale * 100)}%)`);
    const onScaleSelectChange = () => {
      const scale = Number(uiScaleSelect.value) || 1;
      commitUiScale(scale, true);
    };
    uiScaleSelect.oninput = onScaleSelectChange;
    uiScaleSelect.onchange = onScaleSelectChange;
  }

  // Shift + Scroll (when not over horizontally scrollable code/tables) or Ctrl/Cmd + Scroll:
  // smoothly live-scale UI without double-scaling font size quadratically.
  const hasHorizontalScrollAncestor = (el) => {
    let cur = el instanceof Element ? el : null;
    while (cur && cur !== document.body) {
      if (cur.scrollWidth > cur.clientWidth + 2) {
        const ox = getComputedStyle(cur).overflowX;
        if (ox === 'auto' || ox === 'scroll') return true;
      }
      cur = cur.parentElement;
    }
    return false;
  };
  let lastWheelScaleAt = 0;
  window.addEventListener('wheel', (e) => {
    const isShiftZoom = e.shiftKey && !e.ctrlKey && !e.metaKey && !e.altKey;
    const isCtrlZoom = (e.ctrlKey || e.metaKey) && !e.shiftKey && !e.altKey;
    if (!isShiftZoom && !isCtrlZoom) return;
    if (isShiftZoom && hasHorizontalScrollAncestor(e.target)) return;
    const rawDelta = e.deltaY !== 0 ? e.deltaY : e.deltaX;
    if (!rawDelta || Math.abs(rawDelta) < 2) return;
    e.preventDefault();
    const now = performance.now();
    if (now - lastWheelScaleAt < 65) return;
    lastWheelScaleAt = now;
    const dir = rawDelta < 0 ? 1 : -1;
    commitUiScale(activeUiScale + dir * 0.05, true);
  }, { passive: false });

  // Ctrl/Cmd + 0 resets both UI scale (100%) and text size (15px)
  window.addEventListener('keydown', (e) => {
    if ((e.ctrlKey || e.metaKey) && !e.shiftKey && !e.altKey && e.key === '0') {
      e.preventDefault();
      commitFontPx(15, false);
      commitUiScale(1, true);
    }
  });

  // Workspace Chrome preferences (minimal resting canvas by default; toggleable in Settings)
  const CHROME_PREF_KEYS = [
    ['chrome-theme-dots', 'chromeThemeDots', false],
    ['chrome-topbar-tools', 'chromeTopbarTools', false],
    ['chrome-topbar-status', 'chromeTopbarStatus', false],
    ['chrome-composer-extra', 'chromeComposerExtra', false],
    ['chrome-m01-rail', 'chromeM01Rail', true],
  ];
  let savedChrome = {};
  try { savedChrome = JSON.parse(localStorage.getItem('modesty_chrome_prefs') || '{}') || {}; } catch {}
  const applyChromePrefs = () => {
    CHROME_PREF_KEYS.forEach(([id, dataKey, defaultOn]) => {
      const on = id in savedChrome ? Boolean(savedChrome[id]) : Boolean(defaultOn);
      document.body.dataset[dataKey] = on ? '1' : '0';
      const el = document.getElementById(id);
      if (el) el.checked = on;
    });
  };
  applyChromePrefs();
  CHROME_PREF_KEYS.forEach(([id]) => {
    const el = document.getElementById(id);
    if (!el) return;
    el.onchange = () => {
      savedChrome[id] = el.checked;
      localStorage.setItem('modesty_chrome_prefs', JSON.stringify(savedChrome));
      applyChromePrefs();
    };
  });
  $('#set-live-tir').onchange = () => {
    localStorage.setItem('modesty_live_tir', $('#set-live-tir').checked ? '1' : '0');
    liveTirEnabled = $('#set-live-tir').checked;
  };
  $('#set-default-trace').onchange = () => {
    localStorage.setItem('modesty_default_trace', $('#set-default-trace').checked ? '1' : '0');
    $('#show-thinking').checked = $('#set-default-trace').checked;
  };
  $('#show-thinking')?.addEventListener('change', () => {
    const on = $('#show-thinking').checked;
    localStorage.setItem('modesty_default_trace', on ? '1' : '0');
    if ($('#set-default-trace')) $('#set-default-trace').checked = on;
  });

  let searchTimer = null;
  $('#session-search').addEventListener('input', () => {
    clearTimeout(searchTimer);
    searchTimer = setTimeout(() => refreshSessions(), 160);
  });

  $('#refresh-memory').onclick = loadMemory;
  $('#save-memory').onclick = saveMemory;
  $('#refresh-approvals').onclick = loadApprovals;
  $('#refresh-rsi').onclick = () => {
    window.StudioModules?.MorningDesk?.load?.();
    loadRsi();
  };
  $('#refresh-audit').onclick = loadAudit;
  $('#refresh-plugins').onclick = loadPluginsAndVault;
  $('#refresh-settings').onclick = loadSettings;
  const pairBtn = $('#pairing-show');
  let pairingQrBlobUrl = null;
  if (pairBtn) {
    pairBtn.onclick = async () => {
      const area = $('#pairing-area');
      const caption = $('#pairing-caption');
      const img = $('#pairing-qr');
      const opening = area.classList.contains('hidden');
      area.classList.toggle('hidden');
      pairBtn.textContent = opening ? 'Hide QR' : 'Show QR';
      if (!opening) {
        if (pairingQrBlobUrl) {
          URL.revokeObjectURL(pairingQrBlobUrl);
          pairingQrBlobUrl = null;
          img.removeAttribute('src');
        }
        return;
      }
      caption.textContent = 'Loading...';
      try {
        const [svgRes, metaRes] = await Promise.all([
          apiFetch(`/api/pairing.svg?t=${Date.now()}`),
          apiFetch('/api/pairing'),
        ]);
        if (svgRes.ok) {
          const blob = await svgRes.blob();
          if (pairingQrBlobUrl) URL.revokeObjectURL(pairingQrBlobUrl);
          pairingQrBlobUrl = URL.createObjectURL(blob);
          img.src = pairingQrBlobUrl;
        } else {
          img.removeAttribute('src');
        }
        const data = metaRes.ok ? await metaRes.json().catch(() => null) : null;
        caption.textContent = data && data.ok
          ? `${data.name} - ${data.url} - open Modesty on the phone, tap Pair this iPhone, and scan.`
          : 'Pairing is not configured on this gateway yet (no pairing_url in the data dir).';
      } catch {
        caption.textContent = 'Could not reach the gateway.';
      }
    };
  }
  $('#rsi-export-btn').onclick = exportRsi;
  $('#sec-save').onclick = saveSecretHandle;

  $('#set-save-model').onclick = saveModelSettings;
  $('#set-reset-prompt').onclick = () => {
    if (defaultSystemPrompt) $('#set-system-prompt').value = defaultSystemPrompt;
  };
  $('#set-save-policy').onclick = savePolicySettings;
  $('#set-open-data').onclick = () => window.modestyDesktop?.openPath?.('~/.modesty');
  $('#set-open-repo').onclick = () => window.modestyDesktop?.openPath?.('~/modesty');

  $('#tg-save').onclick = () => saveTelegram(true);
  $('#tg-stop').onclick = () => saveTelegram(false);
  $('#dc-save').onclick = () => saveDiscord(true);
  $('#dc-stop').onclick = () => saveDiscord(false);
  $('#sms-save').onclick = saveSms;

  await Promise.all([pollStatus(true), loadModels(true), refreshSessions(), loadGateways(), loadRsi()]);

  // Truncated exponential backoff with jitter when offline/failing; pause while hidden.
  let statusFailCount = 0;
  let modelsFailCount = 0;
  let sessionsFailCount = 0;
  let statusPollTimer = null;
  let modelsPollTimer = null;
  let sessionsPollTimer = null;

  const backoffDelay = (baseMs, maxMs, fails) => {
    if (fails <= 0) return baseMs;
    const exp = Math.min(maxMs, baseMs * Math.pow(2, Math.min(fails, 6)));
    return Math.round(exp * (0.5 + Math.random() * 0.5));
  };

  const scheduleStatusPoll = () => {
    clearTimeout(statusPollTimer);
    if (document.hidden) return;
    statusPollTimer = setTimeout(async () => {
      if (document.hidden) return;
      const ok = await pollStatus(false);
      statusFailCount = ok ? 0 : statusFailCount + 1;
      scheduleStatusPoll();
    }, backoffDelay(3000, 60000, statusFailCount));
  };

  const scheduleModelsPoll = () => {
    clearTimeout(modelsPollTimer);
    if (document.hidden) return;
    modelsPollTimer = setTimeout(async () => {
      if (document.hidden) return;
      const ok = await loadModels(false);
      modelsFailCount = ok ? 0 : modelsFailCount + 1;
      scheduleModelsPoll();
    }, backoffDelay(15000, 120000, modelsFailCount));
  };

  const scheduleSessionsPoll = () => {
    clearTimeout(sessionsPollTimer);
    if (document.hidden) return;
    sessionsPollTimer = setTimeout(async () => {
      if (document.hidden) return;
      const ok = await refreshSessions();
      if (ok) {
        sessionsFailCount = 0;
        await syncOpenSessionFromPoll();
      } else {
        sessionsFailCount += 1;
      }
      scheduleSessionsPoll();
    }, backoffDelay(12000, 120000, sessionsFailCount));
  };

  scheduleStatusPoll();
  scheduleModelsPoll();
  scheduleSessionsPoll();

  document.addEventListener('visibilitychange', () => {
    if (document.hidden) {
      clearTimeout(statusPollTimer);
      clearTimeout(modelsPollTimer);
      clearTimeout(sessionsPollTimer);
      return;
    }
    statusFailCount = 0;
    modelsFailCount = 0;
    sessionsFailCount = 0;
    pollStatus(true).then((ok) => {
      statusFailCount = ok ? 0 : 1;
      scheduleStatusPoll();
    });
    refreshSessions().then(async (ok) => {
      if (ok) {
        sessionsFailCount = 0;
        await syncOpenSessionFromPoll();
      } else {
        sessionsFailCount = 1;
      }
      scheduleSessionsPoll();
    });
    scheduleModelsPoll();
  });
}

window.__modestyReady = init();
