const $ = (s) => document.querySelector(s);
const $$ = (s) => Array.from(document.querySelectorAll(s));

let API = 'http://127.0.0.1:8790';
let HOME_DIR = '';
let currentSession = null;
let busy = false;
let activeAbort = null;
let frameSeq = 0;

const VALID_THEMES = ['synthwave', 'fireside', 'obsidian', 'matcha', 'twilight', 'daylight'];

const VIEW_TITLES = {
  chat: 'Chat',
  memory: 'Memory & Identity',
  gateways: 'Gateways',
  approvals: 'Approvals',
  rsi: 'Active RSI Loop',
  audit: 'Audit Log',
  plugins: 'Vault & MCP',
  settings: 'Settings',
};

function escHtml(s) {
  return String(s)
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;');
}

function escAttr(s) {
  return escHtml(s).replace(/"/g, '&quot;').replace(/'/g, '&#39;');
}

function resolveAssetSrc(raw) {
  const s = String(raw || '').trim();
  if (!s) return '';
  if (/^(https?:|data:image\/|file:\/\/)/i.test(s)) return s;
  if (s.startsWith('~/') && HOME_DIR) return 'file://' + encodeURI(HOME_DIR + s.slice(1));
  if (s.startsWith('/')) return 'file://' + encodeURI(s);
  return s;
}

/* ── Sandboxed HTML/SVG Preview & Markdown Renderer ─────────────────────── */

function buildSandboxedSrcdoc(htmlCode, frameId, isSvg) {
  const resizeScript = `<script>
(function(){
  var id = ${JSON.stringify(frameId)};
  function send(){
    var h = Math.max(document.documentElement.scrollHeight || 0, document.body ? document.body.scrollHeight : 0);
    parent.postMessage({ __modestyFrameId: id, height: h }, '*');
  }
  window.addEventListener('load', send);
  if (typeof ResizeObserver !== 'undefined') {
    new ResizeObserver(send).observe(document.documentElement);
  }
  setTimeout(send, 60);
  setTimeout(send, 240);
})();
<` + `/script>`;

  const trimmed = String(htmlCode || '').trim();
  if (isSvg && !/^<!doctype|<html/i.test(trimmed)) {
    return `<!doctype html><html><head><meta charset="utf-8"><style>html,body{margin:0;padding:14px;background:#161311;color:#efe6dd;display:flex;justify-content:center;align-items:center;font-family:Inter,system-ui,sans-serif;}svg{max-width:100%;height:auto;}</style></head><body>${trimmed}${resizeScript}</body></html>`;
  }
  if (/^<!doctype|<html/i.test(trimmed)) {
    if (/<\/body>/i.test(trimmed)) {
      return trimmed.replace(/<\/body>/i, resizeScript + '</body>');
    }
    return trimmed + resizeScript;
  }
  return `<!doctype html><html><head><meta charset="utf-8"><style>html,body{margin:0;padding:16px;background:#161311;color:#efe6dd;font-family:Inter,-apple-system,Segoe UI,sans-serif;line-height:1.55;}a{color:#e09b52;}table{border-collapse:collapse;width:100%;}th,td{border:1px solid rgba(255,255,255,.12);padding:6px 10px;text-align:left;}img,svg,canvas{max-width:100%;height:auto;}</style></head><body>${trimmed}${resizeScript}</body></html>`;
}

function renderHtmlCard(lang, code, streaming) {
  const id = 'html_' + (++frameSeq) + '_' + Math.random().toString(36).slice(2, 6);
  const label = lang.toLowerCase() === 'svg' ? 'SVG Preview' : 'HTML Preview';
  if (streaming) {
    return `<div class="html-card"><div class="html-head"><div class="html-head-left"><span class="html-pill">${label}</span><span class="muted">streaming…</span></div></div><pre class="html-source-pre"><code>${escHtml(code)}</code></pre></div>`;
  }
  const srcdoc = buildSandboxedSrcdoc(code, id, lang.toLowerCase() === 'svg');
  return `<div class="html-card" data-html-card="${id}">
    <div class="html-head">
      <div class="html-head-left">
        <span class="html-pill">${label}</span>
        <div class="html-tabs">
          <button class="html-tab active" data-mode="preview" data-target="${id}">Preview</button>
          <button class="html-tab" data-mode="source" data-target="${id}">Source</button>
        </div>
      </div>
      <div class="html-head-right">
        <button class="html-action" data-expand="${id}">Expand</button>
        <button class="copy-btn" data-copy="src_${id}">Copy</button>
      </div>
    </div>
    <div class="html-preview-pane" id="prev_${id}">
      <iframe class="html-frame" id="frame_${id}" sandbox="allow-scripts" srcdoc="${escAttr(srcdoc)}"></iframe>
    </div>
    <div class="html-source-pane hidden" id="srcwrap_${id}">
      <pre><code id="src_${id}">${escHtml(code)}</code></pre>
    </div>
  </div>`;
}

function highlightCode(code, lang) {
  let s = escHtml(code);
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
      trailingFenceHtml = `<div class="code-wrap"><div class="code-head"><span>${escHtml(flang)}</span></div><pre><code>${highlightCode(fcode, flang)}</code></pre></div>`;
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
        html += `<div class="code-wrap"><div class="code-head"><span>${escHtml(lang || 'text')}</span><button class="copy-btn" data-copy="${id}">Copy</button></div><pre><code id="${id}">${highlightCode(code, langLow)}</code></pre></div>`;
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

function inlineMd(s) {
  let e = escHtml(s);
  const codeSlots = [];
  e = e.replace(/`([^`\n]+)`/g, (_m, inner) => {
    const idx = codeSlots.length;
    codeSlots.push(`<code>${inner}</code>`);
    return `\u0000CODE${idx}\u0000`;
  });

  e = e.replace(/!\[([^\]]*)\]\(([^)]+)\)/g, (_m, alt, rawSrc) => {
    const src = resolveAssetSrc(rawSrc);
    return `<img class="inline-img inline-img-sm" src="${escAttr(src)}" alt="${escAttr(alt)}" data-fullsrc="${escAttr(src)}" data-caption="${escAttr(alt)}" loading="lazy" />`;
  });

  e = e.replace(/\[([^\]]+)\]\(([^)]+)\)/g, (_m, label, rawUrl) => {
    const cleanUrl = rawUrl.replace(/&amp;/g, '&');
    const isLocalHtml = /\.(html?|svg)$/i.test(cleanUrl) && !/^https?:\/\//i.test(cleanUrl);
    const previewBtn = isLocalHtml
      ? ` <button class="inline-preview-btn" data-preview-html="${escAttr(cleanUrl)}">Preview</button>`
      : '';
    return `<a class="md-link" href="#" data-open-path="${escAttr(cleanUrl)}">${label}</a>${previewBtn}`;
  });

  e = e.replace(/\*\*\*([^\s*](?:[^*]*[^\s*])?)\*\*\*/g, '<strong><em>$1</em></strong>');
  e = e.replace(/\*\*([^\s*](?:[^*]*[^\s*])?)\*\*/g, '<strong>$1</strong>');
  e = e.replace(/(^|[\s([{"'])_([^\s_](?:[^_]*[^\s_])?)_(?=[\s)\]}.,!?;:'"]|$)/g, '$1<em>$2</em>');
  e = e.replace(/(^|[\s([{"'])\*([^\s*](?:[^*]*[^\s*])?)\*(?=[\s)\]}.,!?;:'"]|$)/g, '$1<em>$2</em>');
  e = e.replace(/~~([^~]+)~~/g, '<del>$1</del>');

  return e.replace(/\u0000CODE(\d+)\u0000/g, (_m, i) => codeSlots[Number(i)]);
}

/* ── Global Event Delegation (Iframe Resize, Lightbox, Copy, Shortcuts) ─── */

window.addEventListener('message', (ev) => {
  const d = ev.data;
  if (!d || !d.__modestyFrameId || !d.height) return;
  const iframe = document.getElementById('frame_' + d.__modestyFrameId);
  if (!iframe || iframe.dataset.expanded === '1') return;
  iframe.style.height = Math.max(120, Math.min(720, Number(d.height) + 16)) + 'px';
});

function openLightbox(src, caption) {
  let lb = document.getElementById('modesty-lightbox');
  if (!lb) {
    lb = document.createElement('div');
    lb.id = 'modesty-lightbox';
    lb.className = 'lightbox';
    lb.innerHTML = `<div class="lightbox-inner"><img id="lb-img" alt="" /><div class="lightbox-bar"><span id="lb-cap"></span><div class="lightbox-btns"><button id="lb-open" class="btn-ghost">Open External</button><button id="lb-close" class="btn-ghost">Close</button></div></div></div>`;
    lb.addEventListener('click', (e) => {
      if (e.target === lb || e.target.id === 'lb-close') lb.classList.remove('open');
    });
    document.body.appendChild(lb);
  }
  lb.querySelector('#lb-img').src = src;
  lb.querySelector('#lb-cap').textContent = caption || src;
  lb.querySelector('#lb-open').onclick = () => window.modestyDesktop?.openPath?.(src);
  lb.classList.add('open');
}

document.addEventListener('keydown', (e) => {
  if (e.key === 'Escape') {
    const lb = document.getElementById('modesty-lightbox');
    if (lb?.classList.contains('open')) {
      lb.classList.remove('open');
    } else if (busy && activeAbort) {
      activeAbort.abort();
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
      $('#sidebar')?.classList.remove('collapsed');
      $('#session-search')?.focus();
    } else if (k === 'b') {
      e.preventDefault();
      toggleSidebar();
    }
  }
});

document.addEventListener('click', async (ev) => {
  const copyBtn = ev.target.closest('.copy-btn');
  if (copyBtn) {
    const el = document.getElementById(copyBtn.dataset.copy);
    if (el && navigator.clipboard) {
      navigator.clipboard.writeText(el.textContent || '');
      copyBtn.textContent = 'Copied';
      setTimeout(() => { copyBtn.textContent = 'Copy'; }, 1200);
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

  const expBtn = ev.target.closest('[data-expand]');
  if (expBtn) {
    const id = expBtn.dataset.expand;
    const iframe = document.getElementById('frame_' + id);
    if (iframe) {
      const expanded = iframe.dataset.expanded === '1';
      iframe.dataset.expanded = expanded ? '0' : '1';
      iframe.style.height = expanded ? '360px' : '80vh';
      expBtn.textContent = expanded ? 'Expand' : 'Collapse';
    }
    return;
  }

  const img = ev.target.closest('.inline-img');
  if (img) {
    openLightbox(img.dataset.fullsrc || img.src, img.dataset.caption || img.alt);
    return;
  }

  const prevBtn = ev.target.closest('[data-preview-html]');
  if (prevBtn && window.modestyDesktop?.readHtmlFile) {
    const res = await window.modestyDesktop.readHtmlFile(prevBtn.dataset.previewHtml);
    if (res?.ok) {
      addMessage('assistant', `**Inline Preview:** \`${res.path}\`\n\n\`\`\`html\n${res.content}\n\`\`\``);
    } else {
      addMessage('assistant', `> **Preview failed:** ${res?.error || 'Could not read file'}`);
    }
    return;
  }

  const link = ev.target.closest('[data-open-path]');
  if (link) {
    ev.preventDefault();
    window.modestyDesktop?.openPath?.(link.dataset.openPath);
  }
});

