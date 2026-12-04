/* Modesty Desktop — Multi-Chat Split Panel View (Click & Drag + Live Dual Streaming)
 * - Drag any thread from the sidebar onto the chat stage to open side-by-side
 * - Drag the center divider handle to resize panes smoothly (26%–74%, dblclick = 50/50)
 * - Drag a thread onto either pane while split is open to load it into that pane
 * - Full independent SSE streaming, Markdown + inline HTML/SVG artifacts, swap, and new chat
 */
(function () {
  'use strict';

  window.StudioModules = window.StudioModules || {};

  const RATIO_KEY = 'modesty_split_chat_ratio_v1';
  const DRAG_MIME = 'application/x-modesty-session';

  function init(host) {
    const esc = (s) => host.escHtml(String(s ?? ''));

    const state = {
      open: false,
      sessionId: null,
      title: 'Split Chat',
      busy: false,
      abort: null,
      ratio: Math.max(26, Math.min(74, Number(localStorage.getItem(RATIO_KEY) || 50) || 50)),
    };

    let dividerEl = null;
    let paneEl = null;
    let dropOverlayEl = null;
    let draggingSession = false;

    function getStage() { return document.getElementById('chat-stage'); }
    function getPrimaryPane() { return document.getElementById('chat-pane'); }

    function applySplitRatio() {
      const primary = getPrimaryPane();
      if (!primary || !paneEl) return;
      if (state.open) {
        primary.style.flex = `0 0 calc(${state.ratio}% - 7px)`;
        paneEl.style.flex = '1 1 0';
        const pill = dividerEl?.querySelector('.split-ratio-pill');
        if (pill) {
          const left = Math.round(state.ratio);
          pill.textContent = `${left} · ${100 - left}`;
        }
      } else {
        primary.style.flex = '';
        paneEl.style.flex = '';
      }
    }

    function ensureElements() {
      const stage = getStage();
      const primary = getPrimaryPane();
      if (!stage || !primary) return false;

      if (!dividerEl) {
        dividerEl = document.createElement('div');
        dividerEl.id = 'split-chat-divider';
        dividerEl.className = 'split-chat-divider hidden';
        dividerEl.title = 'Drag to resize panes · Double-click for 50/50';
        dividerEl.setAttribute('role', 'separator');
        dividerEl.setAttribute('aria-orientation', 'vertical');
        dividerEl.innerHTML = `
          <div class="split-seam-line"></div>
          <div class="split-seam-glow"></div>
          <div class="split-seam-vernier" aria-hidden="true"></div>
          <div class="split-seam-jewel" aria-hidden="true">
            <span></span><span></span><span></span>
          </div>
          <div class="split-ratio-pill" aria-hidden="true">50 · 50</div>
        `;

        const updateSeamY = (clientY) => {
          const r = dividerEl.getBoundingClientRect();
          if (r.height > 0) {
            const pct = Math.max(4, Math.min(96, ((clientY - r.top) / r.height) * 100));
            dividerEl.style.setProperty('--seam-y', `${pct.toFixed(1)}%`);
          }
        };

        dividerEl.addEventListener('mousemove', (e) => updateSeamY(e.clientY));

        dividerEl.addEventListener('dblclick', () => {
          state.ratio = 50;
          try { localStorage.setItem(RATIO_KEY, '50'); } catch {}
          applySplitRatio();
        });

        dividerEl.addEventListener('mousedown', (e) => {
          e.preventDefault();
          const stageRect = stage.getBoundingClientRect();
          document.body.classList.add('is-resizing-split');
          dividerEl.classList.add('dragging');
          updateSeamY(e.clientY);

          const onMove = (mv) => {
            if (!stageRect.width) return;
            updateSeamY(mv.clientY);
            let pct = ((mv.clientX - stageRect.left) / stageRect.width) * 100;
            // Subtle magnetic detent at exact 50/50
            if (Math.abs(pct - 50) < 1.6) pct = 50;
            state.ratio = Math.max(26, Math.min(74, Math.round(pct * 10) / 10));
            applySplitRatio();
          };
          const onUp = () => {
            document.body.classList.remove('is-resizing-split');
            dividerEl.classList.remove('dragging');
            window.removeEventListener('mousemove', onMove);
            window.removeEventListener('mouseup', onUp);
            try { localStorage.setItem(RATIO_KEY, String(state.ratio)); } catch {}
          };
          window.addEventListener('mousemove', onMove);
          window.addEventListener('mouseup', onUp);
        });
      }

      if (!paneEl) {
        paneEl = document.createElement('section');
        paneEl.id = 'split-chat-pane';
        paneEl.className = 'split-chat-pane hidden';
        paneEl.setAttribute('aria-label', 'Secondary chat pane');
        paneEl.innerHTML = `
          <div class="split-chat-head">
            <div class="split-chat-head-left">
              <span class="split-pane-dot" aria-hidden="true"></span>
              <select class="split-session-select" id="split-session-select" aria-label="Choose thread for split pane"></select>
            </div>
            <div class="split-chat-head-right">
              <button type="button" class="icon-btn-xs" id="split-new-btn" title="New chat in this pane">+</button>
              <button type="button" class="icon-btn-xs" id="split-swap-btn" title="Swap left and right chats">⇄</button>
              <button type="button" class="icon-btn-xs" id="split-chat-close" title="Close split chat (Ctrl+Shift+D)">×</button>
            </div>
          </div>
          <div class="split-chat-scroll" id="split-chat-scroll">
            <div class="split-chat-column" id="split-chat-messages">
              <div class="split-chat-empty">
                <div class="split-empty-title">Split Chat</div>
                <p>Pick a thread above, start a new one, or drag any thread from the sidebar here.</p>
              </div>
            </div>
          </div>
          <div class="split-composer-dock">
            <div class="split-composer-card">
              <textarea id="split-msg" rows="1" placeholder="Message split chat… (Enter to send)"></textarea>
              <button type="button" class="send-btn split-send-btn" id="split-send" title="Send (Enter)" aria-label="Send message">
                <svg id="split-send-ico" viewBox="0 0 16 16" width="14" height="14"><path d="M8 13V3.5M4 7.2L8 3.2l4 4" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/></svg>
                <svg id="split-stop-ico" class="hidden" viewBox="0 0 16 16" width="12" height="12"><rect x="3.5" y="3.5" width="9" height="9" rx="1.8" fill="currentColor"/></svg>
              </button>
            </div>
          </div>
        `;

        const inspector = document.getElementById('split-inspector');
        if (inspector) {
          stage.insertBefore(dividerEl, inspector);
          stage.insertBefore(paneEl, inspector);
        } else {
          stage.appendChild(dividerEl);
          stage.appendChild(paneEl);
        }

        const sel = paneEl.querySelector('#split-session-select');
        sel?.addEventListener('change', () => {
          const opt = sel.selectedOptions[0];
          if (sel.value) loadSession(sel.value, opt?.textContent || 'Split Chat');
        });
        paneEl.querySelector('#split-new-btn')?.addEventListener('click', createSplitSession);
        paneEl.querySelector('#split-swap-btn')?.addEventListener('click', swapPanes);
        paneEl.querySelector('#split-chat-close')?.addEventListener('click', close);

        const ta = paneEl.querySelector('#split-msg');
        ta?.addEventListener('input', () => {
          ta.style.height = 'auto';
          ta.style.height = Math.min(ta.scrollHeight, 140) + 'px';
        });
        ta?.addEventListener('keydown', (e) => {
          if (e.key === 'Enter' && !e.shiftKey) {
            e.preventDefault();
            send();
          }
        });
        paneEl.querySelector('#split-send')?.addEventListener('click', send);
      }

      if (!dropOverlayEl) {
        dropOverlayEl = document.createElement('div');
        dropOverlayEl.id = 'split-drop-overlay';
        dropOverlayEl.className = 'split-drop-overlay hidden';
        dropOverlayEl.innerHTML = `
          <div class="split-drop-zone" data-drop-side="left">
            <span class="split-drop-ico">◧</span>
            <strong>Open in Left Chat</strong>
          </div>
          <div class="split-drop-zone" data-drop-side="right">
            <span class="split-drop-ico">◨</span>
            <strong>Open Side-by-Side</strong>
          </div>
        `;
        stage.appendChild(dropOverlayEl);
        wireDropOverlay(stage);
      }

      return true;
    }

    function wireDropOverlay(stage) {
      let dragDepth = 0;

      const isSessionDrag = (e) => {
        if (draggingSession) return true;
        const types = Array.from(e.dataTransfer?.types || []);
        return types.includes(DRAG_MIME);
      };

      const setActiveSide = (clientX) => {
        const rect = stage.getBoundingClientRect();
        const isLeft = (clientX - rect.left) < rect.width * 0.48;
        const leftZone = dropOverlayEl.querySelector('[data-drop-side="left"]');
        const rightZone = dropOverlayEl.querySelector('[data-drop-side="right"]');
        leftZone?.classList.toggle('active', isLeft);
        rightZone?.classList.toggle('active', !isLeft);
        return isLeft ? 'left' : 'right';
      };

      stage.addEventListener('dragenter', (e) => {
        if (!isSessionDrag(e)) return;
        e.preventDefault();
        dragDepth++;
        dropOverlayEl.classList.remove('hidden');
        setActiveSide(e.clientX);
      });

      stage.addEventListener('dragover', (e) => {
        if (!isSessionDrag(e)) return;
        e.preventDefault();
        if (e.dataTransfer) e.dataTransfer.dropEffect = 'move';
        dropOverlayEl.classList.remove('hidden');
        setActiveSide(e.clientX);
      });

      stage.addEventListener('dragleave', (e) => {
        if (!isSessionDrag(e)) return;
        dragDepth = Math.max(0, dragDepth - 1);
        if (dragDepth === 0) dropOverlayEl.classList.add('hidden');
      });

      stage.addEventListener('drop', (e) => {
        if (!isSessionDrag(e)) return;
        e.preventDefault();
        dragDepth = 0;
        draggingSession = false;
        dropOverlayEl.classList.add('hidden');
        let payload = null;
        try {
          payload = JSON.parse(e.dataTransfer.getData(DRAG_MIME) || '{}');
        } catch {}
        if (!payload || !payload.id) return;
        const side = setActiveSide(e.clientX);
        if (side === 'left') {
          host.selectSession(payload.id, payload.title || 'Chat');
        } else {
          open(payload.id, payload.title || 'Split Chat');
        }
      });

      window.addEventListener('dragend', () => {
        dragDepth = 0;
        draggingSession = false;
        dropOverlayEl?.classList.add('hidden');
      });
    }

    function refreshSessionDropdown() {
      const sel = document.getElementById('split-session-select');
      if (!sel) return;
      const list = host.getSessions?.() || [];
      sel.innerHTML = '';
      if (!list.length) {
        const opt = document.createElement('option');
        opt.value = '';
        opt.textContent = 'New split chat';
        sel.appendChild(opt);
        return;
      }
      for (const s of list) {
        const opt = document.createElement('option');
        opt.value = s.id;
        const t = (s.title || '').trim();
        opt.textContent = (!t || t === 'New session') ? 'New chat' : t;
        if (s.id === state.sessionId) opt.selected = true;
        sel.appendChild(opt);
      }
      if (state.sessionId && sel.value !== state.sessionId) {
        const opt = document.createElement('option');
        opt.value = state.sessionId;
        opt.textContent = state.title || 'Split Chat';
        opt.selected = true;
        sel.prepend(opt);
      }
    }

    function scrollSplitBottom(force = false) {
      const sc = document.getElementById('split-chat-scroll');
      if (!sc) return;
      const dist = sc.scrollHeight - sc.scrollTop - sc.clientHeight;
      if (force || dist < 140) sc.scrollTop = sc.scrollHeight;
    }

    function setSplitStreamingUi(isBusy) {
      state.busy = isBusy;
      document.getElementById('split-send-ico')?.classList.toggle('hidden', isBusy);
      document.getElementById('split-stop-ico')?.classList.toggle('hidden', !isBusy);
      const btn = document.getElementById('split-send');
      if (btn) {
        btn.classList.toggle('streaming', isBusy);
        btn.title = isBusy ? 'Stop streaming' : 'Send (Enter)';
      }
    }

    function appendSplitMessage(role, content, reasoningText) {
      const col = document.getElementById('split-chat-messages');
      if (!col) return null;
      col.querySelector('.split-chat-empty')?.remove();

      const row = document.createElement('div');
      row.className = `msg-row ${role}`;

      if (role === 'assistant' && reasoningText) {
        const rp = document.createElement('div');
        rp.className = 'reasoning-panel';
        const head = document.createElement('button');
        head.type = 'button';
        head.className = 'reasoning-head';
        head.innerHTML = '<span class="reason-pulse"></span><span class="reason-label">Reasoning</span><span class="reason-chev">▸</span>';
        const body = document.createElement('div');
        body.className = 'reasoning-body';
        body.textContent = reasoningText;
        head.onclick = () => rp.classList.toggle('open');
        rp.appendChild(head);
        rp.appendChild(body);
        row.appendChild(rp);
      }

      const bubble = document.createElement('div');
      bubble.className = 'bubble' + (role === 'assistant' ? ' md' : '');
      if (role === 'assistant') {
        if (!content) bubble.classList.add('hidden');
        else bubble.innerHTML = host.renderMarkdown(content, false);
      } else {
        bubble.textContent = content || '';
      }
      row.appendChild(bubble);
      col.appendChild(row);
      scrollSplitBottom(role === 'user');
      return row;
    }

    async function loadSession(id, title) {
      state.sessionId = id;
      state.title = title || 'Split Chat';
      refreshSessionDropdown();

      const col = document.getElementById('split-chat-messages');
      if (!col) return;
      col.innerHTML = '<div class="split-chat-empty"><p>Loading thread…</p></div>';

      let msgs = [];
      try {
        const r = await host.apiFetch(`/api/sessions/${encodeURIComponent(id)}/messages`);
        if (r.ok) {
          const parsed = await r.json().catch(() => []);
          if (Array.isArray(parsed)) msgs = parsed;
        }
      } catch {}
      if (state.sessionId !== id) return;

      col.innerHTML = '';
      let count = 0;
      for (const m of msgs) {
        if (m.role === 'system' || m.role === 'tool') continue;
        let text = '';
        if (typeof m.content === 'string') text = m.content;
        else if (Array.isArray(m.content)) {
          text = m.content.map((p) => (typeof p === 'string' ? p : (p?.text || ''))).filter(Boolean).join('\n');
        }
        const reasoning = (m.reasoning_content || '').trim();
        if (m.role === 'assistant' && !text.trim() && !reasoning) continue;
        appendSplitMessage(m.role === 'user' ? 'user' : 'assistant', text, reasoning);
        count++;
      }
      if (count === 0) {
        col.innerHTML = '<div class="split-chat-empty"><div class="split-empty-title">Empty Thread</div><p>Start typing below to chat in this pane.</p></div>';
      } else {
        scrollSplitBottom(true);
      }
    }

    async function createSplitSession() {
      try {
        const r = await host.apiFetch('/api/sessions', { method: 'POST' });
        if (r.ok) {
          const d = await r.json();
          await host.refreshSessions?.();
          await loadSession(d.id, 'New chat');
          document.getElementById('split-msg')?.focus();
        }
      } catch {}
    }

    async function swapPanes() {
      const leftId = host.getSessionId?.();
      const rightId = state.sessionId;
      if (!leftId && !rightId) return;
      const sessions = host.getSessions?.() || [];
      const titleOf = (id) => {
        const found = sessions.find((s) => s.id === id);
        return (found?.title || '').trim() || 'Chat';
      };
      if (rightId) await host.selectSession(rightId, titleOf(rightId));
      if (leftId) await loadSession(leftId, titleOf(leftId));
    }

    async function send() {
      if (state.busy) {
        state.abort?.abort();
        return;
      }
      const ta = document.getElementById('split-msg');
      const text = (ta?.value || '').trim();
      if (!text) return;
      ta.value = '';
      ta.style.height = 'auto';

      if (!state.sessionId) {
        await createSplitSession();
      }
      appendSplitMessage('user', text, '');

      const row = appendSplitMessage('assistant', '', '');
      const bub = row?.querySelector('.bubble');
      const statusLine = document.createElement('div');
      statusLine.className = 'split-live-status';
      statusLine.textContent = 'Thinking…';
      row?.insertBefore(statusLine, bub);

      state.abort = new AbortController();
      setSplitStreamingUi(true);

      let rawMd = '';
      let lastPaint = 0;
      let raf = null;

      const paint = (streaming) => {
        if (!bub || !rawMd) return;
        bub.classList.remove('hidden');
        bub.innerHTML = host.renderMarkdown(rawMd, streaming);
        scrollSplitBottom(false);
      };

      const schedulePaint = () => {
        if (raf) return;
        raf = requestAnimationFrame((ts) => {
          raf = null;
          if (ts - lastPaint < 40) {
            setTimeout(schedulePaint, 36);
            return;
          }
          lastPaint = ts;
          paint(true);
        });
      };

      try {
        const res = await host.apiFetch('/api/chat', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({
            session_id: state.sessionId,
            message: text,
            model: host.getModel?.(),
            thinking_level: host.getThinkingLevel?.(),
          }),
          signal: state.abort.signal,
        });
        if (!res.ok || !res.body) {
          throw new Error(`HTTP ${res.status}`);
        }
        const reader = res.body.getReader();
        const dec = new TextDecoder();
        let buf = '';
        while (true) {
          const { done, value } = await reader.read();
          if (done) break;
          buf += dec.decode(value, { stream: true }).replace(/\r\n/g, '\n');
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
            if (kind === 'content_delta' && ev.text) {
              statusLine.remove();
              rawMd += ev.text;
              schedulePaint();
            } else if (kind === 'tir_hop') {
              statusLine.textContent = `Working · ${ev.tool || 'step'}…`;
            } else if (kind === 'error') {
              rawMd += `\n\n> **Error:** ${ev.message || 'unknown'}`;
              paint(false);
            } else if (kind === 'done') {
              if (ev.trace?.session_id) state.sessionId = ev.trace.session_id;
              statusLine.remove();
              if (raf) { cancelAnimationFrame(raf); raf = null; }
              paint(false);
            }
          }
          buf = buf.slice(start);
        }
      } catch (err) {
        if (err.name !== 'AbortError') {
          statusLine.remove();
          rawMd += `\n\n> **Error:** ${err.message}`;
          paint(false);
        } else {
          statusLine.textContent = 'Stopped.';
        }
      } finally {
        if (raf) { cancelAnimationFrame(raf); raf = null; }
        state.abort = null;
        setSplitStreamingUi(false);
        host.refreshSessions?.();
        refreshSessionDropdown();
      }
    }

    async function open(sessionId, title) {
      if (!ensureElements()) return;
      // Close the Split Inspector if open so the two chats get full stage width
      if (host.isSplitOpen?.()) host.closeSplitCanvas?.();
      host.switchView?.('chat');

      state.open = true;
      getStage()?.classList.add('split-chat-open');
      dividerEl.classList.remove('hidden');
      paneEl.classList.remove('hidden');
      applySplitRatio();
      refreshSessionDropdown();

      if (sessionId) {
        await loadSession(sessionId, title);
      } else if (!state.sessionId) {
        const list = host.getSessions?.() || [];
        const activeId = host.getSessionId?.();
        const other = list.find((s) => s.id !== activeId);
        if (other) {
          await loadSession(other.id, (other.title || '').trim() || 'Split Chat');
        } else {
          await createSplitSession();
        }
      }
      document.getElementById('split-msg')?.focus();
    }

    function close() {
      if (!state.open) return;
      state.abort?.abort();
      state.open = false;
      getStage()?.classList.remove('split-chat-open');
      dividerEl?.classList.add('hidden');
      paneEl?.classList.add('hidden');
      applySplitRatio();
    }

    function toggle() {
      if (state.open) close();
      else open();
    }

    function attachDragToSessionItem(item, sessionId, label) {
      item.setAttribute('draggable', 'true');
      item.addEventListener('dragstart', (e) => {
        draggingSession = true;
        item.classList.add('dragging');
        if (e.dataTransfer) {
          e.dataTransfer.effectAllowed = 'move';
          e.dataTransfer.setData(DRAG_MIME, JSON.stringify({ id: sessionId, title: label }));
          e.dataTransfer.setData('text/plain', label);
        }
      });
      item.addEventListener('dragend', () => {
        draggingSession = false;
        item.classList.remove('dragging');
        dropOverlayEl?.classList.add('hidden');
      });
    }

    document.addEventListener('keydown', (e) => {
      if ((e.ctrlKey || e.metaKey) && e.shiftKey && e.key.toLowerCase() === 'd') {
        e.preventDefault();
        toggle();
      }
    });

    ensureElements();
    host.on?.('session:changed', () => refreshSessionDropdown());

    return {
      open,
      close,
      toggle,
      isOpen: () => state.open,
      attachDragToSessionItem,
      refreshSessions: refreshSessionDropdown,
    };
  }

  window.StudioModules.SplitChat = {
    _api: null,
    init(host) {
      this._api = init(host);
      return this._api;
    },
    open(id, title) { return this._api?.open?.(id, title); },
    close() { this._api?.close?.(); },
    toggle() { this._api?.toggle?.(); },
    isOpen() { return Boolean(this._api?.isOpen?.()); },
    attachDragToSessionItem(el, id, label) { this._api?.attachDragToSessionItem?.(el, id, label); },
    refreshSessions() { this._api?.refreshSessions?.(); },
  };
})();
