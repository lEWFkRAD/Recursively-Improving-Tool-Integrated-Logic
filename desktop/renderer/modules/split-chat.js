/* Modesty Desktop — Identical Twin Split Chat (Click & Drag + Right-Click Pane Menu)
 * - Both left & right chats share the exact same canvas, .chat-column, .empty-state,
 *   floating .composer-dock/.composer-card, and message actions
 * - Drag any sidebar thread onto left or right half; drag the vernier seam to resize
 * - Right-click either pane (when split is open) to Close that pane (promoting the other),
 *   Swap panes, Start a new chat in that pane, or Reset 50/50
 */
(function () {
  'use strict';

  window.StudioModules = window.StudioModules || {};

  const RATIO_KEY = 'modesty_split_chat_ratio_v1';
  const DRAG_MIME = 'application/x-modesty-session';

  const MOUSE_SVG = `<svg class="mouse-mascot" viewBox="0 0 256 256" width="48" height="48" fill="none" aria-hidden="true">
    <path class="mouse-crown" d="M 98 70 L 94 46 L 114 58 L 128 34 L 142 58 L 162 46 L 158 70 Z" stroke-width="5" stroke-linejoin="round"/>
    <path class="mouse-head" d="M 103 104 A 32 32 0 1 0 69 144 C 70 184 98 214 128 214 C 158 214 186 184 187 144 A 32 32 0 1 0 153 104 Q 128 97 103 104 Z" stroke-width="10.5" stroke-linecap="round" stroke-linejoin="round"/>
    <rect class="mouse-eye" x="101" y="140" width="9" height="16" rx="4.5"/>
    <rect class="mouse-eye" x="146" y="140" width="9" height="16" rx="4.5"/>
    <path class="mouse-nose" d="M 121 170 L 135 170 L 128 180 Z" stroke-width="4" stroke-linejoin="round"/>
  </svg>`;

  function init(host) {
    const esc = (s) => host.escHtml(String(s ?? ''));

    const state = {
      open: false,
      sessionId: null,
      title: 'New chat',
      lastUserPrompt: '',
      busy: false,
      abort: null,
      ratio: Math.max(26, Math.min(74, Number(localStorage.getItem(RATIO_KEY) || 50) || 50)),
    };

    let dividerEl = null;
    let paneEl = null;
    let primaryBadgeEl = null;
    let dropOverlayEl = null;
    let ctxMenuEl = null;
    let draggingSession = false;

    function getStage() { return document.getElementById('chat-stage'); }
    function getPrimaryPane() { return document.getElementById('chat-pane'); }

    function shortModel(m) {
      const s = String(m || 'inkling2-mini');
      return s.includes('/') ? s.split('/').pop() : s;
    }

    function effortLabel(lvl) {
      return ({ off: 'Off', low: 'Low', medium: 'Med', high: 'High', max: 'Max' })[lvl] || String(lvl || 'High');
    }

    function syncSecondaryComposerMeta(meta) {
      const mEl = document.getElementById('split-model-label');
      const eEl = document.getElementById('split-effort-label');
      const empM = document.getElementById('split-empty-model');
      const m = shortModel(meta?.active_model || host.getModel?.());
      if (mEl) mEl.textContent = m;
      if (empM) empM.textContent = m;
      if (eEl) eEl.textContent = effortLabel(meta?.thinking_level || host.getThinkingLevel?.());
    }

    function syncSplitEmptyLayout() {
      if (!paneEl) return;
      const col = document.getElementById('split-chat-messages');
      const empty = document.getElementById('split-empty-state');
      const hasMsgs = Boolean(col?.querySelector('.msg-row'));
      paneEl.classList.toggle('is-empty', !hasMsgs);
      if (empty) empty.classList.toggle('hidden', hasMsgs);
    }

    function applySplitRatio() {
      const primary = getPrimaryPane();
      if (!primary || !paneEl) return;
      if (state.open) {
        primary.style.flex = `0 0 calc(${state.ratio}% - 5px)`;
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

    function populateSessionSelect(sel, activeId, fallbackTitle) {
      if (!sel) return;
      const list = host.getSessions?.() || [];
      sel.innerHTML = '';
      if (!list.length) {
        const opt = document.createElement('option');
        opt.value = '';
        opt.textContent = fallbackTitle || 'New chat';
        sel.appendChild(opt);
        return;
      }
      for (const s of list) {
        const opt = document.createElement('option');
        opt.value = s.id;
        const t = (s.title || '').trim();
        opt.textContent = (!t || t === 'New session') ? 'New chat' : t;
        if (s.id === activeId) opt.selected = true;
        sel.appendChild(opt);
      }
      if (activeId && sel.value !== activeId) {
        const opt = document.createElement('option');
        opt.value = activeId;
        opt.textContent = fallbackTitle || 'New chat';
        opt.selected = true;
        sel.prepend(opt);
      }
    }

    function refreshPaneBadges() {
      const leftTitle = document.getElementById('header-title')?.textContent?.trim() || 'New chat';
      populateSessionSelect(document.getElementById('primary-session-select'), host.getSessionId?.(), leftTitle);
      populateSessionSelect(document.getElementById('split-session-select'), state.sessionId, state.title);
    }

    function hideCtxMenu() {
      ctxMenuEl?.classList.add('hidden');
    }

    function openCtxMenu(side, x, y) {
      if (!state.open) return;
      if (!ctxMenuEl) {
        ctxMenuEl = document.createElement('div');
        ctxMenuEl.id = 'split-pane-ctx-menu';
        ctxMenuEl.className = 'split-ctx-menu hidden';
        ctxMenuEl.setAttribute('role', 'menu');
        document.body.appendChild(ctxMenuEl);
        document.addEventListener('click', () => hideCtxMenu());
        document.addEventListener('keydown', (e) => { if (e.key === 'Escape') hideCtxMenu(); });
      }

      const sideLabel = side === 'left' ? 'left chat' : 'right chat';
      ctxMenuEl.innerHTML = `
        <button type="button" class="split-ctx-item danger" data-ctx="close" role="menuitem">
          <span>Close ${esc(sideLabel)}</span>
          <span class="split-ctx-hint">Keep other</span>
        </button>
        <div class="split-ctx-sep"></div>
        <button type="button" class="split-ctx-item" data-ctx="new" role="menuitem">
          <span>New chat here</span>
        </button>
        <button type="button" class="split-ctx-item" data-ctx="swap" role="menuitem">
          <span>Swap left &amp; right</span>
        </button>
        <button type="button" class="split-ctx-item" data-ctx="reset" role="menuitem">
          <span>Reset split 50 / 50</span>
        </button>
      `;

      ctxMenuEl.querySelector('[data-ctx="close"]').onclick = () => {
        hideCtxMenu();
        closePane(side);
      };
      ctxMenuEl.querySelector('[data-ctx="new"]').onclick = () => {
        hideCtxMenu();
        if (side === 'left') host.createNewChat?.();
        else createSplitSession();
      };
      ctxMenuEl.querySelector('[data-ctx="swap"]').onclick = () => {
        hideCtxMenu();
        swapPanes();
      };
      ctxMenuEl.querySelector('[data-ctx="reset"]').onclick = () => {
        hideCtxMenu();
        state.ratio = 50;
        try { localStorage.setItem(RATIO_KEY, '50'); } catch {}
        applySplitRatio();
      };

      ctxMenuEl.classList.remove('hidden');
      const mw = ctxMenuEl.offsetWidth || 210;
      const mh = ctxMenuEl.offsetHeight || 160;
      const left = Math.min(window.innerWidth - mw - 12, Math.max(8, x));
      const top = Math.min(window.innerHeight - mh - 12, Math.max(8, y));
      ctxMenuEl.style.left = `${left}px`;
      ctxMenuEl.style.top = `${top}px`;
    }

    async function closePane(side) {
      if (!state.open) return;
      if (side === 'left') {
        // Promote right pane cleanly into primary left view, then close split
        const keepId = state.sessionId;
        const keepTitle = state.title || 'Chat';
        close();
        if (keepId) {
          await host.selectSession(keepId, keepTitle);
        } else {
          await host.createNewChat?.();
        }
      } else {
        close();
      }
    }

    function wirePaneContextMenu(el, side) {
      el.addEventListener('contextmenu', (e) => {
        if (!state.open) return;
        // Preserve native copy/paste menu inside text inputs or when text is actively selected
        if (e.target.closest('textarea, input, select')) return;
        const selText = window.getSelection?.()?.toString?.() || '';
        if (selText.trim().length > 0) return;
        e.preventDefault();
        openCtxMenu(side, e.clientX, e.clientY);
      });
    }

    function ensureElements() {
      const stage = getStage();
      const primary = getPrimaryPane();
      if (!stage || !primary) return false;

      if (!primaryBadgeEl) {
        primaryBadgeEl = document.createElement('div');
        primaryBadgeEl.id = 'primary-pane-pill';
        primaryBadgeEl.className = 'split-pane-float-pill';
        primaryBadgeEl.innerHTML = `
          <select class="pane-pill-select" id="primary-session-select" aria-label="Switch thread in left pane"></select>
          <button type="button" class="pane-pill-act" id="primary-new-btn" title="New chat in left pane">+</button>
          <button type="button" class="pane-pill-close" id="primary-pane-close" title="Close left chat (or right-click anywhere in pane)">×</button>
        `;
        primary.insertBefore(primaryBadgeEl, primary.firstChild);
        const primarySel = primaryBadgeEl.querySelector('#primary-session-select');
        primarySel?.addEventListener('change', () => {
          const opt = primarySel.selectedOptions[0];
          if (primarySel.value) host.selectSession?.(primarySel.value, opt?.textContent || 'New chat');
        });
        primaryBadgeEl.querySelector('#primary-new-btn')?.addEventListener('click', (e) => {
          e.stopPropagation();
          host.createNewChat?.();
        });
        primaryBadgeEl.querySelector('#primary-pane-close')?.addEventListener('click', (e) => {
          e.stopPropagation();
          closePane('left');
        });
        wirePaneContextMenu(primary, 'left');
      }

      if (!dividerEl) {
        dividerEl = document.createElement('div');
        dividerEl.id = 'split-chat-divider';
        dividerEl.className = 'split-chat-divider hidden';
        dividerEl.title = 'Drag to resize panes · Double-click for 50/50';
        dividerEl.setAttribute('role', 'separator');
        dividerEl.setAttribute('aria-orientation', 'vertical');
        dividerEl.innerHTML = `
          <div class="split-seam-line"></div>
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
        // Exact visual twin of #chat-pane (same .chat-pane, .chat-scroll, .chat-column, .empty-state, .composer-dock, .composer-card!)
        paneEl = document.createElement('div');
        paneEl.id = 'split-chat-pane';
        paneEl.className = 'chat-pane split-chat-pane is-empty hidden';
        paneEl.setAttribute('aria-label', 'Secondary chat pane');
        paneEl.innerHTML = `
          <div class="split-pane-float-pill">
            <select class="pane-pill-select" id="split-session-select" aria-label="Switch thread in right pane"></select>
            <button type="button" class="pane-pill-act" id="split-new-btn" title="New chat in right pane">+</button>
            <button type="button" class="pane-pill-close" id="split-chat-close" title="Close right chat (or right-click anywhere in pane)">×</button>
          </div>
          <div class="chat-scroll" id="split-chat-scroll">
            <div class="chat-column" id="split-chat-messages">
              <div class="empty-state" id="split-empty-state">
                <div class="empty-emblem">${MOUSE_SVG}</div>
                <h1 class="empty-heading">What shall we build?</h1>
                <div class="synth-horizon" aria-hidden="true"><span class="horizon-core">◈</span></div>
                <p class="empty-sub">
                  Running <strong id="split-empty-model">inkling2-mini</strong> · drag any thread here or start typing.
                </p>
              </div>
            </div>
          </div>
          <div class="composer-dock">
            <div class="composer-card">
              <div class="composer-hairline" aria-hidden="true"></div>
              <textarea id="split-msg" rows="1" placeholder="Ask Modesty anything…"></textarea>
              <div class="composer-bar">
                <div class="composer-left">
                  <button type="button" class="composer-effort-pill split-meta-chip" id="split-model-chip" title="Uses active model (click to switch)">
                    <span class="pill-spark">✦</span>
                    <span id="split-model-label">inkling2-mini</span>
                  </button>
                  <button type="button" class="composer-effort-pill split-meta-chip" id="split-effort-chip" title="Click to cycle thinking effort">
                    <span class="effort-prefix">Thinking:</span>
                    <span id="split-effort-label">High</span>
                    <span class="effort-caret" aria-hidden="true">▾</span>
                  </button>
                </div>
                <div class="composer-right">
                  <button type="button" class="send-btn" id="split-send" title="Send (Enter)" aria-label="Send message">
                    <svg id="split-send-ico" viewBox="0 0 16 16" width="15" height="15"><path d="M8 13V3.5M4 7.2L8 3.2l4 4" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/></svg>
                    <svg id="split-stop-ico" class="hidden" viewBox="0 0 16 16" width="13" height="13"><rect x="3.5" y="3.5" width="9" height="9" rx="1.8" fill="currentColor"/></svg>
                  </button>
                </div>
              </div>
            </div>
            <div class="composer-foot">Enter to send · Right-click pane to close or swap</div>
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

        wirePaneContextMenu(paneEl, 'right');

        const sel = paneEl.querySelector('#split-session-select');
        sel?.addEventListener('change', () => {
          const opt = sel.selectedOptions[0];
          if (sel.value) loadSession(sel.value, opt?.textContent || 'New chat');
        });
        paneEl.querySelector('#split-new-btn')?.addEventListener('click', createSplitSession);
        paneEl.querySelector('#split-chat-close')?.addEventListener('click', () => closePane('right'));

        paneEl.querySelector('#split-model-chip')?.addEventListener('click', () => {
          document.getElementById('nocturne-model-trigger')?.click();
        });
        paneEl.querySelector('#split-effort-chip')?.addEventListener('click', () => {
          host.cycleThinkingEffort?.();
          syncSecondaryComposerMeta();
        });

        const ta = paneEl.querySelector('#split-msg');
        ta?.addEventListener('input', () => {
          ta.style.height = 'auto';
          ta.style.height = Math.min(ta.scrollHeight, 180) + 'px';
        });
        ta?.addEventListener('keydown', (e) => {
          if (e.key === 'Enter' && !e.shiftKey) {
            e.preventDefault();
            send();
          } else if (e.key === 'ArrowUp' && !ta.value.trim() && state.lastUserPrompt) {
            e.preventDefault();
            ta.value = state.lastUserPrompt;
            ta.dispatchEvent(new Event('input', { bubbles: true }));
            ta.setSelectionRange(ta.value.length, ta.value.length);
          }
        });
        paneEl.querySelector('#split-send')?.addEventListener('click', send);
        const splitSc = paneEl.querySelector('#split-chat-scroll');
        const splitCol = paneEl.querySelector('#split-chat-messages');
        splitSc?.addEventListener('scroll', () => {
          const dist = splitSc.scrollHeight - splitSc.scrollTop - splitSc.clientHeight;
          if (dist <= 36) splitPinnedToBottom = true;
          else if (splitSc.scrollTop < lastSplitScrollTop - 4) splitPinnedToBottom = false;
          lastSplitScrollTop = splitSc.scrollTop;
        }, { passive: true });
        splitSc?.addEventListener('wheel', (e) => {
          if (e.deltaY < 0) splitPinnedToBottom = false;
        }, { passive: true });
        if (typeof ResizeObserver !== 'undefined' && splitCol) {
          new ResizeObserver(() => {
            if (splitPinnedToBottom) scrollSplitBottom(false);
          }).observe(splitCol);
        }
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

      syncSecondaryComposerMeta();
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
        dropOverlayEl.querySelector('[data-drop-side="left"]')?.classList.toggle('active', isLeft);
        dropOverlayEl.querySelector('[data-drop-side="right"]')?.classList.toggle('active', !isLeft);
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
          open(payload.id, payload.title || 'New chat');
        }
      });

      window.addEventListener('dragend', () => {
        dragDepth = 0;
        draggingSession = false;
        dropOverlayEl?.classList.add('hidden');
      });
    }

    let splitPinnedToBottom = true;
    let lastSplitScrollTop = 0;

    function scrollSplitBottom(force = false) {
      const sc = document.getElementById('split-chat-scroll');
      if (!sc) return;
      if (force || splitPinnedToBottom) {
        splitPinnedToBottom = true;
        sc.scrollTop = sc.scrollHeight;
        lastSplitScrollTop = sc.scrollTop;
      }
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
        const txt = document.createElement('div');
        txt.textContent = content || '';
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
        copyBtn.onclick = () => {
          navigator.clipboard?.writeText(content);
          copyBtn.textContent = 'Copied';
          setTimeout(() => { copyBtn.textContent = 'Copy'; }, 1200);
        };
        const editBtn = document.createElement('button');
        editBtn.type = 'button';
        editBtn.className = 'fb-btn';
        editBtn.textContent = 'Edit';
        editBtn.onclick = () => {
          const ta = document.getElementById('split-msg');
          if (!ta) return;
          ta.value = content;
          ta.dispatchEvent(new Event('input', { bubbles: true }));
          ta.focus();
        };
        actions.appendChild(copyBtn);
        actions.appendChild(editBtn);
        row.appendChild(actions);
      }

      col.appendChild(row);
      syncSplitEmptyLayout();
      scrollSplitBottom(role === 'user');
      return row;
    }

    function resetSplitView() {
      const col = document.getElementById('split-chat-messages');
      const empty = document.getElementById('split-empty-state');
      if (!col) return;
      col.innerHTML = '';
      if (empty) {
        empty.classList.remove('hidden');
        col.appendChild(empty);
      }
      state.lastUserPrompt = '';
      syncSplitEmptyLayout();
    }

    async function loadSession(id, title) {
      state.sessionId = id;
      state.title = title || 'New chat';
      refreshPaneBadges();
      syncSecondaryComposerMeta();

      const col = document.getElementById('split-chat-messages');
      const empty = document.getElementById('split-empty-state');
      if (!col) return;
      col.innerHTML = '';
      if (empty) {
        empty.classList.add('hidden');
        col.appendChild(empty);
      }

      let msgs = [];
      try {
        const r = await host.apiFetch(`/api/sessions/${encodeURIComponent(id)}/messages`);
        if (r.ok) {
          const parsed = await r.json().catch(() => []);
          if (Array.isArray(parsed)) msgs = parsed;
        }
      } catch {}
      if (state.sessionId !== id) return;

      let count = 0;
      state.lastUserPrompt = '';
      for (const m of msgs) {
        if (m.role === 'system' || m.role === 'tool') continue;
        let text = '';
        if (typeof m.content === 'string') text = m.content;
        else if (Array.isArray(m.content)) {
          text = m.content.map((p) => (typeof p === 'string' ? p : (p?.text || ''))).filter(Boolean).join('\n');
        }
        const reasoning = (m.reasoning_content || '').trim();
        if (m.role === 'assistant' && !text.trim() && !reasoning) continue;
        if (m.role === 'user' && text.trim()) state.lastUserPrompt = text.trim();
        appendSplitMessage(m.role === 'user' ? 'user' : 'assistant', text, reasoning);
        count++;
      }
      if (count === 0) {
        resetSplitView();
      } else {
        syncSplitEmptyLayout();
        scrollSplitBottom(true);
      }
    }

    async function createSplitSession() {
      try {
        const r = await host.apiFetch('/api/sessions', { method: 'POST' });
        if (r.ok) {
          const d = await r.json();
          state.sessionId = d.id;
          state.title = 'New chat';
          resetSplitView();
          await host.refreshSessions?.();
          refreshPaneBadges();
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
        return (found?.title || '').trim() || 'New chat';
      };
      if (rightId) await host.selectSession(rightId, titleOf(rightId));
      if (leftId) await loadSession(leftId, titleOf(leftId));
      refreshPaneBadges();
    }

    function renderSplitApprovalCard(ap) {
      const col = document.getElementById('split-chat-messages');
      if (!col || !ap) return;
      const card = document.createElement('div');
      card.className = 'approval-card';
      const h = document.createElement('h4');
      h.textContent = `Approval required · ${(ap.risk || 'medium').toUpperCase()} · ${ap.request?.kind || 'effect'}`;
      const pre = document.createElement('pre');
      pre.textContent = ap.summary || JSON.stringify(ap.request, null, 2);
      const actions = document.createElement('div');
      actions.className = 'approval-actions';

      const ok = document.createElement('button');
      ok.type = 'button';
      ok.className = 'btn-approve';
      ok.textContent = 'Approve';
      const no = document.createElement('button');
      no.type = 'button';
      no.className = 'btn-deny';
      no.textContent = 'Deny';

      const decide = async (approve) => {
        ok.disabled = true;
        no.disabled = true;
        actions.textContent = approve ? 'Executing & continuing…' : 'Denied — notifying model…';
        state.abort = new AbortController();
        setSplitStreamingUi(true);
        try {
          const r = await host.apiFetch(`/api/approvals/${encodeURIComponent(ap.id)}/decide-stream`, {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ approve }),
            signal: state.abort.signal,
          });
          await consumeSplitSse(r, (tool, outcome) => {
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
          state.abort = null;
          setSplitStreamingUi(false);
          host.pollStatus?.();
          host.refreshSessions?.();
          refreshPaneBadges();
        }
      };

      ok.onclick = () => decide(true);
      no.onclick = () => decide(false);
      actions.appendChild(ok);
      actions.appendChild(no);
      card.appendChild(h);
      card.appendChild(pre);
      card.appendChild(actions);
      col.appendChild(card);
      scrollSplitBottom(true);
    }

    async function consumeSplitSse(res, onToolExecuted) {
      if (!res.ok || !res.body) throw new Error(`HTTP ${res.status}`);

      const row = appendSplitMessage('assistant', '', '');
      const bub = row?.querySelector('.bubble');
      const rp = document.createElement('div');
      rp.className = 'reasoning-panel thinking';
      rp.innerHTML = `<button type="button" class="reasoning-head"><span class="reason-pulse"></span><span class="reason-label">Thinking…</span><span class="reason-chev">▸</span></button><div class="reasoning-body"></div>`;
      const rpHead = rp.querySelector('.reasoning-head');
      const rpLabel = rp.querySelector('.reason-label');
      const rpBody = rp.querySelector('.reasoning-body');
      rpHead.onclick = () => rp.classList.toggle('open');
      row?.insertBefore(rp, bub);

      const startedAt = performance.now();
      let rawMd = '';
      let rawReason = '';
      let hopCount = 0;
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
            if (kind === 'reasoning_delta' && ev.text) {
              rawReason += ev.text;
              rpBody.textContent += ev.text;
            } else if (kind === 'content_delta' && ev.text) {
              rp.classList.remove('thinking');
              rawMd += ev.text;
              schedulePaint();
            } else if (kind === 'tir_hop') {
              hopCount += 1;
              rpLabel.textContent = `Working · ${hopCount} step${hopCount === 1 ? '' : 's'}…`;
            } else if (kind === 'tool_executed' && ev.outcome) {
              if (onToolExecuted) {
                onToolExecuted(ev.tool, ev.outcome);
              }
            } else if (kind === 'tool_call_pending' && ev.approval) {
              rp.classList.remove('thinking');
              rpLabel.textContent = `Waiting for approval (${ev.approval.request?.kind || 'effect'})`;
              renderSplitApprovalCard(ev.approval);
              host.pollStatus?.();
            } else if (kind === 'ask_user') {
              rp.classList.remove('thinking');
              rpLabel.textContent = 'Waiting for your clarification…';
              const splitCol = document.getElementById('split-chat-messages');
              window.StudioModules?.HarnessErgonomics?.handleAskUser?.(ev, splitCol);
              scrollSplitBottom(true);
            } else if (kind === 'file_attached') {
              const fp = String(ev.path || '');
              if (fp && row) {
                let bar = row.querySelector('.file-attach-bar');
                if (!bar) {
                  bar = document.createElement('div');
                  bar.className = 'file-attach-bar';
                  row.insertBefore(bar, bub);
                }
                const chip = document.createElement('a');
                chip.className = 'tir-chip ok';
                chip.href = `${host.getApi?.() || ''}/api/file?path=${encodeURIComponent(fp)}`;
                chip.target = '_blank';
                chip.rel = 'noopener';
                chip.textContent = '📎 ' + (ev.label || ev.name || fp.split('/').pop() || 'file');
                chip.title = fp;
                bar.appendChild(chip);
                scrollSplitBottom(false);
              }
              if (/\.(html?|svg)$/i.test(fp)) {
                const ext = /\.svg$/i.test(fp) ? 'svg' : 'html';
                host.apiFetch(`/api/file?path=${encodeURIComponent(fp)}`)
                  .then((r) => (r.ok ? r.text() : ''))
                  .then((h) => {
                    if (!h || !h.trim()) return;
                    const slot = document.createElement('div');
                    slot.className = 'inline-attached-artifact';
                    slot.innerHTML = host.renderMarkdown('```' + ext + '\n' + h + '\n```', false);
                    row?.appendChild(slot);
                    scrollSplitBottom(false);
                  }).catch(() => {});
              }
            } else if (kind === 'error') {
              rawMd += `\n\n> **Error:** ${ev.message || 'unknown'}`;
              paint(false);
            } else if (kind === 'done') {
              if (ev.trace?.session_id) state.sessionId = ev.trace.session_id;
              const sec = ((performance.now() - startedAt) / 1000).toFixed(1);
              if (!rawReason.trim() && hopCount === 0) {
                rp.remove();
              } else {
                rp.classList.remove('thinking');
                rpLabel.textContent = `Thought for ${sec}s${hopCount ? ` · ${hopCount} steps` : ''}`;
              }
              if (raf) { cancelAnimationFrame(raf); raf = null; }
              paint(false);

              const foot = document.createElement('div');
              foot.className = 'msg-footer';
              const meta = document.createElement('span');
              meta.className = 'meta-txt';
              meta.textContent = `${Number(ev.trace?.decode_tok_s || 0).toFixed(0)} tok/s · ${sec}s`;
              foot.appendChild(meta);
              if (rawMd.trim()) {
                const cp = document.createElement('button');
                cp.type = 'button';
                cp.className = 'fb-btn';
                cp.textContent = 'Copy';
                cp.onclick = () => {
                  navigator.clipboard?.writeText(rawMd);
                  cp.textContent = 'Copied';
                  setTimeout(() => { cp.textContent = 'Copy'; }, 1200);
                };
                foot.appendChild(cp);
              }
              row?.appendChild(foot);
            }
          }
          buf = buf.slice(start);
        }
      } catch (err) {
        if (err.name !== 'AbortError') {
          rp.remove();
          rawMd += `\n\n> **Error:** ${err.message}`;
          paint(false);
        } else {
          rp.classList.remove('thinking');
          rpLabel.textContent = 'Stopped';
        }
      } finally {
        if (raf) { cancelAnimationFrame(raf); raf = null; }
        if (!rawReason.trim() && hopCount === 0 && rp.parentNode && !rp.classList.contains('thinking') && rpLabel.textContent === 'Thinking…') {
          rp.remove();
        }
      }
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
      state.lastUserPrompt = text;

      if (!state.sessionId) {
        await createSplitSession();
      }
      appendSplitMessage('user', text, '');

      state.abort = new AbortController();
      setSplitStreamingUi(true);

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
        await consumeSplitSse(res);
      } catch (err) {
        if (err.name !== 'AbortError') {
          appendSplitMessage('assistant', `> **Error:** ${err.message}`, '');
        }
      } finally {
        state.abort = null;
        setSplitStreamingUi(false);
        host.refreshSessions?.();
        refreshPaneBadges();
      }
    }

    async function open(sessionId, title) {
      if (!ensureElements()) return;
      if (host.isSplitOpen?.()) host.closeSplitCanvas?.();
      host.switchView?.('chat');

      state.open = true;
      getStage()?.classList.add('split-chat-open');
      dividerEl.classList.remove('hidden');
      paneEl.classList.remove('hidden');
      applySplitRatio();
      syncSecondaryComposerMeta();
      refreshPaneBadges();

      if (sessionId) {
        await loadSession(sessionId, title);
      } else if (!state.sessionId) {
        const list = host.getSessions?.() || [];
        const activeId = host.getSessionId?.();
        const other = list.find((s) => s.id !== activeId);
        if (other) {
          await loadSession(other.id, (other.title || '').trim() || 'New chat');
        } else {
          await createSplitSession();
        }
      }
      document.getElementById('split-msg')?.focus();
    }

    function close() {
      if (!state.open) return;
      hideCtxMenu();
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

    function onSessionDeleted(id) {
      if (!id || state.sessionId !== id) return;
      state.abort?.abort();
      state.sessionId = null;
      state.title = 'New chat';
      resetSplitView();
      refreshPaneBadges();
    }

    ensureElements();
    host.on?.('session:changed', () => {
      refreshPaneBadges();
      syncSecondaryComposerMeta();
    });
    host.on?.('model:changed', (meta) => {
      syncSecondaryComposerMeta(meta);
    });
    host.on?.('models:updated', (meta) => {
      syncSecondaryComposerMeta(meta);
    });
    document.getElementById('composer-model-select')?.addEventListener('change', () => {
      setTimeout(syncSecondaryComposerMeta, 30);
    });
    document.getElementById('composer-effort-popover')?.addEventListener('click', () => {
      setTimeout(syncSecondaryComposerMeta, 30);
    });
    document.addEventListener('keydown', (e) => {
      if ((e.ctrlKey || e.metaKey) && !e.shiftKey && e.key.toLowerCase() === 't') {
        setTimeout(syncSecondaryComposerMeta, 60);
      }
    });

    return {
      open,
      close,
      closePane,
      toggle,
      onSessionDeleted,
      isOpen: () => state.open,
      isStreaming: () => Boolean(state.busy && state.abort),
      abort: () => { if (state.busy && state.abort) state.abort.abort(); },
      attachDragToSessionItem,
      refreshSessions: () => {
        refreshPaneBadges();
        syncSecondaryComposerMeta();
      },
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
    closePane(side) { return this._api?.closePane?.(side); },
    toggle() { this._api?.toggle?.(); },
    onSessionDeleted(id) { this._api?.onSessionDeleted?.(id); },
    isOpen() { return Boolean(this._api?.isOpen?.()); },
    isStreaming() { return Boolean(this._api?.isStreaming?.()); },
    abort() { this._api?.abort?.(); },
    attachDragToSessionItem(el, id, label) { this._api?.attachDragToSessionItem?.(el, id, label); },
    refreshSessions() { this._api?.refreshSessions?.(); },
  };
})();