/* ── App State & Initialization ─────────────────────────────────────────── */

let pendingCount = 0;
let autoApproveEnabled = false;
let liveTirEnabled = true;
let defaultSystemPrompt = '';
let activeModel = 'inkling2-mini';
let activeThinkingLevel = 'high';
let availableModels = [];

function toggleSidebar() {
  const sidebar = $('#sidebar');
  if (!sidebar) return;
  const collapsed = sidebar.classList.toggle('collapsed');
  localStorage.setItem('modesty_sidebar_collapsed', collapsed ? '1' : '0');
}

function applyTheme(name) {
  const t = VALID_THEMES.includes(name) ? name : 'synthwave';
  document.documentElement.dataset.theme = t;
  document.body.dataset.theme = t;
  $$('[data-pick-theme]').forEach((el) => el.classList.toggle('active', el.dataset.pickTheme === t));
}

function applyReadingPrefs(fontSize, colWidth, liveTir, defaultTrace) {
  document.documentElement.style.setProperty('--chat-font-size', fontSize || '15px');
  document.documentElement.style.setProperty('--chat-max-width', colWidth || '820px');
  liveTirEnabled = liveTir !== false;
  if ($('#show-thinking')) $('#show-thinking').checked = Boolean(defaultTrace);
}

function renderAutoExecBtn() {
  const btn = $('#auto-exec-btn');
  const lbl = $('#auto-exec-label');
  if (!btn || !lbl) return;
  btn.classList.toggle('on', autoApproveEnabled);
  lbl.textContent = autoApproveEnabled ? 'Auto' : 'Confirm';
}

