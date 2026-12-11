/* ==========================================================================
   Sovereign Studio — Universal Ctrl+K Omnibox (Threads · Scopes · Actions · @Steps)
   Zero-build classic script module (file:// & http:// compatible)
   ========================================================================== */
(function () {
  'use strict';

  window.StudioModules = window.StudioModules || {};

  function fuzzyScore(text, query) {
    const t = String(text || '').toLowerCase();
    const q = String(query || '').trim().toLowerCase();
    if (!q) return 1;
    if (t === q) return 1000;
    const idx = t.indexOf(q);
    if (idx === 0) return 500 - t.length * 0.01;
    if (idx > 0) return 300 - idx;
    // Subsequence fuzzy match
    let qi = 0;
    let score = 0;
    let streak = 0;
    for (let ti = 0; ti < t.length && qi < q.length; ti++) {
      if (t[ti] === q[qi]) {
        qi++;
        streak++;
        score += 10 + streak * 4;
      } else {
        streak = 0;
      }
    }
    return qi === q.length ? score : 0;
  }

  function createOmnibox() {
    let host = null;
    let isOpen = false;
    let selectedIdx = 0;
    let flatItems = [];
    let previousFocus = null;

    const $ = window.ModestyUtils.$;

    function buildActions() {
      const scopes = window.StudioModules.ScopeFrame?.getScopes?.() || [];
      const activeScope = host.getActiveScope()?.name || 'code';

      const scopeItems = scopes.map((sc) => ({
        group: 'Scopes',
        icon: sc.no_rsi_export ? '◈' : '◆',
        title: `Scope: ${sc.label}`,
        sub: sc.name === activeScope ? `Active · ${sc.badge}` : sc.badge,
        shortcut: sc.name === activeScope ? 'Active' : '',
        search: `scope ${sc.name} ${sc.label} ${sc.subtitle}`,
        run: () => window.StudioModules.ScopeFrame?.setActiveScope(sc.name),
      }));

      const actionItems = [
        {
          group: 'Actions',
          icon: '✓',
          title: 'Verify Audit Chain',
          sub: 'Run SHA-256 verification on the append-only audit log',
          shortcut: '',
          search: 'verify audit chain seal sha256 check recording',
          run: () => window.StudioModules.ScopeFrame?.verifyAudit(true),
        },
        {
          group: 'Actions',
          icon: '☼',
          title: 'Open Telemetry',
          sub: 'Performance metrics and trace exports',
          shortcut: '',
          search: 'open telemetry rsi metrics traces',
          run: () => host.switchView('rsi'),
        },
        {
          group: 'Actions',
          icon: '◈',
          title: 'Open Preview Pane',
          sub: 'Live preview, code & diffs side-by-side with chat',
          shortcut: 'Ctrl+Shift+W',
          search: 'open preview pane live diffs code build watch',
          run: () => window.StudioModules.BuildWatchPanel?.open?.('build'),
        },
        {
          group: 'Actions',
          icon: '◎',
          title: 'Open Subagent Fleet',
          sub: 'Track active subagents, watch live trace, steer or follow up',
          shortcut: 'Ctrl+Shift+U',
          search: 'open subagent fleet agents steer pause kill inspect workers',
          run: () => window.StudioModules.SubagentsPanel?.open?.(null, false),
        },
        {
          group: 'Actions',
          icon: '✦',
          title: 'Spawn Specialist Subagent',
          sub: 'Delegate a focused task directly to a concurrent researcher/coder/reviewer',
          shortcut: '',
          search: 'spawn delegate subagent specialist worker researcher coder reviewer',
          run: () => window.StudioModules.SubagentsPanel?.open?.(null, true),
        },
        {
          group: 'Actions',
          icon: '◉',
          title: 'Open Tailscale Sites',
          sub: 'Host, preview, supervise, and browse Tailscale HTTPS sites',
          shortcut: 'Ctrl+Shift+S',
          search: 'open tailscale sites web apps host serve funnel preview',
          run: () => window.StudioModules.SitesPanel?.open?.(),
        },
        {
          group: 'Actions',
          icon: '＋',
          title: 'Host New Tailscale Site',
          sub: 'Publish a static folder, HTML app, or local dev server over Tailscale',
          shortcut: '',
          search: 'host new tailscale site deploy static proxy funnel',
          run: () => window.StudioModules.SitesPanel?.open?.('static'),
        },
        ...(window.StudioModules.SitesPanel?.getSites?.() || []).map((s) => ({
          group: 'Tailscale Sites',
          icon: s.serving ? '●' : '○',
          title: s.name || s.id,
          sub: s.url || s.id,
          shortcut: s.exposure === 'funnel' ? 'Funnel' : (s.https_port ? `:${s.https_port}` : ''),
          search: `site tailscale ${s.id} ${s.name} ${s.description || ''} ${s.url || ''}`,
          run: () => window.StudioModules.SitesPanel?.openPreview?.(s),
        })),
        {
          group: 'Actions',
          icon: '≡',
          title: 'Open Durable Jobs',
          sub: 'Inspect long-running jobs, approve parked steps, pause or kill',
          shortcut: 'Ctrl+Shift+J',
          search: 'open durable long running jobs pause approve journal',
          run: () => window.StudioModules.JobsPanel?.open?.(),
        },
        {
          group: 'Actions',
          icon: '▥',
          title: 'Split Chat (Two Chats Side-by-Side)',
          sub: 'Open a second live chat pane; drag sidebar threads or resize the divider',
          shortcut: 'Ctrl+Shift+D',
          search: 'split chat two chats side by side dual panel drag',
          run: () => window.StudioModules.SplitChat?.toggle?.(),
        },
        {
          group: 'Actions',
          icon: '▤',
          title: 'Open Document Reader (AnyDoc / OCR)',
          sub: 'Scan PDFs, images, DOCX, XLSX, or CSV and insert extracted text into chat',
          shortcut: 'Ctrl+Shift+O',
          search: 'open document reader anydoc ocr pdf scan extract docx xlsx csv',
          run: () => window.StudioModules.DocumentReader?.open?.(),
        },
        {
          group: 'Actions',
          icon: '◫',
          title: 'Toggle Inspector',
          sub: 'Open or close the Inspector panel (Diff, Preview, Steps, Provenance)',
          shortcut: 'Ctrl+\\',
          search: 'toggle inspector split canvas diff preview',
          run: () => host.toggleSplitCanvas(),
        },
        {
          group: 'Actions',
          icon: '＋',
          title: 'New Chat',
          sub: 'Start a fresh conversation thread',
          shortcut: 'Ctrl+N',
          search: 'new chat session thread',
          run: () => host.createNewChat(),
        },
        {
          group: 'Navigate',
          icon: '🛡',
          title: 'Open Approvals',
          sub: 'Review pending file writes, commands, and self-rebuilds',
          shortcut: '',
          search: 'open approvals pending confirm',
          run: () => host.switchView('approvals'),
        },
        {
          group: 'Navigate',
          icon: '◎',
          title: 'Open Memory',
          sub: 'Edit SOUL.md, USER.md, MEMORY.md and Hindsight state',
          shortcut: '',
          search: 'open memory identity soul user hindsight',
          run: () => host.switchView('memory'),
        },
        {
          group: 'Navigate',
          icon: '⇄',
          title: 'Open Channels',
          sub: 'Connect Telegram, Discord, and Twilio SMS',
          shortcut: '',
          search: 'open channels gateways telegram discord sms bot',
          run: () => host.switchView('gateways'),
        },
        {
          group: 'Navigate',
          icon: '⚿',
          title: 'Open Keys & Plugins',
          sub: 'External model keys, encrypted secrets, and MCP plugins',
          shortcut: '',
          search: 'open keys plugins vault mcp secrets',
          run: () => host.switchView('plugins'),
        },
        {
          group: 'Navigate',
          icon: '☰',
          title: 'Open Activity Log',
          sub: 'Inspect append-only activity log records',
          shortcut: '',
          search: 'open activity audit log history',
          run: () => host.switchView('audit'),
        },
        {
          group: 'Navigate',
          icon: '⚙',
          title: 'Open Settings',
          sub: 'Themes, Basalt engine parameters, and safety policy',
          shortcut: '',
          search: 'open settings theme basalt model policy',
          run: () => host.switchView('settings'),
        },
      ];

      return [...scopeItems, ...actionItems];
    }

    function buildThreadItems() {
      const list = host.getSessions() || [];
      return list.map((s) => {
        const rawTitle = (s.title || '').trim();
        const label = (!rawTitle || rawTitle === 'New session') ? 'New chat' : rawTitle;
        return {
          group: 'Threads',
          icon: '💬',
          title: label,
          sub: `${s.message_count || 0} messages`,
          shortcut: '',
          search: `thread ${label}`,
          run: () => host.selectSession(s.id, label),
        };
      });
    }

    function computeResults(rawQuery) {
      const q = String(rawQuery || '').trim();
      let pool = [];
      let filterText = q;

      if (q.startsWith('>')) {
        filterText = q.slice(1).trim();
        pool = buildActions();
      } else {
        pool = [...buildActions(), ...buildThreadItems()];
      }

      if (!filterText) {
        return pool.slice(0, 24);
      }

      return pool
        .map((item) => ({
          item,
          score: Math.max(
            fuzzyScore(item.title, filterText) * 1.25,
            fuzzyScore(item.search || item.sub, filterText)
          ),
        }))
        .filter((x) => x.score > 0)
        .sort((a, b) => b.score - a.score)
        .slice(0, 24)
        .map((x) => x.item);
    }

    function renderList() {
      const listEl = $('#omnibox-list');
      if (!listEl) return;
      const esc = host.escHtml;
      const q = $('#omnibox-input')?.value || '';

      flatItems = computeResults(q);
      if (selectedIdx >= flatItems.length) selectedIdx = Math.max(0, flatItems.length - 1);

      if (!flatItems.length) {
        listEl.innerHTML = `<div class="omnibox-empty">No matching threads, scopes, actions, or steps for "${esc(q)}".</div>`;
        return;
      }

      let html = '';
      let lastGroup = '';
      flatItems.forEach((item, idx) => {
        if (item.group !== lastGroup) {
          lastGroup = item.group;
          html += `<div class="omnibox-group">${esc(lastGroup)}</div>`;
        }
        const active = idx === selectedIdx ? 'active' : '';
        html += `
          <button type="button" class="omnibox-item ${active}" data-omni-idx="${idx}">
            <span class="omnibox-ico">${esc(item.icon)}</span>
            <span class="omnibox-main">
              <span class="omnibox-title">${esc(item.title)}</span>
              <span class="omnibox-sub">${esc(item.sub || '')}</span>
            </span>
            ${item.shortcut ? `<kbd class="omnibox-kbd">${esc(item.shortcut)}</kbd>` : ''}
          </button>
        `;
      });

      listEl.innerHTML = html;
      const activeEl = listEl.querySelector('.omnibox-item.active');
      if (activeEl) activeEl.scrollIntoView({ block: 'nearest' });
    }

    function executeSelected() {
      const item = flatItems[selectedIdx];
      if (!item) return;
      close();
      item.run?.();
    }

    function open(initialPrefix) {
      const backdrop = $('#omnibox-backdrop');
      const input = $('#omnibox-input');
      if (!backdrop || !input) return;

      previousFocus = document.activeElement;
      isOpen = true;
      selectedIdx = 0;
      backdrop.classList.remove('hidden');
      window.StudioModules?.ModalManager?.open?.(backdrop, close, { autoFocus: false });
      input.value = typeof initialPrefix === 'string' ? initialPrefix : '';
      renderList();
      requestAnimationFrame(() => {
        input.focus();
        input.setSelectionRange(input.value.length, input.value.length);
      });
    }

    function close() {
      if (!isOpen) return;
      isOpen = false;
      const backdrop = $('#omnibox-backdrop');
      backdrop?.classList.add('hidden');
      window.StudioModules?.ModalManager?.close?.(backdrop, { restoreFocus: false });
      if (previousFocus && typeof previousFocus.focus === 'function' && document.contains(previousFocus)) {
        previousFocus.focus();
      }
      previousFocus = null;
    }

    function init(studioHost) {
      host = studioHost;

      const backdrop = $('#omnibox-backdrop');
      const input = $('#omnibox-input');
      const listEl = $('#omnibox-list');

      backdrop?.addEventListener('click', (e) => {
        if (e.target === backdrop) close();
      });

      input?.addEventListener('input', () => {
        selectedIdx = 0;
        renderList();
      });

      input?.addEventListener('keydown', (e) => {
        if (e.key === 'ArrowDown') {
          e.preventDefault();
          if (flatItems.length) {
            selectedIdx = (selectedIdx + 1) % flatItems.length;
            renderList();
          }
        } else if (e.key === 'ArrowUp') {
          e.preventDefault();
          if (flatItems.length) {
            selectedIdx = (selectedIdx - 1 + flatItems.length) % flatItems.length;
            renderList();
          }
        } else if (e.key === 'Enter') {
          e.preventDefault();
          executeSelected();
        } else if (e.key === 'Escape') {
          e.preventDefault();
          e.stopPropagation();
          e.stopImmediatePropagation();
          close();
        }
      });

      listEl?.addEventListener('click', (e) => {
        const btn = e.target.closest('[data-omni-idx]');
        if (!btn) return;
        selectedIdx = Number(btn.dataset.omniIdx);
        executeSelected();
      });

      listEl?.addEventListener('mousemove', (e) => {
        const btn = e.target.closest('[data-omni-idx]');
        if (!btn) return;
        const idx = Number(btn.dataset.omniIdx);
        if (idx !== selectedIdx) {
          selectedIdx = idx;
          listEl.querySelectorAll('.omnibox-item').forEach((el, i) => {
            el.classList.toggle('active', i === selectedIdx);
          });
        }
      });

      // Mode hint chips inside Omnibox footer
      document.querySelectorAll('[data-omni-prefix]').forEach((btn) => {
        btn.addEventListener('click', () => {
          if (!input) return;
          input.value = btn.dataset.omniPrefix || '';
          selectedIdx = 0;
          renderList();
          input.focus();
        });
      });

      // Clicking the sidebar search trigger opens the Universal Omnibox
      const searchBtn = $('#omnibox-trigger');
      if (searchBtn) {
        searchBtn.addEventListener('click', (e) => {
          e.stopPropagation();
          open('');
        });
      }
    }

    return {
      init,
      open,
      close,
      toggle: () => (isOpen ? close() : open('')),
      isOpen: () => isOpen,
    };
  }

  window.StudioModules.Omnibox = createOmnibox();
})();
