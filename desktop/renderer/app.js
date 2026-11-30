const $ = (s) => document.querySelector(s);
const $$ = (s) => Array.from(document.querySelectorAll(s));

let API = 'http://127.0.0.1:8790';
let HOME_DIR = '/home/jeffrey-watts';
let currentSession = null;
let busy = false;
let frameSeq = 0;

const VIEW_TITLES = {
  chat: 'Chat',
  gateways: 'Gateways',
  approvals: 'Approvals',
  rsi: 'RSI Loop',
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
  if (s.startsWith('~/')) return 'file://' + encodeURI(HOME_DIR + s.slice(1));
  if (s.startsWith('/')) return 'file://' + encodeURI(s);
  return s;
}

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
  setTimeout(send, 260);
})();
<` + `/script>`;

  const trimmed = String(htmlCode || '').trim();
  if (isSvg && !/^<!doctype|<html/i.test(trimmed)) {
    return `<!doctype html><html><head><meta charset="utf-8"><style>html,body{margin:0;padding:14px;background:#0d1117;color:#eceff4;display:flex;justify-content:center;align-items:center;font-family:Inter,system-ui,sans-serif;}svg{max-width:100%;height:auto;}</style></head><body>${trimmed}${resizeScript}</body></html>`;
  }
  if (/^<!doctype|<html/i.test(trimmed)) {
    if (/<\/body>/i.test(trimmed)) {
      return trimmed.replace(/<\/body>/i, resizeScript + '</body>');
    }
    return trimmed + resizeScript;
  }
  return `<!doctype html><html><head><meta charset="utf-8"><style>html,body{margin:0;padding:16px;background:#0d1117;color:#eceff4;font-family:Inter,-apple-system,Segoe UI,sans-serif;line-height:1.55;}a{color:#7aa2f7;}table{border-collapse:collapse;width:100%;}th,td{border:1px solid rgba(255,255,255,.12);padding:6px 10px;text-align:left;}img,svg,canvas{max-width:100%;height:auto;}</style></head><body>${trimmed}${resizeScript}</body></html>`;
}