async function setAutoApprove(enabled) {
  try {
    const r = await fetch(`${API}/api/policy/auto-approve`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ enabled }),
    });
    const d = await r.json();
    autoApproveEnabled = Boolean(d.auto_approve);
    renderAutoExecBtn();
  } catch {}
}

function setStreamingUi(isStreaming) {
  busy = isStreaming;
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
  try {
    const r = await fetch(`${API}/api/sessions`, { method: 'POST' });
    const d = await r.json();
    currentSession = d.id;
  } catch {
    currentSession = null;
  }
  resetChatView();
  switchView('chat');
  $('#header-title').textContent = 'New chat';
  await refreshSessions();
  $('#msg')?.focus();
}

function resetChatView() {
  const empty = $('#empty-state');
  const chat = $('#chat');
  chat.innerHTML = '';
  if (empty) {
    empty.classList.remove('hidden');
    chat.appendChild(empty);
  }
}

function switchView(name) {
  $$('.nav-item').forEach((b) => b.classList.toggle('active', b.dataset.view === name));
  $$('.view').forEach((v) => v.classList.toggle('active', v.id === `view-${name}`));
  if (name !== 'chat' || !currentSession) {
    $('#header-title').textContent = VIEW_TITLES[name] || 'Modesty';
  }
  if (name === 'memory') loadMemory();
  if (name === 'gateways') loadGateways();
  if (name === 'approvals') loadApprovals();
  if (name === 'rsi') loadRsi();
  if (name === 'audit') loadAudit();
  if (name === 'plugins') loadPluginsAndVault();
  if (name === 'settings') loadSettings();
}

/* ── Status & Sessions ──────────────────────────────────────────────────── */

function renderModelAndThinking() {
  const sel = $('#composer-model-select');
  if (sel) {
    const list = availableModels.length
      ? availableModels
      : [{ id: activeModel, loaded: true }];
    const hasActive = list.some((m) => m.id === activeModel);
    const items = hasActive ? list : [{ id: activeModel, loaded: false }, ...list];
    sel.innerHTML = '';
    for (const m of items) {
      const opt = document.createElement('option');
      opt.value = m.id;
      opt.textContent = m.loaded ? `${m.id} ●` : m.id;
      sel.appendChild(opt);
    }
    sel.value = activeModel;
  }
  $$('#composer-think-seg .think-opt').forEach((btn) => {
    btn.classList.toggle('active', btn.dataset.think === activeThinkingLevel);
  });
  if ($('#model-label')) $('#model-label').textContent = activeModel;
  if ($('#empty-model-name')) $('#empty-model-name').textContent = activeModel;
  if ($('#set-model') && document.activeElement !== $('#set-model')) {
    $('#set-model').value = activeModel;
  }
  if ($('#set-thinking-level')) {
    $('#set-thinking-level').value = activeThinkingLevel;
  }
}

async function loadModels() {
  try {
    const r = await fetch(`${API}/api/models`);
    if (!r.ok) return;
    const d = await r.json();
    if (d.active_model) activeModel = d.active_model;
    if (d.thinking_level) activeThinkingLevel = d.thinking_level;
    if (Array.isArray(d.models)) availableModels = d.models;
    renderModelAndThinking();
  } catch {}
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
  try {
    const r = await fetch(`${API}/api/model`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(payload),
    });
    if (r.ok) {
      const d = await r.json();
      if (d.active_model) activeModel = d.active_model;
      if (d.thinking_level) activeThinkingLevel = d.thinking_level;
      renderModelAndThinking();
    }
  } catch {}
}

async function pollStatus() {
  try {
    const r = await fetch(`${API}/api/status`);
    const d = await r.json();
    const b = d.basalt || {};
    if (d.active_model) activeModel = d.active_model;
    else if (b.model) activeModel = b.model;
    if (d.thinking_level) activeThinkingLevel = d.thinking_level;
    $('#conn-dot')?.classList.toggle('online', Boolean(b.reachable));
    renderModelAndThinking();
    $('#temp-label').textContent = b.temp_c ? `${Math.round(b.temp_c)}°C` : '—°C';
    $('#ctx-label').textContent = b.ctx ? `${Math.round(b.ctx / 1024)}K` : '—';
    $('#plugins-chip').textContent = `${d.plugins || 0} MCP`;

    const used = Number(b.vram_used_mib || 0);
    const total = Number(b.vram_total_mib || 0);
    const pct = total > 0 ? Math.min(100, (used / total) * 100) : 0;
    $('#vram-label').textContent = total > 0
      ? `${(used / 1024).toFixed(1)} / ${(total / 1024).toFixed(1)} GiB`
      : (b.reachable ? 'Online' : 'Offline');
    $('#vram-fill').style.width = `${pct.toFixed(1)}%`;

    pendingCount = d.pending_approvals || 0;
    autoApproveEnabled = Boolean(d.auto_approve);
    renderAutoExecBtn();
    const badge = $('#approval-count');
    badge.textContent = pendingCount;
    badge.classList.toggle('hidden', pendingCount === 0);
    updateSysState();
  } catch {
    $('#conn-dot')?.classList.remove('online');
    $('#vram-label').textContent = 'Offline';
  }
}

