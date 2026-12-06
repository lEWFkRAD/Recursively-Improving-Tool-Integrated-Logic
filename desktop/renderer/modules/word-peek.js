/* Modesty Desktop — Word Peek Module (Zero-Build, XSS-Safe)
 * - Select any text in chat messages, previews, or Document Reader and click "Peek"
 *   (or press Alt+P) to open an inline reader popover without polluting the main chat.
 * - Uses Modesty's stateless zero-tool POST /api/oneshot endpoint for Explore & follow-ups.
 * - Persists personal glossary notes locally in localStorage ("Use as my note").
 */
(() => {
  'use strict';

  const STORAGE_KEY = 'modesty.wordPeek.glossary.v1';
  const MAX_SELECTION_CHARS = 1800;

  let apiBase = 'http://127.0.0.1:8790';
  let apiToken = '';
  let pillEl = null;
  let panelEl = null;
  let activeSelection = '';
  let activeContext = '';
  let history = [];
  let busy = false;

  async function resolveApiConfig() {
    try {
      if (window.modestyDesktop && typeof window.modestyDesktop.getConfig === 'function') {
        const cfg = await window.modestyDesktop.getConfig();
        if (cfg?.apiBase) apiBase = String(cfg.apiBase).replace(/\/+$/, '');
        if (cfg?.apiToken) apiToken = String(cfg.apiToken);
      }
    } catch {}
  }

  function loadGlossary() {
    try {
      const raw = window.localStorage.getItem(STORAGE_KEY);
      const parsed = raw ? JSON.parse(raw) : [];
      return Array.isArray(parsed) ? parsed : [];
    } catch {
      return [];
    }
  }

  function saveGlossary(items) {
    try {
      window.localStorage.setItem(STORAGE_KEY, JSON.stringify(items.slice(0, 200)));
    } catch {}
  }

  function injectStyles() {
    if (document.getElementById('modesty-word-peek-styles')) return;
    const style = document.createElement('style');
    style.id = 'modesty-word-peek-styles';
    style.textContent = `
      .wp-pill {
        position: fixed; z-index: 9500;
        background: var(--accent, #5b8def); color: #fff;
        border: 0; border-radius: 999px; padding: 4px 11px;
        font-size: 11.5px; font-weight: 600; cursor: pointer;
        box-shadow: 0 6px 18px rgba(0,0,0,0.35);
      }
      .wp-pill.hidden { display: none; }
      .wp-panel {
        position: fixed; right: 20px; bottom: 20px; z-index: 9550;
        width: min(440px, 92vw); max-height: 76vh;
        background: var(--bg-panel, #181a22); color: var(--text, #eef0f6);
        border: 1px solid var(--border, rgba(255,255,255,0.14));
        border-radius: 13px; display: flex; flex-direction: column; overflow: hidden;
        box-shadow: 0 20px 56px rgba(0,0,0,0.52);
      }
      .wp-panel.hidden { display: none; }
      .wp-head {
        display: flex; align-items: center; gap: 8px; padding: 10px 14px;
        border-bottom: 1px solid var(--border, rgba(255,255,255,0.1));
      }
      .wp-title { font-size: 13px; font-weight: 650; }
      .wp-spacer { flex: 1; }
      .wp-btn {
        border: 1px solid var(--border, rgba(255,255,255,0.14));
        background: var(--bg-elev, rgba(255,255,255,0.06));
        color: var(--text, #eef0f6); border-radius: 6px;
        padding: 4px 9px; font-size: 11.5px; cursor: pointer;
      }
      .wp-btn.primary { background: var(--accent, #5b8def); color: #fff; border-color: transparent; }
      .wp-quote {
        margin: 10px 14px 6px; padding: 8px 10px; border-left: 3px solid var(--accent, #5b8def);
        background: rgba(255,255,255,0.04); border-radius: 6px;
        font-size: 12px; color: var(--text-muted, #b4bacb);
        max-height: 92px; overflow-y: auto; white-space: pre-wrap;
      }
      .wp-thread {
        flex: 1; overflow-y: auto; padding: 8px 14px; display: flex; flex-direction: column; gap: 8px;
      }
      .wp-msg {
        padding: 8px 10px; border-radius: 8px; font-size: 12.5px; line-height: 1.5;
        white-space: pre-wrap; overflow-wrap: anywhere;
      }
      .wp-msg.user { background: rgba(91, 141, 239, 0.16); align-self: flex-end; max-width: 92%; }
      .wp-msg.assistant { background: rgba(255,255,255,0.05); border: 1px solid rgba(255,255,255,0.08); }
      .wp-msg.note { background: rgba(56, 178, 124, 0.14); border: 1px solid rgba(56, 178, 124, 0.32); }
      .wp-foot {
        padding: 10px 14px; border-top: 1px solid var(--border, rgba(255,255,255,0.1));
        display: flex; flex-direction: column; gap: 8px;
      }
      .wp-row { display: flex; gap: 6px; align-items: center; }
      .wp-input {
        flex: 1; background: var(--bg-elev, rgba(255,255,255,0.06));
        color: var(--text, #eef0f6); border: 1px solid var(--border, rgba(255,255,255,0.14));
        border-radius: 7px; padding: 6px 9px; font-size: 12px;
      }
    `;
    document.head.appendChild(style);
  }

  function ensureUi() {
    if (!pillEl) {
      injectStyles();
      pillEl = document.createElement('button');
      pillEl.type = 'button';
      pillEl.className = 'wp-pill hidden';
      pillEl.textContent = 'Peek';
      pillEl.title = 'Word Peek (Alt+P)';
      pillEl.addEventListener('mousedown', (e) => e.preventDefault());
      pillEl.addEventListener('click', () => {
        hidePill();
        openPanel(activeSelection, activeContext);
      });
      document.body.append(pillEl);
    }
    if (!panelEl) {
      panelEl = document.createElement('div');
      panelEl.className = 'wp-panel hidden';
      panelEl.setAttribute('role', 'dialog');
      panelEl.setAttribute('aria-label', 'Word Peek');

      const head = document.createElement('div');
      head.className = 'wp-head';
      const title = document.createElement('span');
      title.className = 'wp-title';
      title.textContent = 'Word Peek';
      const sp = document.createElement('span');
      sp.className = 'wp-spacer';
      const glossBtn = document.createElement('button');
      glossBtn.type = 'button';
      glossBtn.className = 'wp-btn';
      glossBtn.textContent = 'Notes';
      glossBtn.addEventListener('click', showGlossary);
      const closeBtn = document.createElement('button');
      closeBtn.type = 'button';
      closeBtn.className = 'wp-btn';
      closeBtn.textContent = 'Close';
      closeBtn.addEventListener('click', () => panelEl.classList.add('hidden'));
      head.append(title, sp, glossBtn, closeBtn);

      const quote = document.createElement('div');
      quote.className = 'wp-quote';
      quote.id = 'wp-quote';

      const thread = document.createElement('div');
      thread.className = 'wp-thread';
      thread.id = 'wp-thread';

      const foot = document.createElement('div');
      foot.className = 'wp-foot';
      const row1 = document.createElement('div');
      row1.className = 'wp-row';
      const input = document.createElement('input');
      input.type = 'text';
      input.className = 'wp-input';
      input.id = 'wp-input';
      input.placeholder = 'Ask about this passage or enter a note...';
      input.addEventListener('keydown', (e) => {
        if (e.key === 'Enter' && !e.shiftKey) {
          e.preventDefault();
          askQuestion(input.value);
        }
      });
      const askBtn = document.createElement('button');
      askBtn.type = 'button';
      askBtn.className = 'wp-btn primary';
      askBtn.textContent = 'Ask';
      askBtn.addEventListener('click', () => askQuestion(input.value));
      row1.append(input, askBtn);

      const row2 = document.createElement('div');
      row2.className = 'wp-row';
      const exploreBtn = document.createElement('button');
      exploreBtn.type = 'button';
      exploreBtn.className = 'wp-btn';
      exploreBtn.textContent = 'Explore';
      exploreBtn.addEventListener('click', () =>
        askQuestion('Explain this selected term or passage clearly and concisely in context.')
      );
      const saveNoteBtn = document.createElement('button');
      saveNoteBtn.type = 'button';
      saveNoteBtn.className = 'wp-btn';
      saveNoteBtn.textContent = 'Use as my note';
      saveNoteBtn.addEventListener('click', saveCurrentNote);
      const copyBtn = document.createElement('button');
      copyBtn.type = 'button';
      copyBtn.className = 'wp-btn';
      copyBtn.textContent = 'Copy last';
      copyBtn.addEventListener('click', () => {
        const last = [...history].reverse().find((m) => m.role === 'assistant');
        if (last) navigator.clipboard?.writeText(last.content);
      });
      row2.append(exploreBtn, saveNoteBtn, copyBtn);

      foot.append(row1, row2);
      panelEl.append(head, quote, thread, foot);
      document.body.append(panelEl);
    }
  }

  function hidePill() {
    if (pillEl) pillEl.classList.add('hidden');
  }

  function renderThread() {
    const thread = document.getElementById('wp-thread');
    if (!thread) return;
    thread.textContent = '';
    if (!history.length) {
      const hint = document.createElement('div');
      hint.className = 'wp-msg assistant';
      hint.textContent = 'Click Explore for an instant explanation, ask a follow-up question, or save your own note.';
      thread.append(hint);
      return;
    }
    for (const item of history) {
      const div = document.createElement('div');
      div.className = `wp-msg ${item.role}`;
      div.textContent = item.content;
      thread.append(div);
    }
    thread.scrollTop = thread.scrollHeight;
  }

  function openPanel(selectionText, contextText) {
    ensureUi();
    const trimmed = String(selectionText || '').trim().slice(0, MAX_SELECTION_CHARS);
    if (!trimmed) return;
    if (trimmed !== activeSelection) {
      activeSelection = trimmed;
      activeContext = String(contextText || '').trim().slice(0, 2400);
      history = [];
    }
    const q = document.getElementById('wp-quote');
    if (q) q.textContent = activeSelection;
    renderThread();
    panelEl.classList.remove('hidden');
    document.getElementById('wp-input')?.focus();
  }

  function saveCurrentNote() {
    const input = document.getElementById('wp-input');
    const custom = input?.value?.trim() || '';
    const lastAssistant = [...history].reverse().find((m) => m.role === 'assistant')?.content || '';
    const noteText = custom || lastAssistant;
    if (!noteText || !activeSelection) return;
    const items = loadGlossary();
    items.unshift({
      term: activeSelection.slice(0, 140),
      note: noteText,
      savedAt: new Date().toLocaleString(),
    });
    saveGlossary(items);
    if (input && custom) input.value = '';
    history.push({ role: 'note', content: `Saved note: ${noteText}` });
    renderThread();
  }

  function showGlossary() {
    ensureUi();
    const items = loadGlossary();
    const thread = document.getElementById('wp-thread');
    if (!thread) return;
    thread.textContent = '';
    if (!items.length) {
      const div = document.createElement('div');
      div.className = 'wp-msg assistant';
      div.textContent = 'No saved Word Peek notes yet.';
      thread.append(div);
      return;
    }
    for (const g of items.slice(0, 30)) {
      const div = document.createElement('div');
      div.className = 'wp-msg note';
      div.textContent = `[${g.term}]\n${g.note}\n(${g.savedAt || ''})`;
      thread.append(div);
    }
  }

  async function askQuestion(rawQ) {
    const q = String(rawQ || '').trim();
    if (!q || busy || !activeSelection) return;
    const input = document.getElementById('wp-input');
    if (input) input.value = '';
    busy = true;
    history.push({ role: 'user', content: q });
    history.push({ role: 'assistant', content: 'Thinking...' });
    renderThread();

    try {
      const headers = { 'Content-Type': 'application/json' };
      if (apiToken) headers['Authorization'] = `Bearer ${apiToken}`;
      const prior = history
        .slice(0, -2)
        .filter((m) => m.role === 'user' || m.role === 'assistant')
        .slice(-8);
      const prompt = `Selected passage:\n"""\n${activeSelection}\n"""\n${
        activeContext && activeContext !== activeSelection
          ? `\nSurrounding context:\n"""\n${activeContext}\n"""\n`
          : ''
      }\nQuestion: ${q}`;
      const res = await fetch(`${apiBase}/api/oneshot`, {
        method: 'POST',
        headers,
        body: JSON.stringify({
          prompt,
          history: prior,
          max_tokens: 900,
        }),
      });
      const data = await res.json().catch(() => ({}));
      if (!res.ok) throw new Error(data.error || `HTTP ${res.status}`);
      history[history.length - 1] = {
        role: 'assistant',
        content: String(data.reply || '(empty reply)'),
      };
    } catch (err) {
      history[history.length - 1] = {
        role: 'assistant',
        content: `Word Peek error: ${err.message || err}`,
      };
    } finally {
      busy = false;
      renderThread();
    }
  }

  function captureSelection() {
    const sel = window.getSelection();
    if (!sel || sel.isCollapsed) return null;
    const text = sel.toString().trim();
    if (text.length < 2 || text.length > MAX_SELECTION_CHARS) return null;
    const anchorEl =
      sel.anchorNode?.nodeType === 1 ? sel.anchorNode : sel.anchorNode?.parentElement;
    if (!anchorEl) return null;
    if (anchorEl.closest('input, textarea, .wp-panel')) return null;
    const block = anchorEl.closest('p, li, td, th, pre, blockquote, .msg-body, .dr-pre') || anchorEl;
    const rect = sel.getRangeAt(0).getBoundingClientRect();
    return {
      text,
      context: (block.textContent || '').trim().slice(0, 2400),
      rect,
    };
  }

  async function init() {
    await resolveApiConfig();
    ensureUi();
    document.addEventListener('mouseup', () => {
      window.setTimeout(() => {
        const cap = captureSelection();
        if (!cap || (cap.rect.width === 0 && cap.rect.height === 0)) {
          hidePill();
          return;
        }
        activeSelection = cap.text;
        activeContext = cap.context;
        const left = Math.min(window.innerWidth - 76, Math.max(8, cap.rect.right + 6));
        const top = Math.max(8, cap.rect.top - 30);
        pillEl.style.left = `${left}px`;
        pillEl.style.top = `${top}px`;
        pillEl.classList.remove('hidden');
      }, 20);
    });
    document.addEventListener('keydown', (e) => {
      if (e.altKey && e.key.toLowerCase() === 'p') {
        const cap = captureSelection();
        if (cap) {
          e.preventDefault();
          hidePill();
          openPanel(cap.text, cap.context);
        }
      } else if (e.key === 'Escape' && panelEl && !panelEl.classList.contains('hidden')) {
        panelEl.classList.add('hidden');
      }
    });
    window.ModestyWordPeek = { open: openPanel };
  }

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', init);
  } else {
    init();
  }
})();