function renderHtmlCard(lang, code, streaming) {
  const id = 'html_' + (++frameSeq) + '_' + Math.random().toString(36).slice(2, 6);
  const label = lang.toLowerCase() === 'svg' ? 'SVG Preview' : 'HTML Preview';
  if (streaming) {
    return `<div class="html-card"><div class="html-head"><div class="html-head-left"><span class="html-pill">${label}</span><span class="html-streaming">streaming…</span></div></div><pre class="html-source-pre"><code>${escHtml(code)}</code></pre></div>`;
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
  // Stash comments & strings first so keywords inside them are untouched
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

  // Handle unclosed trailing fence while streaming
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
    const prose = parts[i] || '';
    html += renderProse(prose);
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

    // Horizontal rule
    if (/^(?:---+|\*\*\*+|___+)$/.test(trimmed)) {
      out += '<hr />';
      i++;
      continue;
    }

    // Headings H1-H4
    const hMatch = trimmed.match(/^(#{1,4})\s+(.*)$/);
    if (hMatch) {
      const lvl = hMatch[1].length;
      out += `<h${lvl}>${inlineMd(hMatch[2])}</h${lvl}>`;
      i++;
      continue;
    }

    // Markdown table block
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

    // Standalone image ![alt](src)
    const imgMatch = trimmed.match(/^!\[([^\]]*)\]\(([^)]+)\)$/);
    if (imgMatch) {
      const alt = imgMatch[1] || 'Image';
      const src = resolveAssetSrc(imgMatch[2]);
      out += `<figure class="inline-img-card"><img class="inline-img" src="${escAttr(src)}" alt="${escAttr(alt)}" data-fullsrc="${escAttr(src)}" data-caption="${escAttr(alt)}" loading="lazy" />${alt ? `<figcaption>${escHtml(alt)}</figcaption>` : ''}</figure>`;
      i++;
      continue;
    }

    // Multi-line blockquote
    if (/^>\s?/.test(trimmed)) {
      const bqLines = [];
      while (i < lines.length && /^>\s?/.test(lines[i].trim())) {
        bqLines.push(lines[i].trim().replace(/^>\s?/, ''));
        i++;
      }
      out += `<blockquote>${renderProse(bqLines.join('\n'))}</blockquote>`;
      continue;
    }

    // Unordered or ordered list (with nested sub-items & continuation lines)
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
          // Nested sub-list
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
        // Gather indented continuation lines belonging to this list item
        while (i < lines.length) {
          const nxt = lines[i].trimEnd();
          if (!nxt.trim()) break;
          if (/^\s*(?:[-*•]|\d+[.)])\s+/.test(nxt)) break;
          if (/^\s{2,}/.test(nxt)) {
            itemBody += ' ' + nxt.trim();
            i++;
          } else {
            break;
          }
        }
        // Task checklist support: [x] / [ ]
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

    // Standard multi-line paragraph (merges consecutive prose lines cleanly!)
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
  // 1. Stash inline code spans first so *, _, ~ inside code are never touched
  const codeSlots = [];
  e = e.replace(/`([^`\n]+)`/g, (_m, inner) => {
    const idx = codeSlots.length;
    codeSlots.push(`<code>${inner}</code>`);
    return `\u0000CODE${idx}\u0000`;
  });

  // 2. Inline markdown images ![alt](src)
  e = e.replace(/!\[([^\]]*)\]\(([^)]+)\)/g, (_m, alt, rawSrc) => {
    const src = resolveAssetSrc(rawSrc);
    return `<img class="inline-img inline-img-sm" src="${escAttr(src)}" alt="${escAttr(alt)}" data-fullsrc="${escAttr(src)}" data-caption="${escAttr(alt)}" loading="lazy" />`;
  });

  // 3. Markdown links [label](url)
  e = e.replace(/\[([^\]]+)\]\(([^)]+)\)/g, (_m, label, rawUrl) => {
    const cleanUrl = rawUrl.replace(/&amp;/g, '&');
    const isLocalHtml = /\.(html?|svg)$/i.test(cleanUrl) && !/^https?:\/\//i.test(cleanUrl);
    const previewBtn = isLocalHtml
      ? ` <button class="inline-preview-btn" data-preview-html="${escAttr(cleanUrl)}">Preview</button>`
      : '';
    return `<a class="md-link" href="#" data-open-path="${escAttr(cleanUrl)}">${label}</a>${previewBtn}`;
  });

  // 4. Bold-italic, bold, safe italic (won't corrupt math like 2 * 3 * 4), strikethrough
  e = e.replace(/\*\*\*([^\s*](?:[^*]*[^\s*])?)\*\*\*/g, '<strong><em>$1</em></strong>');
  e = e.replace(/\*\*([^\s*](?:[^*]*[^\s*])?)\*\*/g, '<strong>$1</strong>');
  e = e.replace(/(^|[\s([{"'])_([^\s_](?:[^_]*[^\s_])?)_(?=[\s)\]}.,!?;:'"]|$)/g, '$1<em>$2</em>');
  e = e.replace(/(^|[\s([{"'])\*([^\s*](?:[^*]*[^\s*])?)\*(?=[\s)\]}.,!?;:'"]|$)/g, '$1<em>$2</em>');
  e = e.replace(/~~([^~]+)~~/g, '<del>$1</del>');

  // 5. Restore stashed inline code spans
  return e.replace(/\u0000CODE(\d+)\u0000/g, (_m, i) => codeSlots[Number(i)]);
}

window.addEventListener('message', (ev) => {
  const d = ev.data;
  if (!d || !d.__modestyFrameId || !d.height) return;
  const iframe = document.getElementById('frame_' + d.__modestyFrameId);
  if (!iframe || iframe.dataset.expanded === '1') return;
  const h = Math.max(120, Math.min(760, Number(d.height) + 16));
  iframe.style.height = h + 'px';
});

function openLightbox(src, caption) {
  let lb = document.getElementById('modesty-lightbox');
  if (!lb) {
    lb = document.createElement('div');
    lb.id = 'modesty-lightbox';
    lb.className = 'lightbox';
    lb.innerHTML = `<div class="lightbox-inner"><img id="lb-img" alt="" /><div class="lightbox-bar"><span id="lb-cap"></span><div class="lightbox-btns"><button id="lb-open" class="ghost-btn">Open External</button><button id="lb-close" class="ghost-btn">Close</button></div></div></div>`;
    lb.addEventListener('click', (e) => {
      if (e.target === lb || e.target.id === 'lb-close') lb.classList.remove('open');
    });
    document.body.appendChild(lb);
  }
  const img = lb.querySelector('#lb-img');
  img.src = src;
  lb.querySelector('#lb-cap').textContent = caption || src;
  lb.querySelector('#lb-open').onclick = () => window.modestyDesktop?.openPath?.(src);
  lb.classList.add('open');
}

document.addEventListener('keydown', (e) => {
  if (e.key === 'Escape') {
    document.getElementById('modesty-lightbox')?.classList.remove('open');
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
      iframe.style.height = expanded ? '420px' : '82vh';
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

async function init() {
  if (window.modestyDesktop?.getConfig) {
    const cfg = await window.modestyDesktop.getConfig();
    if (cfg?.apiBase) API = cfg.apiBase;
    if (cfg?.homeDir) HOME_DIR = cfg.homeDir;
  }

  $$('.nav-item').forEach((b) => {
    b.onclick = () => switchView(b.dataset.view);
  });

  $$('.starter').forEach((b) => {
    b.onclick = () => {
      $('#msg').value = b.dataset.prompt;
      send();
    };
  });

  $('#new-session').onclick = async () => {
    const r = await fetch(`${API}/api/sessions`, { method: 'POST' });
    const d = await r.json();
    currentSession = d.id;
    resetChatView();
    switchView('chat');
    await refreshSessions();
  };

  const ta = $('#msg');
  ta.addEventListener('input', () => {
    ta.style.height = 'auto';
    ta.style.height = Math.min(ta.scrollHeight, 160) + 'px';
  });
  ta.addEventListener('keydown', (e) => {
    if (e.key === 'Enter' && !e.shiftKey) {
      e.preventDefault();
      send();
    }
  });
  $('#send').onclick = send;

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
  $('#set-open-reports').onclick = () => window.modestyDesktop?.openPath?.('~/modesty/reports');

  // Local appearance & reading preferences
  const savedFont = localStorage.getItem('modesty_font_size') || '15px';
  const savedWidth = localStorage.getItem('modesty_col_width') || '920px';
  const savedLiveTir = localStorage.getItem('modesty_live_tir') !== '0';
  const savedDefTrace = localStorage.getItem('modesty_default_trace') === '1';
  applyReadingPrefs(savedFont, savedWidth, savedLiveTir, savedDefTrace);

  $('#set-font-size').value = savedFont;
  $('#set-col-width').value = savedWidth;
  $('#set-live-tir').checked = savedLiveTir;
  $('#set-default-trace').checked = savedDefTrace;
  $('#show-thinking').checked = savedDefTrace;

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
  $$('[data-pick-theme]').forEach((card) => {
    card.onclick = () => {
      const t = card.dataset.pickTheme;
      applyTheme(t);
      localStorage.setItem('modesty_theme', t);
      if ($('#theme-select')) $('#theme-select').value = t;
    };
  });

  $('#auto-exec-btn').onclick = async () => {
    const next = !autoApproveEnabled;
    await setAutoApprove(next);
  };

  const themeSel = $('#theme-select');
  if (themeSel) {
    const rawTheme = localStorage.getItem('modesty_theme') || 'tactical';
    const savedTheme = ['tactical', 'fireside', 'matcha', 'twilight'].includes(rawTheme)
      ? rawTheme
      : 'tactical';
    applyTheme(savedTheme);
    themeSel.value = savedTheme;
    themeSel.onchange = () => {
      applyTheme(themeSel.value);
      localStorage.setItem('modesty_theme', themeSel.value);
    };
  }

  const sbToggle = $('#sidebar-toggle');
  const sidebar = $('#sidebar');
  if (sbToggle && sidebar) {
    if (localStorage.getItem('modesty_sidebar_collapsed') === '1') {
      sidebar.classList.add('collapsed');
    }
    sbToggle.onclick = () => {
      const collapsed = sidebar.classList.toggle('collapsed');
      localStorage.setItem('modesty_sidebar_collapsed', collapsed ? '1' : '0');
    };
  }

  let searchTimer = null;
  $('#session-search').addEventListener('input', () => {
    clearTimeout(searchTimer);
    searchTimer = setTimeout(() => refreshSessions(), 180);
  });

  $('#tg-save').onclick = () => saveTelegram(true);
  $('#tg-stop').onclick = () => saveTelegram(false);
  $('#dc-save').onclick = () => saveDiscord(true);
  $('#dc-stop').onclick = () => saveDiscord(false);
  $('#sms-save').onclick = saveSms;

  await Promise.all([pollStatus(), refreshSessions(), loadGateways(), loadRsi()]);
  setInterval(pollStatus, 3000);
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
  $('#header-title').textContent = VIEW_TITLES[name] || 'Modesty';
  if (name === 'gateways') loadGateways();
  if (name === 'approvals') loadApprovals();
  if (name === 'rsi') loadRsi();
  if (name === 'audit') loadAudit();
  if (name === 'plugins') loadPluginsAndVault();
  if (name === 'settings') loadSettings();
}

let pendingCount = 0;
let autoApproveEnabled = false;
let liveTirEnabled = true;
let defaultSystemPrompt = '';

function applyTheme(name) {
  const valid = ['tactical', 'fireside', 'matcha', 'twilight'];
  const t = valid.includes(name) ? name : 'tactical';
  document.body.dataset.theme = t;
  $$('[data-pick-theme]').forEach((c) => c.classList.toggle('active', c.dataset.pickTheme === t));
}

function applyReadingPrefs(fontSize, colWidth, liveTir, defaultTrace) {
  document.documentElement.style.setProperty('--chat-font-size', fontSize || '15px');
  document.documentElement.style.setProperty('--chat-max-width', colWidth || '920px');
  liveTirEnabled = liveTir !== false;
  if (defaultTrace) $('#show-thinking').checked = true;
}

function renderAutoExecBtn() {
  const btn = $('#auto-exec-btn');
  if (!btn) return;
  btn.classList.toggle('on', autoApproveEnabled);
  btn.textContent = autoApproveEnabled ? 'Auto: On' : 'Auto: Off';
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

function updateSysState() {
  const mode = pendingCount > 0 ? 'alert' : busy ? 'busy' : 'normal';
  document.body.dataset.sysState = mode;
  const cond = $('#condition-pill');
  if (mode === 'alert') {
    if (cond) cond.textContent = `Approval (${pendingCount})`;
  } else if (mode === 'busy') {
    if (cond) cond.textContent = 'Working…';
  } else {
    if (cond) cond.textContent = 'Ready';
  }
}

async function pollStatus() {
  try {
    const r = await fetch(`${API}/api/status`);
    const d = await r.json();
    const b = d.basalt || {};
    $('#conn-dot').classList.toggle('online', Boolean(b.reachable));
    $('#model-label').textContent = b.model || 'inkling2-mini';
    $('#temp-label').textContent = b.temp_c ? `${Math.round(b.temp_c)}°C` : '—°C';
    $('#ctx-label').textContent = b.ctx ? `${Math.round(b.ctx / 1024)}K` : '—';
    $('#plugins-chip').textContent = `${d.plugins || 0} MCP`;

    const used = Number(b.vram_used_mib || 0);
    const total = Number(b.vram_total_mib || 0);
    const pct = total > 0 ? Math.min(100, (used / total) * 100) : 0;
    $('#vram-label').textContent = total > 0
      ? `${(used / 1024).toFixed(1)} / ${(total / 1024).toFixed(1)} GiB`
      : 'OFFLINE';
    $('#vram-fill').style.width = `${pct.toFixed(1)}%`;

    const n = d.pending_approvals || 0;
    pendingCount = n;
    autoApproveEnabled = Boolean(d.auto_approve);
    renderAutoExecBtn();
    const badge = $('#approval-count');
    badge.textContent = n;
    badge.classList.toggle('hidden', n === 0);
    updateSysState();
  } catch {
    $('#conn-dot').classList.remove('online');
    $('#vram-label').textContent = 'OFFLINE';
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
      const item = document.createElement('div');
      item.className = 'session-item'
        + (s.id === currentSession ? ' active' : '')
        + (cnt === 0 ? ' empty-sess' : '');
      item.innerHTML = `<span class="session-title"></span><span class="session-cnt">${cnt}</span>`;
      const rawTitle = (s.title || '').trim();
      const label = (!rawTitle || rawTitle === 'New session')
        ? `LOG-${s.id.slice(0, 6).toUpperCase()}`
        : rawTitle;
      item.querySelector('.session-title').textContent = label;
      item.onclick = () => selectSession(s.id);
      el.appendChild(item);
    }
  } catch {}
}

async function selectSession(id) {
  currentSession = id;
  switchView('chat');
  await refreshSessions();
  const r = await fetch(`${API}/api/sessions/${id}/messages`);
  const msgs = await r.json();
  const chat = $('#chat');
  chat.innerHTML = '';
  for (const m of msgs) {
    if (m.role === 'system' || m.role === 'tool') continue;
    if (m.role === 'assistant' && !(m.content || '').trim()) continue;
    addMessage(m.role === 'user' ? 'user' : 'assistant', m.content || '');
  }
}

function addMessage(role, content) {
  const empty = $('#empty-state');
  if (empty) empty.classList.add('hidden');
  const chat = $('#chat');
  const row = document.createElement('div');
  row.className = `msg-row ${role}`;
  const tag = document.createElement('div');
  tag.className = 'msg-tag';
  tag.textContent = role === 'user' ? 'You' : 'Modesty';
  row.appendChild(tag);
  const bubble = document.createElement('div');
  bubble.className = 'bubble' + (role === 'assistant' ? ' md' : '');
  if (role === 'assistant') {
    if (!content) {
      bubble.classList.add('hidden');
    } else {
      bubble.innerHTML = renderMarkdown(content);
    }
  } else {
    bubble.textContent = content;
  }
  row.appendChild(bubble);
  chat.appendChild(row);
  scrollChat();
  return row;
}

function scrollChat() {
  const sc = $('#chat-scroll');
  sc.scrollTop = sc.scrollHeight;
}

function ensureTirTray(row) {
  let tray = row.querySelector('.tir-tray');
  if (!tray) {
    tray = document.createElement('div');
    tray.className = 'tir-tray';
    const btn = document.createElement('button');
    btn.className = 'tir-summary-btn';
    btn.onclick = () => tray.classList.toggle('open');
    const details = document.createElement('div');
    details.className = 'tir-details';
    tray.appendChild(btn);
    tray.appendChild(details);
    tray._hops = 0;
    tray._ms = 0;
    tray._rb = 0;
    row.insertBefore(tray, row.firstChild);
  }
  return tray;
}

function updateTraySummary(tray) {
  const btn = tray.querySelector('.tir-summary-btn');
  const rb = tray._rb ? ` · ${tray._rb} rollback` : '';
  btn.textContent = `⚡ ${tray._hops} TIR hop${tray._hops === 1 ? '' : 's'} (${tray._ms.toFixed(1)}ms)${rb} ▾`;
}

async function consumeSseStream(res, onToolExecuted) {
  let row = addMessage('assistant', '');
  let thinkingEl = null;
  let rawMarkdown = '';
  let hopCount = 0;
  let hopMs = 0;
  const ensureRow = () => {
    if (!row) row = addMessage('assistant', '');
    return row;
  };

  // Live in-flight activity / TIR background status bar (prevents "frozen" look)
  const liveBox = document.createElement('div');
  liveBox.className = 'live-activity' + (liveTirEnabled ? '' : ' hidden');
  liveBox.innerHTML = `<div class="live-head"><span class="live-pulse"></span><span class="live-status">Connecting to Basalt TIR…</span><span class="live-elapsed">0.0s</span></div><div class="live-feed"></div>`;
  row.insertBefore(liveBox, row.querySelector('.bubble'));
  const liveStatus = liveBox.querySelector('.live-status');
  const liveElapsed = liveBox.querySelector('.live-elapsed');
  const liveFeed = liveBox.querySelector('.live-feed');
  const startedAt = performance.now();
  const elapsedTimer = setInterval(() => {
    liveElapsed.textContent = ((performance.now() - startedAt) / 1000).toFixed(1) + 's';
  }, 100);
  const pushLiveLine = (text, cls = '') => {
    const line = document.createElement('div');
    line.className = 'live-line' + (cls ? ' ' + cls : '');
    line.textContent = text;
    liveFeed.appendChild(line);
    while (liveFeed.children.length > 5) liveFeed.removeChild(liveFeed.firstChild);
    liveFeed.scrollTop = liveFeed.scrollHeight;
    scrollChat();
  };
  let lastReasonPreview = '';
  // Batch streaming Markdown + DOM updates to <=25fps (~40ms) to prevent O(N^2) DOM churn at 350+ tok/s
  let renderDirty = false;
  let lastRenderTs = 0;
  let renderTimer = null;
  const flushMarkdown = (streaming) => {
    renderDirty = false;
    if (renderTimer) { clearTimeout(renderTimer); renderTimer = null; }
    if (!rawMarkdown) return;
    const bub = ensureRow().querySelector('.bubble');
    bub.classList.remove('hidden');
    bub.innerHTML = renderMarkdown(rawMarkdown, streaming);
    lastRenderTs = performance.now();
    scrollChat();
  };
  const scheduleMarkdownRender = () => {
    renderDirty = true;
    const since = performance.now() - lastRenderTs;
    if (since >= 40) {
      flushMarkdown(true);
    } else if (!renderTimer) {
      renderTimer = setTimeout(() => {
        if (renderDirty) flushMarkdown(true);
      }, 40 - since);
    }
  };

  const reader = res.body.getReader();
  const dec = new TextDecoder();
  let buf = '';

  try {
    while (true) {
      const { done, value } = await reader.read();
      if (done) break;
      buf += dec.decode(value, { stream: true });
      const frames = buf.split('\n\n');
      buf = frames.pop();

      for (const frame of frames) {
        const line = frame.split('\n').find((l) => l.startsWith('data:'));
        if (!line) continue;
        let ev;
        try { ev = JSON.parse(line.slice(5).trim()); } catch { continue; }
        const kind = ev.event || ev.type;

        if (kind === 'reasoning_delta') {
          const chunk = ev.text || '';
          if (chunk) {
            lastReasonPreview = (lastReasonPreview + chunk).slice(-140);
            const clean = lastReasonPreview.replace(/\s+/g, ' ').trim();
            if (clean) {
              liveStatus.textContent = hopCount > 0
                ? `⚡ Reasoning (${hopCount} TIR · ${hopMs.toFixed(1)}ms) — ${clean.slice(-72)}`
                : `◈ Reasoning — ${clean.slice(-80)}`;
            }
          }
          if ($('#show-thinking').checked) {
            const r = ensureRow();
            if (!thinkingEl) {
              thinkingEl = document.createElement('div');
              thinkingEl.className = 'thinking-box';
              r.insertBefore(thinkingEl, r.querySelector('.bubble'));
            }
            thinkingEl.textContent += chunk;
            thinkingEl.scrollTop = thinkingEl.scrollHeight;
          }
        } else if (kind === 'content_delta') {
          rawMarkdown += ev.text || '';
          liveStatus.textContent = hopCount > 0
            ? `✦ Streaming response (${hopCount} TIR · ${hopMs.toFixed(1)}ms)`
            : '✦ Streaming response…';
          scheduleMarkdownRender();
        } else if (kind === 'tool_call_progress') {
          const kb = (Number(ev.bytes || 0) / 1024).toFixed(1);
          liveStatus.textContent = `✎ Drafting ${ev.tool || 'tool'} (${kb} KB)…`;
        } else if (kind === 'tir_hop') {
          hopCount += 1;
          hopMs += Number(ev.latency_ms || 0);
          const tray = ensureTirTray(ensureRow());
          tray._hops += 1;
          tray._ms += Number(ev.latency_ms || 0);
          updateTraySummary(tray);
          const item = document.createElement('div');
          item.className = 'tir-line';
          item.innerHTML = `<span class="tir-ms">${Number(ev.latency_ms || 0).toFixed(1)}ms</span><span><strong>${escHtml(ev.tool || 'tir')}</strong> — ${escHtml(ev.summary || '')}</span>`;
          tray.querySelector('.tir-details').appendChild(item);

          const sumShort = String(ev.summary || '').replace(/\s+/g, ' ').slice(0, 96);
          liveStatus.textContent = `⚡ TIR ${ev.tool || 'kernel'} (${Number(ev.latency_ms || 0).toFixed(1)}ms) · ${hopCount} hop${hopCount === 1 ? '' : 's'}`;
          pushLiveLine(`⚡ [${Number(ev.latency_ms || 0).toFixed(1)}ms] ${ev.tool || 'tir'}: ${sumShort}`);
        } else if (kind === 'kv_rollback') {
          const tray = ensureTirTray(ensureRow());
          tray._rb += 1;
          updateTraySummary(tray);
          const item = document.createElement('div');
          item.className = 'tir-line tir-rb';
          item.textContent = `↩ KV rollback: reclaimed ${ev.tokens_reclaimed || 0} tok after ${ev.tool || 'error'}`;
          tray.querySelector('.tir-details').appendChild(item);
          pushLiveLine(`↩ KV rollback (-${ev.tokens_reclaimed || 0} tok after ${ev.tool || 'error'})`, 'warn');
        } else if (kind === 'kv_fold') {
          const tray = ensureTirTray(ensureRow());
          const item = document.createElement('div');
          item.className = 'tir-line';
          item.textContent = `⤓ KV fold: compressed ${ev.hops_compressed || 0} hops (-${ev.tokens_saved || 0} tok)`;
          tray.querySelector('.tir-details').appendChild(item);
          pushLiveLine(`⤓ KV fold (${ev.hops_compressed || 0} hops, -${ev.tokens_saved || 0} tok)`);
        } else if (kind === 'tool_executed' && ev.outcome) {
          pushLiveLine(`🔧 ${ev.tool} → ${ev.outcome.status}: ${String(ev.outcome.output || '').replace(/\s+/g, ' ').slice(0, 88)}`);
          if (onToolExecuted) {
            onToolExecuted(ev.tool, ev.outcome);
          } else {
            const tray = ensureTirTray(ensureRow());
            const item = document.createElement('div');
            item.className = 'tir-line';
            item.textContent = `🔧 ${ev.tool}: [${ev.outcome.status}] ${(ev.outcome.output || '').slice(0, 160)}`;
            tray.querySelector('.tir-details').appendChild(item);
          }
        } else if (kind === 'tool_call_pending' && ev.approval) {
          liveStatus.textContent = `⚠ Waiting for approval (${ev.approval.request?.kind || 'effect'})`;
          makeApprovalCard(ev.approval, $('#chat'));
          pollStatus();
        } else if (kind === 'error') {
          rawMarkdown += `\n\n> **Error:** ${ev.message || 'unknown'}`;
          const bub = ensureRow().querySelector('.bubble');
          bub.classList.remove('hidden');
          bub.innerHTML = renderMarkdown(rawMarkdown, false);
        } else if (kind === 'done' && ev.trace) {
          if (ev.trace.session_id) currentSession = ev.trace.session_id;
          liveBox.remove();
          if (row || rawMarkdown) {
            const r = ensureRow();
            if (rawMarkdown) {
              flushMarkdown(false);
            } else {
              r.querySelector('.bubble').classList.add('hidden');
            }
            const foot = document.createElement('div');
            foot.className = 'msg-footer';
            foot.innerHTML = `<span>${ev.trace.tir_hops?.length || 0} TIR · ${(ev.trace.decode_tok_s || 0).toFixed(0)} tok/s · ${((performance.now() - startedAt) / 1000).toFixed(1)}s</span>`;
            const up = document.createElement('button');
            up.className = 'fb-btn';
            up.textContent = '👍';
            const down = document.createElement('button');
            down.className = 'fb-btn';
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
            r.appendChild(foot);
          }
          await Promise.all([refreshSessions(), loadRsi(), pollStatus()]);
        }
      }
    }
  } finally {
    clearInterval(elapsedTimer);
    if (renderTimer) clearTimeout(renderTimer);
    if (renderDirty && rawMarkdown) flushMarkdown(false);
    if (liveBox.parentNode) liveBox.remove();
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
  okAuto.textContent = 'Approve + Auto';
  const no = document.createElement('button');
  no.className = 'btn-deny';
  no.textContent = 'Deny';

  const decide = async (approve, enableAuto = false) => {
    ok.disabled = true;
    okAuto.disabled = true;
    no.disabled = true;
    if (enableAuto) {
      await setAutoApprove(true);
    }
    actions.textContent = approve
      ? (enableAuto ? '⚡ Approved + Auto mode enabled — continuing…' : '⚡ Approved — executing & continuing…')
      : '✗ Denied — notifying model…';
    busy = true;
    $('#send').disabled = true;
    updateSysState();
    try {
      const r = await fetch(`${API}/api/approvals/${ap.id}/decide-stream`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ approve }),
      });
      await consumeSseStream(r, (tool, outcome) => {
        const preview = (outcome.output || outcome.status || '').trim();
        const clipped = preview.length > 260 ? preview.slice(0, 260) + '…' : preview;
        actions.textContent = (approve ? `✓ Approved (${tool}: ${outcome.status})` : `✗ Denied (${tool})`)
          + (clipped ? ` — ${clipped}` : '');
      });
    } catch (err) {
      actions.textContent = `⚠ Error continuing turn: ${err.message}`;
    } finally {
      busy = false;
      $('#send').disabled = false;
      updateSysState();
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
  if (busy) return;
  const input = $('#msg');
  const text = input.value.trim();
  if (!text) return;
  input.value = '';
  input.style.height = 'auto';

  // Local slash command: /preview <path-to-html-or-image>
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

  busy = true;
  $('#send').disabled = true;
  updateSysState();

  addMessage('user', text);
  try {
    const res = await fetch(`${API}/api/chat`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ session_id: currentSession, message: text }),
    });
    await consumeSseStream(res);
  } catch (err) {
    addMessage('assistant', `> **Connection error:** ${err.message}`);
  } finally {
    busy = false;
    $('#send').disabled = false;
    updateSysState();
    input.focus();
  }
}

/* Gateways */
async function loadGateways() {
  try {
    const r = await fetch(`${API}/api/gateways`);
    const g = await r.json();
    let active = 0;

    const tgPill = $('#tg-state');
    const tgMsg = $('#tg-msg');
    if (g.telegram?.last_error) {
      tgPill.textContent = 'ERROR';
      tgPill.className = 'state-pill';
      if (tgMsg && !tgMsg.textContent) tgMsg.textContent = g.telegram.last_error;
    } else if (g.telegram?.running) {
      tgPill.textContent = g.telegram.bot_username ? `LIVE (@${g.telegram.bot_username})` : 'LIVE';
      tgPill.className = 'state-pill live';
      active++;
    } else if (g.telegram?.configured) {
      tgPill.textContent = 'SAVED (PAUSED)';
      tgPill.className = 'state-pill';
    } else {
      tgPill.textContent = 'OFFLINE';
      tgPill.className = 'state-pill';
    }
    if (g.telegram?.allowed_chat_ids != null) $('#tg-chats').value = g.telegram.allowed_chat_ids;

    const dcPill = $('#dc-state');
    if (g.discord?.running) {
      dcPill.textContent = 'Live';
      dcPill.className = 'state-pill live';
      active++;
    } else if (g.discord?.configured) {
      dcPill.textContent = 'Saved (paused)';
      dcPill.className = 'state-pill';
    } else {
      dcPill.textContent = 'Not configured';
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
  msg.textContent = enable ? 'Validating token with Telegram…' : 'Disconnecting…';
  try {
    const r = await fetch(`${API}/api/gateways/telegram`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        bot_token: $('#tg-token').value,
        allowed_chat_ids: $('#tg-chats').value,
        enable,
      }),
    });
    const text = await r.text();
    let d;
    try { d = JSON.parse(text); } catch { d = { ok: false, error: text || `HTTP ${r.status}` }; }
    $('#tg-token').value = '';
    if (d.running) {
      msg.textContent = d.bot_username
        ? `Connected as @${d.bot_username}! Send /id to your bot if you want your chat_id.`
        : 'Connected!';
    } else if (!enable) {
      msg.textContent = 'Disconnected';
    } else {
      msg.textContent = `⚠ ${d.error || 'Could not connect Telegram bot'}`;
    }
  } catch (err) {
    msg.textContent = `⚠ Connection error: ${err.message}`;
  }
  loadGateways();
}

async function saveDiscord(enable) {
  const msg = $('#dc-msg');
  msg.textContent = 'Saving…';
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
  msg.textContent = d.running ? 'Connected!' : (enable ? 'Saved (add token + channel IDs)' : 'Disconnected');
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
        <div class="stat-card"><div class="k">In-Loop TIR Hops</div><div class="v">${sc.total_tir_hops || 0}</div><div class="s">OK ${sc.tir_ok_hops || 0} · Err ${sc.tir_err_hops || 0}</div></div>
        <div class="stat-card"><div class="k">Client Tools / Turn</div><div class="v">${Number(sc.mean_client_tools_per_turn || 0).toFixed(2)}</div><div class="s">Pre-TIR 9.9 · p90 ${sc.p90_client_tools_per_turn || 0} vs 21</div></div>
        <div class="stat-card"><div class="k">Median Decode</div><div class="v">${Number(sc.median_decode_tok_s || 0).toFixed(0)} tok/s</div><div class="s">Verified diffs: ${sc.verified_diffs_applied || 0}</div></div>
        <div class="stat-card"><div class="k">KV Rollbacks</div><div class="v">${sc.total_kv_rollbacks || 0}</div><div class="s">${sc.total_kv_tokens_reclaimed || 0} tok reclaimed</div></div>
        <div class="stat-card"><div class="k">KV Folds</div><div class="v">${sc.total_kv_folds || 0}</div><div class="s">${sc.total_kv_tokens_saved || 0} tok saved</div></div>
      </div>
      <div class="panel-card">
        <div class="card-sub">Top In-Loop TIR Tools</div>
        <div style="font-family:var(--mono);font-size:.86rem;">${escHtml(topTools)}</div>
      </div>
    `;
  } catch {}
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