async function refreshSessions() {
  try {
    const q = ($('#session-search')?.value || '').trim();
    const url = q ? `${API}/api/sessions?q=${encodeURIComponent(q)}` : `${API}/api/sessions`;
    const r = await fetch(url);
    const list = await r.json();
    const el = $('#sessions');
    el.innerHTML = '';
    for (const s of list) {
      const cnt = s.message_count || 0;
      const rawTitle = (s.title || '').trim();
      const label = (!rawTitle || rawTitle === 'New session') ? 'New chat' : rawTitle;
      const item = document.createElement('div');
      item.className = 'session-item'
        + (s.id === currentSession ? ' active' : '')
        + (cnt === 0 ? ' empty-sess' : '');

      const titleSpan = document.createElement('span');
      titleSpan.className = 'session-title';
      titleSpan.textContent = label;
      titleSpan.title = label;

      const actions = document.createElement('div');
      actions.className = 'session-actions';

      const renBtn = document.createElement('button');
      renBtn.className = 'sess-act-btn';
      renBtn.title = 'Rename thread';
      renBtn.textContent = '✎';
      renBtn.onclick = async (ev) => {
        ev.stopPropagation();
        const next = window.prompt('Rename thread:', label);
        if (next && next.trim()) {
          await fetch(`${API}/api/sessions/${encodeURIComponent(s.id)}`, {
            method: 'PATCH',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ title: next.trim() }),
          });
          if (s.id === currentSession) $('#header-title').textContent = next.trim();
          refreshSessions();
        }
      };

      const delBtn = document.createElement('button');
      delBtn.className = 'sess-act-btn del';
      delBtn.title = 'Delete thread';
      delBtn.textContent = '×';
      delBtn.onclick = async (ev) => {
        ev.stopPropagation();
        await fetch(`${API}/api/sessions/${encodeURIComponent(s.id)}`, { method: 'DELETE' });
        if (s.id === currentSession) {
          currentSession = null;
          resetChatView();
          $('#header-title').textContent = 'Chat';
        }
        refreshSessions();
      };

      actions.appendChild(renBtn);
      actions.appendChild(delBtn);
      item.appendChild(titleSpan);
      item.appendChild(actions);
      item.onclick = () => selectSession(s.id, label);
      el.appendChild(item);
    }
  } catch {}
}

async function selectSession(id, label) {
  currentSession = id;
  switchView('chat');
  if (label) $('#header-title').textContent = label;
  await refreshSessions();
  const r = await fetch(`${API}/api/sessions/${encodeURIComponent(id)}/messages`);
  const msgs = await r.json();
  const chat = $('#chat');
  chat.innerHTML = '';
  let rendered = 0;
  for (const m of msgs) {
    if (m.role === 'system' || m.role === 'tool') continue;
    const body = (m.content || '').trim();
    const reasoning = (m.reasoning_content || '').trim();
    if (m.role === 'assistant' && !body && !reasoning) continue;
    const row = addMessage(m.role === 'user' ? 'user' : 'assistant', m.content || '');
    if (m.role === 'assistant' && reasoning) {
      const panel = createReasoningPanel(false);
      panel.setComplete(reasoning, 0, null);
      row.insertBefore(panel.el, row.querySelector('.bubble'));
    }
    rendered++;
  }
  if (rendered === 0) resetChatView();
}

/* ── Chat UI Components (ReasoningPanel, TIR Pills, Approvals) ──────────── */

function scrollChat(force = false) {
  const sc = $('#chat-scroll');
  if (!sc) return;
  const distFromBottom = sc.scrollHeight - sc.scrollTop - sc.clientHeight;
  if (force || distFromBottom < 140) {
    sc.scrollTop = sc.scrollHeight;
  }
}

/* ── Reactive Synthwave Hairline & Liquid-Ink DOM Prism Helpers ──────────── */

let hairlineRippleTimer = null;
function triggerHairlineRipple(ta) {
  const hl = $('#composer-hairline');
  if (!hl) return;
  const pos = ta?.selectionStart ?? 0;
  const lineStart = (ta?.value || '').lastIndexOf('\n', Math.max(0, pos - 1)) + 1;
  const col = Math.max(0, pos - lineStart);
  const estCols = Math.max(24, Math.floor(((ta?.clientWidth || 680) - 16) / 8.2));
  const pct = Math.max(4, Math.min(96, (col / estCols) * 100));
  hl.style.setProperty('--ripple-x', `${pct.toFixed(1)}%`);
  hl.classList.remove('ripple');
  void hl.offsetWidth;
  hl.classList.add('ripple');
  clearTimeout(hairlineRippleTimer);
  hairlineRippleTimer = setTimeout(() => hl.classList.remove('ripple'), 440);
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

function addMessage(role, content, animate = false) {
  const empty = $('#empty-state');
  if (empty) empty.classList.add('hidden');
  const chat = $('#chat');
  const row = document.createElement('div');
  row.className = `msg-row ${role}` + (animate ? ' entering' : '');
  const bubble = document.createElement('div');
  bubble.className = 'bubble' + (role === 'assistant' ? ' md' : '');
  if (role === 'assistant') {
    if (!content) {
      bubble.classList.add('hidden');
    } else {
      bubble.innerHTML = renderMarkdown(content, false);
    }
  } else {
    bubble.textContent = content;
  }
  row.appendChild(bubble);
  chat.appendChild(row);
  scrollChat(animate || role === 'user');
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

  return {
    el,
    append(chunk) {
      body.textContent += chunk;
      body.scrollTop = body.scrollHeight;
    },
    setLabel(text, whisper = '') {
      if (whisper) {
        labelEl.innerHTML = `${escHtml(text)}<span class="reason-whisper">— ${escHtml(whisper)}</span>`;
      } else {
        labelEl.textContent = text;
      }
    },
    setComplete(fullText, hopCount, elapsedSec) {
      el.classList.remove('thinking');
      if (fullText != null) body.textContent = fullText;
      const parts = [];
      if (elapsedSec != null) parts.push(`Thought for ${elapsedSec}s`);
      else parts.push('Reasoning');
      if (hopCount > 0) parts.push(`${hopCount} TIR hop${hopCount === 1 ? '' : 's'}`);
      labelEl.textContent = parts.join(' · ');
      if (!userToggled) el.classList.remove('open');
    },
  };
}

function ensureTirBar(row) {
  let bar = row.querySelector('.tir-pills-bar');
  if (!bar) {
    bar = document.createElement('div');
    bar.className = 'tir-pills-bar';
    row.insertBefore(bar, row.querySelector('.bubble'));
  }
  return bar;
}

async function consumeSseStream(res, onToolExecuted) {
  const row = addMessage('assistant', '');
  const showThinking = Boolean($('#show-thinking')?.checked);
  const reasoning = createReasoningPanel(showThinking);
  row.insertBefore(reasoning.el, row.querySelector('.bubble'));

  let rawMarkdown = '';
  let rawReasoning = '';
  let hopCount = 0;
  let hopMs = 0;
  let collapsedOnContent = false;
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

  let revealedPos = 0;
  let revealVel = 60;
  let lastFrameTs = performance.now();
  let lastRenderedLen = 0;
  let inkRaf = null;
  let streamFinished = false;
  let onRevealComplete = null;

  const paintMarkdownFrame = (isStreaming, cooling = false) => {
    if (!rawMarkdown) return;
    const bub = row.querySelector('.bubble');
    bub.classList.remove('hidden');
    const slice = isStreaming ? rawMarkdown.slice(0, Math.min(rawMarkdown.length, Math.floor(revealedPos))) : rawMarkdown;
    if (!slice) return;
    bub.innerHTML = renderMarkdown(slice, isStreaming);
    decorateInkTip(bub, cooling);
    scrollChat();
  };

  const stepInkLoop = (ts) => {
    inkRaf = null;
    const dt = Math.min(0.05, Math.max(0.008, (ts - lastFrameTs) / 1000));
    lastFrameTs = ts;
    const total = rawMarkdown.length;

    if (revealedPos < total) {
      const backlog = total - revealedPos;
      const targetVel = Math.max(58, backlog * (streamFinished ? 18.0 : 11.5));
      const blend = 1 - Math.exp(-dt * 14.0);
      revealVel += (targetVel - revealVel) * blend;
      revealedPos = Math.min(total, revealedPos + Math.max(1, revealVel * dt));

      const curLen = Math.floor(revealedPos);
      if (curLen !== lastRenderedLen) {
        lastRenderedLen = curLen;
        paintMarkdownFrame(true, false);
      }
      if (revealedPos < total) {
        inkRaf = requestAnimationFrame(stepInkLoop);
        return;
      }
    }

    if (streamFinished && onRevealComplete) {
      const cb = onRevealComplete;
      onRevealComplete = null;
      cb();
    }
  };

  const scheduleMarkdownRender = () => {
    if (!inkRaf) {
      lastFrameTs = performance.now();
      inkRaf = requestAnimationFrame(stepInkLoop);
    }
  };

  const flushMarkdown = (streaming) => {
    if (inkRaf) { cancelAnimationFrame(inkRaf); inkRaf = null; }
    if (!rawMarkdown) return;
    revealedPos = rawMarkdown.length;
    lastRenderedLen = rawMarkdown.length;
    paintMarkdownFrame(streaming, !streaming);
  };

  const reader = res.body.getReader();
  const dec = new TextDecoder();
  let buf = '';

  try {
    while (true) {
      const { done, value } = await reader.read();
      if (done) break;
      buf += dec.decode(value, { stream: true });
      let start = 0;
      let idx;
      while ((idx = buf.indexOf('\n\n', start)) !== -1) {
        const frame = buf.slice(start, idx);
        start = idx + 2;
        const line = frame.split('\n').find((l) => l.startsWith('data:'));
        if (!line) continue;
        let ev;
        try { ev = JSON.parse(line.slice(5).trim()); } catch { continue; }
        const kind = ev.event || ev.type;

        if (kind === 'reasoning_delta') {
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
            scheduleMarkdownRender();
          }
        } else if (kind === 'tool_call_progress') {
          const kb = (Number(ev.bytes || 0) / 1024).toFixed(1);
          reasoning.setLabel(`Drafting ${ev.tool || 'tool'} (${kb} KB)…`);
        } else if (kind === 'tir_hop') {
          hopCount += 1;
          const ms = Number(ev.latency_ms || 0);
          hopMs += ms;
          if (liveTirEnabled) {
            const bar = ensureTirBar(row);
            const chip = document.createElement('span');
            chip.className = 'tir-chip ' + (ev.ok === false ? 'err' : 'ok');
            chip.title = `${ev.tool}: ${ev.summary || ''}`;
            chip.innerHTML = `<span>⚡ ${escHtml(ev.tool || 'tir')}</span><span class="tir-chip-ms">${ms.toFixed(1)}ms</span>${ev.summary ? `<span class="tir-chip-sum">${escHtml(ev.summary)}</span>` : ''}`;
            bar.appendChild(chip);
          }
        } else if (kind === 'kv_rollback') {
          if (liveTirEnabled) {
            const bar = ensureTirBar(row);
            const chip = document.createElement('span');
            chip.className = 'tir-chip warn';
            chip.textContent = `↩ KV rollback -${ev.tokens_reclaimed || 0} tok`;
            bar.appendChild(chip);
          }
        } else if (kind === 'kv_fold') {
          if (liveTirEnabled) {
            const bar = ensureTirBar(row);
            const chip = document.createElement('span');
            chip.className = 'tir-chip ok';
            chip.textContent = `⤓ KV fold -${ev.tokens_saved || 0} tok`;
            bar.appendChild(chip);
          }
        } else if (kind === 'tool_executed' && ev.outcome) {
          if (onToolExecuted) {
            onToolExecuted(ev.tool, ev.outcome);
          } else if (liveTirEnabled) {
            const bar = ensureTirBar(row);
            const chip = document.createElement('span');
            chip.className = 'tir-chip ' + (ev.outcome.ok ? 'ok' : 'err');
            chip.title = (ev.outcome.output || '').slice(0, 400);
            chip.textContent = `${ev.outcome.ok ? '✓' : '✗'} ${ev.tool}`;
            bar.appendChild(chip);
          }
        } else if (kind === 'tool_call_pending' && ev.approval) {
          reasoning.setLabel(`Waiting for approval (${ev.approval.request?.kind || 'effect'})`);
          makeApprovalCard(ev.approval, $('#chat'));
          pollStatus();
        } else if (kind === 'error') {
          rawMarkdown += `\n\n> **Error:** ${ev.message || 'unknown'}`;
          flushMarkdown(false);
        } else if (kind === 'done' && ev.trace) {
          if (ev.trace.session_id) currentSession = ev.trace.session_id;
          const totalSec = ((performance.now() - startedAt) / 1000).toFixed(1);
          if (!rawReasoning.trim() && hopCount === 0) {
            reasoning.el.remove();
          } else {
            reasoning.setComplete(null, hopCount, totalSec);
          }
          if (rawMarkdown) {
            streamFinished = true;
            if (revealedPos < rawMarkdown.length && rawMarkdown.length - revealedPos <= 160) {
              await new Promise((resolve) => {
                onRevealComplete = resolve;
                scheduleMarkdownRender();
              });
            }
            flushMarkdown(false);
          }
          triggerHairlineDone();

          const foot = document.createElement('div');
          foot.className = 'msg-footer';
          const tokS = Number(ev.trace.decode_tok_s || 0).toFixed(0);
          const meta = document.createElement('span');
          meta.className = 'meta-txt';
          meta.textContent = `${ev.trace.tir_hops?.length || 0} TIR · ${tokS} tok/s · ${totalSec}s`;
          foot.appendChild(meta);

          if (rawMarkdown.trim()) {
            const copyAns = document.createElement('button');
            copyAns.className = 'fb-btn';
            copyAns.title = 'Copy response';
            copyAns.textContent = 'Copy';
            copyAns.onclick = () => {
              navigator.clipboard?.writeText(rawMarkdown);
              copyAns.textContent = 'Copied';
              setTimeout(() => { copyAns.textContent = 'Copy'; }, 1200);
            };
            foot.appendChild(copyAns);
          }

          const up = document.createElement('button');
          up.className = 'fb-btn';
          up.title = 'Good turn (RSI)';
          up.textContent = '👍';
          const down = document.createElement('button');
          down.className = 'fb-btn';
          down.title = 'Needs improvement (RSI)';
          down.textContent = '👎';
          const sendFb = async (fb, btn) => {
            await fetch(`${API}/api/rsi/feedback`, {
              method: 'POST',
              headers: { 'Content-Type': 'application/json' },
              body: JSON.stringify({ session_id: currentSession, feedback: fb }),
            });
            btn.style.borderColor = fb === 'good' ? 'var(--green)' : 'var(--red)';
            loadRsi();
          };
          up.onclick = () => sendFb('good', up);
          down.onclick = () => sendFb('bad', down);
          foot.appendChild(up);
          foot.appendChild(down);
          row.appendChild(foot);

          await Promise.all([refreshSessions(), loadRsi(), pollStatus()]);
        }
      }
      if (start > 0) buf = buf.slice(start);
    }
  } finally {
    clearInterval(elapsedTimer);
    if (renderTimer) clearTimeout(renderTimer);
    if (renderDirty && rawMarkdown) flushMarkdown(false);
    const totalSec = ((performance.now() - startedAt) / 1000).toFixed(1);
    if (!rawReasoning.trim() && hopCount === 0 && reasoning.el.parentNode) {
      reasoning.el.remove();
    } else if (reasoning.el.classList.contains('thinking')) {
      reasoning.setComplete(null, hopCount, totalSec);
    }
  }
}