async function exportRsi() {
  const out = $('#rsi-export-out');
  out.classList.remove('hidden');
  out.innerHTML = '<div class="card-sub">Exporting zero-PII traces…</div>';
  try {
    const r = await fetch(`${API}/api/rsi/export`, { method: 'POST' });
    const d = await r.json();
    out.innerHTML = `
      <div class="card-head"><h3>RSI DATASET EXPORTED (${d.exported_traces || 0} TRACES)</h3><span class="state-pill live">DRY-RUN READY</span></div>
      <div class="card-sub">Dataset: <code>${escHtml(d.dataset_path || '')}</code></div>
      <div class="code-wrap"><div class="code-head"><span>Surgical MoE RSI Trainer Command</span><button class="copy-btn" data-copy="rsi_cmd_code">Copy</button></div><pre><code id="rsi_cmd_code">${escHtml(d.dry_run_command || '')}</code></pre></div>
    `;
  } catch (err) {
    out.innerHTML = `<div class="card-sub">⚠ Export failed: ${escHtml(err.message)}</div>`;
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
        del.textContent = 'REVOKE';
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
        div.innerHTML = `<div class="audit-head"><span>${escHtml(m.name)}</span><span>${m.enabled ? 'ENABLED' : 'DISABLED'}</span></div><div class="muted">scopes: ${escHtml((m.secret_scopes || []).join(', ') || 'none')}</div>`;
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
    const text = await r.text();
    let d;
    try { d = JSON.parse(text); } catch { d = { ok: false, error: text }; }
    if (d.ok) {
      $('#sec-value').value = '';
      msg.textContent = `Sealed ${d.handle}`;
      loadPluginsAndVault();
      loadGateways();
    } else {
      msg.textContent = `⚠ ${d.error || text}`;
    }
  } catch (err) {
    msg.textContent = `⚠ ${err.message}`;
  }
}

/* Settings */
async function loadSettings() {
  try {
    const r = await fetch(`${API}/api/settings`);
    const d = await r.json();
    const cfg = d.config || {};
    const pol = cfg.policy || {};
    defaultSystemPrompt = d.default_system_prompt || '';

    $('#set-git-rev').textContent = `git ${d.git_rev || 'dev'}`;
    $('#set-cfg-path').textContent = `Config file: ${d.config_path || '~/.modesty/config.toml'}`;
    $('#set-base-url').value = cfg.base_url || '';
    $('#set-model').value = cfg.model || '';
    $('#set-tir-mode').value = cfg.tir_mode || 'kernel_merge';
    $('#set-cwd').value = cfg.cwd || '';
    $('#set-system-prompt').value = cfg.system_prompt || '';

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
        tir_mode: $('#set-tir-mode').value,
        cwd: $('#set-cwd').value,
        system_prompt: $('#set-system-prompt').value,
      }),
    });
    const d = await r.json();
    msg.textContent = d.restart_needed
      ? 'Saved to config.toml (restart modesty.service to apply endpoint/model changes)'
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

init();