function makeApprovalCard(ap, container) {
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
    ok.disabled = true;
    okAuto.disabled = true;
    no.disabled = true;
    if (enableAuto) await setAutoApprove(true);
    actions.textContent = approve ? 'Executing & continuing…' : 'Denied — notifying model…';
    activeAbort = new AbortController();
    setStreamingUi(true);
    try {
      const r = await fetch(`${API}/api/approvals/${ap.id}/decide-stream`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ approve }),
        signal: activeAbort.signal,
      });
      await consumeSseStream(r, (tool, outcome) => {
        const preview = (outcome.output || outcome.status || '').trim();
        const clipped = preview.length > 220 ? preview.slice(0, 220) + '…' : preview;
        actions.textContent = (approve ? `✓ Approved (${tool}: ${outcome.status})` : `✗ Denied (${tool})`)
          + (clipped ? ` — ${clipped}` : '');
      });
    } catch (err) {
      if (err.name !== 'AbortError') {
        actions.textContent = `⚠ Error continuing turn: ${err.message}`;
      }
    } finally {
      activeAbort = null;
      setStreamingUi(false);
      pollStatus();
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
  scrollChat();
}

async function send() {
  if (busy) {
    if (activeAbort) activeAbort.abort();
    return;
  }
  const input = $('#msg');
  const text = input.value.trim();
  if (!text) return;
  input.value = '';
  input.style.height = 'auto';

  if (text.startsWith('/preview ')) {
    const target = text.slice(9).trim();
    addMessage('user', text);
    if (/\.(png|jpe?g|webp|gif)$/i.test(target)) {
      addMessage('assistant', `![${target.split('/').pop()}](${target})`);
    } else if (window.modestyDesktop?.readHtmlFile) {
      const res = await window.modestyDesktop.readHtmlFile(target);
      if (res?.ok) {
        addMessage('assistant', `**Inline Preview:** \`${res.path}\`\n\n\`\`\`html\n${res.content}\n\`\`\``);
      } else {
        addMessage('assistant', `> **Preview failed:** ${res?.error || 'Could not load file'}`);
      }
    }
    input.focus();
    return;
  }

  activeAbort = new AbortController();
  setStreamingUi(true);
  triggerHairlineSweep();
  addMessage('user', text, true);

  try {
    const res = await fetch(`${API}/api/chat`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        session_id: currentSession,
        message: text,
        model: activeModel,
        thinking_level: activeThinkingLevel,
      }),
      signal: activeAbort.signal,
    });
    await consumeSseStream(res);
  } catch (err) {
    if (err.name !== 'AbortError') {
      addMessage('assistant', `> **Connection error:** ${err.message}`);
    }
  } finally {
    activeAbort = null;
    setStreamingUi(false);
    input.focus();
  }
}

/* ── Memory View ────────────────────────────────────────────────────────── */

async function loadMemory() {
  try {
    const r = await fetch(`${API}/api/memory`);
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
    const r = await fetch(`${API}/api/memory`, {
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
    const r = await fetch(`${API}/api/gateways`);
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
    const r = await fetch(`${API}/api/gateways/telegram`, {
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
    msg.textContent = d.running
      ? (d.bot_username ? `Connected as @${d.bot_username}` : 'Connected!')
      : (!enable ? 'Disconnected' : `⚠ ${d.error || 'Connection failed'}`);
  } catch (err) {
    msg.textContent = `⚠ ${err.message}`;
  }
  loadGateways();
}

async function saveDiscord(enable) {
  const msg = $('#dc-msg');
  msg.textContent = 'Saving…';
  try {
    const r = await fetch(`${API}/api/gateways/discord`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        bot_token: $('#dc-token').value,
        channel_ids: $('#dc-channels').value,
        allowed_user_ids: $('#dc-users').value,
        enable,
      }),
    });
    const d = await r.json();
    $('#dc-token').value = '';
    msg.textContent = d.running ? 'Connected!' : (enable ? 'Saved' : 'Disconnected');
  } catch (err) {
    msg.textContent = `⚠ ${err.message}`;
  }
  loadGateways();
}

async function saveSms() {
  const msg = $('#sms-msg');
  msg.textContent = 'Saving…';
  await fetch(`${API}/api/gateways/sms`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({
      account_sid: $('#sms-sid').value,
      auth_token: $('#sms-token').value,
      from_number: $('#sms-from').value,
      allowed_from: $('#sms-allowed').value,
    }),
  });
  $('#sms-token').value = '';
  msg.textContent = 'Saved in encrypted vault!';
  loadGateways();
}

/* ── Approvals, RSI, Audit, Vault & Settings ────────────────────────────── */

async function loadApprovals() {
  const el = $('#approvals-list');
  el.innerHTML = '';
  const r = await fetch(`${API}/api/approvals`);
  const list = await r.json();
  if (!list.length) {
    el.innerHTML = '<div class="panel-card muted">No pending approvals. Verified shadow diffs auto-apply with backup snapshots.</div>';
    return;
  }
  for (const ap of list) makeApprovalCard(ap, el);
}

async function loadRsi() {
  try {
    const r = await fetch(`${API}/api/rsi`);
    const sc = await r.json();
    const topTools = (sc.top_tir_tools || []).map(([t, n]) => `${t} (${n})`).join(' · ') || 'none yet';
    $('#rsi-body').innerHTML = `
      <div class="stat-grid">
        <div class="stat-card"><div class="k">Total Turns</div><div class="v">${sc.total_turns || 0}</div><div class="s">👍 ${sc.feedback_good || 0} · 👎 ${sc.feedback_bad || 0}</div></div>
        <div class="stat-card"><div class="k">TIR Efficiency</div><div class="v">${Number(sc.tir_efficiency_pct || 0).toFixed(1)}%</div><div class="s">${sc.total_tir_hops || 0} TIR hops (${sc.tir_ok_hops || 0} ok)</div></div>
        <div class="stat-card"><div class="k">KV Cache Hit</div><div class="v">${Number(sc.kv_cache_hit_pct || 0).toFixed(1)}%</div><div class="s">${sc.total_kv_folds || 0} folds · ${sc.total_kv_rollbacks || 0} rollbacks</div></div>
        <div class="stat-card"><div class="k">Median Decode</div><div class="v">${Number(sc.median_decode_tok_s || 0).toFixed(0)} tok/s</div><div class="s">Verified diffs: ${sc.verified_diffs_applied || 0}</div></div>
        <div class="stat-card"><div class="k">Client Tools / Turn</div><div class="v">${Number(sc.mean_client_tools_per_turn || 0).toFixed(2)}</div><div class="s">Pre-TIR 9.9 · p90 ${sc.p90_client_tools_per_turn || 0}</div></div>
        <div class="stat-card"><div class="k">Anomalies Tagged</div><div class="v">${sc.anomalous_turns || 0}</div><div class="s">Prioritized for RSI export</div></div>
      </div>
      <div class="panel-card">
        <div class="card-sub">Top In-GPU TIR Tools</div>
        <div style="font-family:var(--font-mono);font-size:12.5px;">${escHtml(topTools)}</div>
      </div>
    `;
  } catch {}
}

async function exportRsi() {
  const out = $('#rsi-export-out');
  out.classList.remove('hidden');
  out.innerHTML = '<div class="card-sub">Exporting zero-PII traces…</div>';
  try {
    const r = await fetch(`${API}/api/rsi/export`, { method: 'POST' });
    const d = await r.json();
    out.innerHTML = `
      <div class="card-head"><h3>Exported ${d.exported_traces || 0} Traces</h3><span class="state-pill live">Dry-Run Ready</span></div>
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
  const r = await fetch(`${API}/api/audit`);
  const rows = await r.json();
  if (!rows.length) {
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
}

async function loadPluginsAndVault() {
  try {
    const [pr, sr] = await Promise.all([
      fetch(`${API}/api/plugins`).then((r) => r.json()),
      fetch(`${API}/api/secrets`).then((r) => r.json()),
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
          const rest = h.replace(/^secret:\/\//, '');
          const [scope, name] = rest.split('/');
          await fetch(`${API}/api/secrets/${encodeURIComponent(scope)}/${encodeURIComponent(name)}`, { method: 'DELETE' });
          loadPluginsAndVault();
          loadGateways();
        };
        row.appendChild(span);
        row.appendChild(del);
        sl.appendChild(row);
      }
    }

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
  } catch {}
}

async function saveSecretHandle() {
  const msg = $('#sec-msg');
  msg.textContent = 'Sealing…';
  try {
    const r = await fetch(`${API}/api/secrets`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        scope: $('#sec-scope').value,
        name: $('#sec-name').value,
        value: $('#sec-value').value,
      }),
    });
    const d = await r.json().catch(() => ({ ok: false }));
    if (d.ok) {
      $('#sec-value').value = '';
      msg.textContent = `Sealed ${d.handle}`;
      loadPluginsAndVault();
      loadGateways();
    } else {
      msg.textContent = `⚠ ${d.error || 'Failed'}`;
    }
  } catch (err) {
    msg.textContent = `⚠ ${err.message}`;
  }
}

async function loadSettings() {
  try {
    const r = await fetch(`${API}/api/settings`);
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
    if ($('#tir-chip')) $('#tir-chip').textContent = cfg.tir_mode || 'kernel_merge';

    $('#set-auto-approve').checked = Boolean(cfg.auto_approve);
    $('#set-auto-diff').checked = pol.auto_apply_verified_diff !== false;
    $('#set-pol-write').value = pol.write_file || 'confirm';
    $('#set-pol-exec').value = pol.exec_command || 'confirm';
    $('#set-pol-plugin').value = pol.plugin_tool || 'confirm';
    $('#set-pol-msg').value = pol.send_message || 'confirm';
    $('#set-workspaces').value = (pol.allowed_workspaces || []).join('\n');
    $('#set-deny-patterns').value = (pol.deny_command_patterns || []).join('\n');
  } catch {}
}

async function saveModelSettings() {
  const msg = $('#set-model-msg');
  msg.textContent = 'Saving…';
  try {
    const r = await fetch(`${API}/api/settings`, {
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
    const d = await r.json();
    await loadModels();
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
    const r = await fetch(`${API}/api/settings`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        auto_approve: $('#set-auto-approve').checked,
        auto_apply_verified_diff: $('#set-auto-diff').checked,
        write_file: $('#set-pol-write').value,
        exec_command: $('#set-pol-exec').value,
        plugin_tool: $('#set-pol-plugin').value,
        send_message: $('#set-pol-msg').value,
        allowed_workspaces: splitLines($('#set-workspaces').value),
        deny_command_patterns: splitLines($('#set-deny-patterns').value),
      }),
    });
    const d = await r.json();
    autoApproveEnabled = Boolean(d.auto_approve);
    renderAutoExecBtn();
    msg.textContent = 'Safety policy applied live & saved!';
  } catch (err) {
    msg.textContent = `⚠ ${err.message}`;
  }
}

/* ── Boot ───────────────────────────────────────────────────────────────── */

async function init() {
  if (window.modestyDesktop?.getConfig) {
    const cfg = await window.modestyDesktop.getConfig();
    if (cfg?.apiBase) API = cfg.apiBase;
    if (cfg?.homeDir) HOME_DIR = cfg.homeDir;
  }

  $$('.nav-item').forEach((b) => { b.onclick = () => switchView(b.dataset.view); });
  $$('.starter').forEach((b) => {
    b.onclick = () => {
      $('#msg').value = b.dataset.prompt;
      send();
    };
  });

  $('#new-session').onclick = createNewChat;
  $('#top-new-chat').onclick = createNewChat;
  $('#sidebar-toggle').onclick = toggleSidebar;
  if (localStorage.getItem('modesty_sidebar_collapsed') === '1') {
    $('#sidebar')?.classList.add('collapsed');
  }

  const ta = $('#msg');
  ta.addEventListener('input', () => {
    ta.style.height = 'auto';
    ta.style.height = Math.min(ta.scrollHeight, 180) + 'px';
    triggerHairlineRipple(ta);
  });
  ta.addEventListener('keydown', (e) => {
    if (e.key === 'Enter' && !e.shiftKey) {
      e.preventDefault();
      send();
    }
  });
  $('#send').onclick = send;
  $('#auto-exec-btn').onclick = () => setAutoApprove(!autoApproveEnabled);

  $('#composer-model-select')?.addEventListener('change', (e) => {
    selectModelOrThinking(e.target.value, null);
  });
  $$('#composer-think-seg .think-opt').forEach((btn) => {
    btn.onclick = () => selectModelOrThinking(null, btn.dataset.think);
  });

  // Theme selection (dots + settings cards)
  if (!localStorage.getItem('modesty_theme_synth_init')) {
    localStorage.setItem('modesty_theme', 'synthwave');
    localStorage.setItem('modesty_theme_synth_init', '1');
  }
  const savedTheme = localStorage.getItem('modesty_theme') || 'synthwave';
  applyTheme(savedTheme);
  $$('[data-pick-theme]').forEach((el) => {
    el.onclick = () => {
      const t = el.dataset.pickTheme;
      applyTheme(t);
      localStorage.setItem('modesty_theme', t);
    };
  });

  // Reading preferences
  const savedFont = localStorage.getItem('modesty_font_size') || '15px';
  const savedWidth = localStorage.getItem('modesty_col_width') || '820px';
  const savedLiveTir = localStorage.getItem('modesty_live_tir') !== '0';
  const savedDefTrace = localStorage.getItem('modesty_default_trace') !== '0';
  applyReadingPrefs(savedFont, savedWidth, savedLiveTir, savedDefTrace);

  $('#set-font-size').value = savedFont;
  $('#set-col-width').value = savedWidth;
  $('#set-live-tir').checked = savedLiveTir;
  $('#set-default-trace').checked = savedDefTrace;

  $('#set-font-size').onchange = () => {
    localStorage.setItem('modesty_font_size', $('#set-font-size').value);
    applyReadingPrefs($('#set-font-size').value, $('#set-col-width').value, $('#set-live-tir').checked, $('#set-default-trace').checked);
  };
  $('#set-col-width').onchange = () => {
    localStorage.setItem('modesty_col_width', $('#set-col-width').value);
    applyReadingPrefs($('#set-font-size').value, $('#set-col-width').value, $('#set-live-tir').checked, $('#set-default-trace').checked);
  };
  $('#set-live-tir').onchange = () => {
    localStorage.setItem('modesty_live_tir', $('#set-live-tir').checked ? '1' : '0');
    liveTirEnabled = $('#set-live-tir').checked;
  };
  $('#set-default-trace').onchange = () => {
    localStorage.setItem('modesty_default_trace', $('#set-default-trace').checked ? '1' : '0');
    $('#show-thinking').checked = $('#set-default-trace').checked;
  };

  let searchTimer = null;
  $('#session-search').addEventListener('input', () => {
    clearTimeout(searchTimer);
    searchTimer = setTimeout(() => refreshSessions(), 160);
  });

  $('#refresh-memory').onclick = loadMemory;
  $('#save-memory').onclick = saveMemory;
  $('#refresh-approvals').onclick = loadApprovals;
  $('#refresh-rsi').onclick = loadRsi;
  $('#refresh-audit').onclick = loadAudit;
  $('#refresh-plugins').onclick = loadPluginsAndVault;
  $('#refresh-settings').onclick = loadSettings;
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

  await Promise.all([pollStatus(), loadModels(), refreshSessions(), loadGateways(), loadRsi()]);
  setInterval(pollStatus, 3000);
  setInterval(loadModels, 15000);
}

init();
