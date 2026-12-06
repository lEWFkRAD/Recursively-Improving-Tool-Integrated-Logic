/* =========================================================================
   Modesty Studio — Preview Pane
   Mounts inside #split-inspector ("Preview" tab) and proxies through
   Modesty Gateway (/api/build-watch/) with live session & theme sync.
   ========================================================================= */
(function () {
  'use strict';

  window.StudioModules = window.StudioModules || {};

  const LIGHT_THEMES = new Set(['daylight', 'nocturne-paper', 'instrument', 'glassos-light']);

  const ICONS = {
    monitor:
      '<svg viewBox="0 0 16 16" width="20" height="20" aria-hidden="true"><rect x="1.8" y="2.5" width="12.4" height="8.5" rx="1.8" fill="none" stroke="currentColor" stroke-width="1.35"/><path d="M5.2 13.5h5.6M8 11v2.5M4.5 7.5l2-2 1.8 1.8 3-3" fill="none" stroke="currentColor" stroke-width="1.35" stroke-linecap="round" stroke-linejoin="round"/></svg>',
    files:
      '<svg viewBox="0 0 16 16" width="12" height="12" aria-hidden="true"><rect x="2" y="2.5" width="12" height="11" rx="1.8" fill="none" stroke="currentColor" stroke-width="1.35"/><path d="M6 2.5v11" stroke="currentColor" stroke-width="1.35"/></svg>',
    sync:
      '<svg viewBox="0 0 16 16" width="12" height="12" aria-hidden="true"><path d="M2.5 8a5.5 5.5 0 0 1 9.4-3.8M13.5 8a5.5 5.5 0 0 1-9.4 3.8" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round"/><path d="M12.2 2.2v2.4H9.8M3.8 13.8v-2.4h2.4" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"/></svg>',
    timeline:
      '<svg viewBox="0 0 16 16" width="12" height="12" aria-hidden="true"><path d="M2.2 4.5h5.5M5.5 8h7.5M3.5 11.5h6" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"/><circle cx="10.2" cy="4.5" r="1.2" fill="currentColor"/><circle cx="12.2" cy="11.5" r="1.2" fill="currentColor"/></svg>',
    reload:
      '<svg viewBox="0 0 16 16" width="13" height="13" aria-hidden="true"><path d="M13 8a5 5 0 1 1-1.35-3.42" fill="none" stroke="currentColor" stroke-width="1.35" stroke-linecap="round"/><path d="M13 2.8v2.6h-2.6" fill="none" stroke="currentColor" stroke-width="1.35" stroke-linecap="round" stroke-linejoin="round"/></svg>',
    popout:
      '<svg viewBox="0 0 16 16" width="13" height="13" aria-hidden="true"><path d="M9.5 2.5h4v4M13.5 2.5 7.8 8.2M6.5 3.5H3.8A1.3 1.3 0 0 0 2.5 4.8v7.4a1.3 1.3 0 0 0 1.3 1.3h7.4a1.3 1.3 0 0 0 1.3-1.3V9.5" fill="none" stroke="currentColor" stroke-width="1.35" stroke-linecap="round" stroke-linejoin="round"/></svg>',
    vpFull:
      '<svg viewBox="0 0 16 16" width="13" height="13" aria-hidden="true"><rect x="1.8" y="2.8" width="12.4" height="8.6" rx="1.6" fill="none" stroke="currentColor" stroke-width="1.35"/><path d="M5.5 13.4h5M8 11.4v2" fill="none" stroke="currentColor" stroke-width="1.35" stroke-linecap="round"/></svg>',
    vpTablet:
      '<svg viewBox="0 0 16 16" width="13" height="13" aria-hidden="true"><rect x="3.2" y="2" width="9.6" height="12" rx="1.6" fill="none" stroke="currentColor" stroke-width="1.35"/><circle cx="8" cy="11.8" r="0.65" fill="currentColor"/></svg>',
    vpMobile:
      '<svg viewBox="0 0 16 16" width="13" height="13" aria-hidden="true"><rect x="4.5" y="1.8" width="7" height="12.4" rx="1.5" fill="none" stroke="currentColor" stroke-width="1.35"/><path d="M7 12h2" stroke="currentColor" stroke-width="1.35" stroke-linecap="round"/></svg>',
  };

  function readHostTheme() {
    const body = document.body || document.documentElement;
    const theme = body.dataset?.theme || document.documentElement.dataset?.theme || 'rack';
    const cs = getComputedStyle(body);
    const get = (prop) => (cs.getPropertyValue(prop) || '').trim();
    const scheme =
      LIGHT_THEMES.has(theme) || (cs.colorScheme || '').includes('light') ? 'light' : 'dark';

    const bg = get('--bg') || (scheme === 'light' ? '#fdfcfa' : '#26262a');
    const bgSidebar = get('--bg-sidebar') || bg;
    const bgElevated = get('--bg-elevated') || bg;
    const bgCard = get('--bg-card') || get('--tool-bg') || get('--bg-input') || bgElevated;
    const bgInput = get('--bg-input') || get('--tool-bg') || bgCard;
    const codeBg =
      get('--code-bg') ||
      (scheme === 'light'
        ? `color-mix(in srgb, ${bg} 95%, #000)`
        : `color-mix(in srgb, ${bg} 82%, #000)`);
    const border =
      get('--border') ||
      (scheme === 'light' ? 'rgba(24,22,19,0.10)' : 'rgba(255,255,255,0.09)');
    const borderStrong =
      get('--border-strong') ||
      (scheme === 'light' ? 'rgba(24,22,19,0.18)' : 'rgba(255,255,255,0.18)');
    const text = get('--text') || (scheme === 'light' ? '#1b1917' : '#e9e6dd');
    const textMuted = get('--text-muted') || `color-mix(in srgb, ${text} 74%, transparent)`;
    const textDim = get('--text-dim') || `color-mix(in srgb, ${text} 52%, transparent)`;
    const accent = get('--accent') || (scheme === 'light' ? '#0f766e' : '#ff6556');
    const accentFg = get('--accent-fg') || get('--accent-ink') || '#ffffff';
    const accentDim =
      get('--accent-dim') ||
      get('--accent-soft') ||
      `color-mix(in srgb, ${accent} 14%, transparent)`;
    const accentBorder =
      get('--accent-border') || `color-mix(in srgb, ${accent} 42%, transparent)`;
    const green = get('--green') || (scheme === 'light' ? '#15803d' : '#3fbdb6');
    const secondary = get('--secondary') || green;
    const tir = get('--tir') || secondary;
    const amber = get('--amber') || (scheme === 'light' ? '#b45309' : '#eab367');
    const red = get('--red') || (scheme === 'light' ? '#dc2626' : '#ff6556');

    return {
      theme,
      scheme,
      tokens: {
        bg,
        bgSidebar,
        bgCard,
        bgElevated,
        bgInput,
        bgHover:
          get('--bg-hover') ||
          (scheme === 'light' ? 'rgba(24,22,19,0.055)' : 'rgba(255,255,255,0.055)'),
        bgActive: get('--bg-active') || accentDim,
        codeBg,
        border,
        borderStrong,
        text,
        textMuted,
        textDim,
        accent,
        accentFg,
        accentDim,
        accentBorder,
        secondary,
        tir,
        green,
        greenDim: get('--green-dim') || `color-mix(in srgb, ${green} 14%, transparent)`,
        amber,
        amberDim: get('--amber-dim') || `color-mix(in srgb, ${amber} 14%, transparent)`,
        red,
        redDim: get('--red-dim') || `color-mix(in srgb, ${red} 14%, transparent)`,
        scrollThumb: get('--scroll-thumb') || borderStrong,
        fontSans: get('--font-sans') || '"Chakra Petch", "Inter", system-ui, sans-serif',
        fontDisplay: get('--font-display') || get('--font-sans') || '"Chakra Petch", system-ui, sans-serif',
        fontMono: get('--font-mono') || '"JetBrains Mono", ui-monospace, monospace',
      },
    };
  }

  function init(host) {
    const state = {
      online: false,
      canStart: false,
      starting: false,
      loaded: false,
      activeView: 'build',
      activeTab: 'preview',
      viewport: localStorage.getItem('modesty_preview_vp') || 'full',
      syncThread: true,
      showFiles: localStorage.getItem('modesty_preview_files') === '1',
      showTimeline: localStorage.getItem('modesty_preview_timeline') === '1',
      panelUrl: '/api/build-watch/',
      mountedEl: null,
      iframeEl: null,
      loadedUrl: '',
      liveDraft: null,
      status: {
        file: '',
        fileName: '',
        fileCount: 0,
        tab: 'preview',
        errors: 0,
        popUrl: '',
        streaming: false,
        streamingLabel: '',
        hasFile: false,
        canPreview: false,
      },
    };

    function currentSessionId() {
      const sid = host.getSessionId?.();
      return typeof sid === 'string' && sid.trim() ? sid.trim() : '';
    }

    function buildFrameUrl(viewId) {
      const apiBase = (host.getApi?.() || '').replace(/\/+$/, '');
      const auth = host.getHeaders?.()?.Authorization || '';
      const token = auth.startsWith('Bearer ') ? auth.slice(7).trim() : '';
      const q = token ? `?token=${encodeURIComponent(token)}` : '';
      const base = apiBase + state.panelUrl + q;
      const hostTheme = readHostTheme();
      const hashParts = [
        'embed=1',
        'host=modesty',
        `theme=${encodeURIComponent(hostTheme.theme)}`,
        `scheme=${encodeURIComponent(hostTheme.scheme)}`,
        `files=${state.showFiles ? '1' : '0'}`,
        `tl=${state.showTimeline ? '1' : '0'}`,
      ];
      const v = viewId || state.activeView || 'build';
      if (v && v !== 'auto') hashParts.push(`view=${encodeURIComponent(v)}`);
      const sid = state.syncThread ? currentSessionId() : '';
      if (sid) hashParts.push(`session=${encodeURIComponent(sid)}`);
      return `${base}#${hashParts.join('&')}`;
    }

    function getIframeOrigin() {
      try {
        const raw = state.iframeEl?.src || state.loadedUrl || host.getApi?.() || '';
        if (raw) {
          const u = new URL(raw, window.location.href);
          if (u.origin && u.origin !== 'null') return u.origin;
        }
      } catch {}
      return '';
    }

    function getPostMessageTargetOrigin() {
      const sb = state.iframeEl?.getAttribute('sandbox') || '';
      if (state.iframeEl?.hasAttribute('sandbox') && !sb.includes('allow-same-origin')) {
        return '*';
      }
      const iframeOrigin = getIframeOrigin();
      return iframeOrigin || '*';
    }

    function postToIframe(msg) {
      if (!state.iframeEl || !state.iframeEl.contentWindow) return;
      try {
        const targetOrigin = getPostMessageTargetOrigin();
        state.iframeEl.contentWindow.postMessage(msg, targetOrigin);
      } catch {}
    }

    function pushThemeToIframe() {
      postToIframe({ type: 'bw:theme', ...readHostTheme() });
    }

    function postLiveDraftToIframe(draft) {
      if (!draft) return;
      postToIframe({
        type: 'bw:live-html',
        session: draft.session || currentSessionId() || '',
        path: draft.path || '',
        html: draft.html || '',
        bytes: draft.bytes || 0,
        tool: draft.tool || 'write_file',
        streaming: draft.streaming !== false,
        keepAfterDone: Boolean(draft.keepAfterDone),
        clear: Boolean(draft.clear),
      });
    }

    function pushLiveHtml(draft) {
      if (!draft || typeof draft.html !== 'string' || !draft.html.trim()) return;
      state.liveDraft = {
        session: draft.session || currentSessionId() || '',
        path: draft.path || '',
        html: draft.html,
        bytes: Number(draft.bytes) || draft.html.length,
        tool: draft.tool || 'write_file',
        streaming: draft.streaming !== false,
        keepAfterDone: Boolean(draft.keepAfterDone),
      };
      postLiveDraftToIframe(state.liveDraft);
    }

    function clearLiveHtml(session, opts) {
      const sid = session || currentSessionId() || '';
      if (opts?.keepAfterDone && state.liveDraft) {
        state.liveDraft = { ...state.liveDraft, streaming: false, keepAfterDone: true };
        postLiveDraftToIframe(state.liveDraft);
      } else {
        if (state.liveDraft && (!sid || !state.liveDraft.session || state.liveDraft.session === sid)) {
          state.liveDraft = { ...state.liveDraft, streaming: false, keepAfterDone: false };
          postLiveDraftToIframe(state.liveDraft);
          state.liveDraft = null;
        } else {
          postLiveDraftToIframe({ session: sid, streaming: false, clear: true });
        }
      }
    }

    function pollNow() {
      postToIframe({ type: 'bw:poll-now' });
    }

    function syncIframe(viewOverride) {
      if (!state.iframeEl || !state.iframeEl.contentWindow) return;
      const sid = state.syncThread ? currentSessionId() : 'auto';
      const v = viewOverride || state.activeView || 'build';
      postToIframe({
        type: 'bw:sync',
        session: sid || 'auto',
        view: v,
        files: state.showFiles,
        timeline: state.showTimeline,
      });
      pushThemeToIframe();
      if (state.liveDraft && (!sid || sid === 'auto' || !state.liveDraft.session || state.liveDraft.session === sid)) {
        postLiveDraftToIframe(state.liveDraft);
      }
      postToIframe({ type: 'bw:tab', tab: state.activeTab });
      postToIframe({ type: 'bw:viewport', mode: state.viewport });
    }

    function syncToolbarActive(container) {
      const root = container || state.mountedEl;
      if (!root) return;
      const st = state.status || {};
      const filesBtn = root.querySelector('[data-bw-act="toggle-files"]');
      if (filesBtn) filesBtn.classList.toggle('active', state.showFiles);
      const tlBtn = root.querySelector('[data-bw-act="toggle-tl"]');
      if (tlBtn) tlBtn.classList.toggle('active', state.showTimeline);
      const syncBtn = root.querySelector('[data-bw-act="toggle-sync"]');
      if (syncBtn) syncBtn.classList.toggle('active', state.syncThread);

      const dot = root.querySelector('[data-bw-dot]');
      if (dot) {
        dot.classList.toggle('building', Boolean(st.streaming));
        dot.classList.toggle('online', state.online && !st.streaming);
      }

      const fileNameEl = root.querySelector('[data-bw-filename]');
      if (fileNameEl) {
        fileNameEl.textContent = st.fileName || 'Waiting for build…';
        fileNameEl.classList.toggle('is-empty', !st.fileName);
      }
      if (filesBtn) {
        filesBtn.title = st.file
          ? `${st.file} — click to ${state.showFiles ? 'hide' : 'show'} files`
          : `Click to ${state.showFiles ? 'hide' : 'show'} files`;
      }
      const countEl = root.querySelector('[data-bw-filecount]');
      if (countEl) {
        const n = Number(st.fileCount || 0);
        countEl.textContent = n > 0 ? String(n) : '';
        countEl.hidden = n <= 1;
      }

      const liveBadge = root.querySelector('[data-bw-live]');
      if (liveBadge) {
        liveBadge.hidden = !st.streaming;
        const txt = liveBadge.querySelector('[data-bw-live-txt]');
        if (txt) txt.textContent = st.streamingLabel || 'Building…';
      }

      root.querySelectorAll('[data-bw-tab]').forEach((b) => {
        b.classList.toggle('active', b.dataset.bwTab === state.activeTab);
      });
      const errBadge = root.querySelector('[data-bw-errs]');
      if (errBadge) {
        const ec = Number(st.errors || 0);
        errBadge.hidden = ec <= 0;
        errBadge.textContent = ec > 0 ? String(ec) : '';
      }

      const vpGroup = root.querySelector('[data-bw-vp-group]');
      if (vpGroup) {
        vpGroup.hidden = state.activeTab !== 'preview';
        vpGroup.querySelectorAll('[data-bw-vp]').forEach((b) => {
          b.classList.toggle('active', b.dataset.bwVp === state.viewport);
        });
      }
    }

    async function probe() {
      try {
        const res = await host.apiFetch('/api/preview-panels');
        if (!res.ok) return false;
        const data = await res.json();
        const bw = data?.build_watch || (data?.panels || []).find((p) => p.id === 'build-watch');
        if (bw) {
          state.online = Boolean(bw.online);
          state.canStart = Boolean(bw.can_start);
          if (bw.url) state.panelUrl = bw.url;
          state.loaded = true;
        }
      } catch {
        state.online = false;
      }
      updateTopbarButton();
      return state.online;
    }

    function updateTopbarButton() {
      const btn = document.getElementById('build-watch-toggle-btn');
      if (!btn) return;
      const split = host.getSplitState?.();
      const active = Boolean(split?.open && split?.tab === 'build-watch');
      btn.classList.toggle('active', active);
      btn.classList.toggle('bw-online', state.online);
      btn.title = state.online
        ? 'Preview Pane (Ctrl+Shift+W · live)'
        : 'Preview Pane (Ctrl+Shift+W)';
    }

    async function startDaemon() {
      if (state.starting) return;
      state.starting = true;
      renderInto(state.mountedEl);
      try {
        const res = await host.apiFetch('/api/build-watch-start', { method: 'POST' });
        const data = await res.json().catch(() => ({}));
        if (res.ok && data.ok) {
          await probe();
          if (state.online) {
            host.showToast?.('Preview server is live.', 'ok');
          } else {
            host.showToast?.(data.message || 'Starting preview server…', 'info');
            setTimeout(async () => {
              await probe();
              if (state.mountedEl) renderInto(state.mountedEl);
            }, 1500);
          }
        } else {
          host.showToast?.(data.error || 'Could not start preview server', 'err');
        }
      } catch (e) {
        host.showToast?.(`Preview launch failed: ${e.message || e}`, 'err');
      } finally {
        state.starting = false;
        if (state.mountedEl) renderInto(state.mountedEl);
      }
    }

    function renderInto(container) {
      if (!container) return;
      state.mountedEl = container;
      updateTopbarButton();

      if (!state.loaded) {
        container.innerHTML = `
          <div class="bw-panel-wrap">
            <div class="bw-offline-card">
              <div class="bw-offline-icon">${ICONS.monitor}</div>
              <div class="bw-offline-title">Connecting to Preview…</div>
              <p>Checking local preview server</p>
            </div>
          </div>
        `;
        probe().then(() => {
          if (state.mountedEl === container && host.getSplitState?.()?.tab === 'build-watch') {
            renderInto(container);
          }
        });
        return;
      }

      if (!state.online) {
        state.iframeEl = null;
        state.loadedUrl = '';
        container.innerHTML = `
          <div class="bw-panel-wrap">
            <div class="bw-toolbar">
              <span class="bw-dot offline" aria-hidden="true"></span>
              <span class="bw-toolbar-title">Preview Pane</span>
              <span class="bw-toolbar-state">Offline</span>
              <button type="button" class="bw-pill-btn" data-bw-act="probe" style="margin-left:auto">Retry</button>
            </div>
            <div class="bw-offline-card">
              <div class="bw-offline-icon">${ICONS.monitor}</div>
              <div class="bw-offline-title">Preview server isn't running</div>
              <p>Start the local preview server to watch live web previews, source code, and file diffs as Modesty builds.</p>
              <div class="bw-offline-actions">
                ${
                  state.canStart
                    ? `<button type="button" class="btn-primary small" data-bw-act="start" ${state.starting ? 'disabled' : ''}>${state.starting ? 'Starting…' : 'Start Preview'}</button>`
                    : `<span class="muted">Run <code>python3 ~/build-watch/server.py</code> on port 8777.</span>`
                }
              </div>
            </div>
          </div>
        `;
        wireContainer(container);
        return;
      }

      // Preserve existing iframe if already mounted inside this container
      let wrap = container.querySelector('.bw-panel-wrap[data-bw-live="1"]');
      if (!wrap) {
        container.innerHTML = `
          <div class="bw-panel-wrap" data-bw-live="1">
            <div class="bw-toolbar">
              <div class="bw-toolbar-left">
                <button type="button" class="bw-file-chip ${state.showFiles ? 'active' : ''}" data-bw-act="toggle-files" title="Toggle files drawer">
                  <span class="bw-dot online" data-bw-dot aria-hidden="true"></span>
                  ${ICONS.files}
                  <span class="bw-file-name is-empty" data-bw-filename>Waiting for build…</span>
                  <span class="bw-file-count" data-bw-filecount hidden></span>
                </button>
                <span class="bw-live-badge" data-bw-live hidden><i aria-hidden="true"></i><span data-bw-live-txt>Building…</span></span>
              </div>
              <div class="bw-toolbar-right">
                <div class="bw-seg" role="tablist" aria-label="Preview mode">
                  <button type="button" class="${state.activeTab === 'preview' ? 'active' : ''}" data-bw-tab="preview" role="tab">Preview<span class="bw-err-badge" data-bw-errs hidden></span></button>
                  <button type="button" class="${state.activeTab === 'code' ? 'active' : ''}" data-bw-tab="code" role="tab">Code</button>
                  <button type="button" class="${state.activeTab === 'diff' ? 'active' : ''}" data-bw-tab="diff" role="tab">Diff</button>
                </div>
                <div class="bw-vp-group" data-bw-vp-group ${state.activeTab !== 'preview' ? 'hidden' : ''} aria-label="Viewport size">
                  <button type="button" class="bw-icon-btn ${state.viewport === 'full' ? 'active' : ''}" data-bw-vp="full" title="Full width">${ICONS.vpFull}</button>
                  <button type="button" class="bw-icon-btn ${state.viewport === 'tablet' ? 'active' : ''}" data-bw-vp="tablet" title="Tablet (768px)">${ICONS.vpTablet}</button>
                  <button type="button" class="bw-icon-btn ${state.viewport === 'mobile' ? 'active' : ''}" data-bw-vp="mobile" title="Mobile (390px)">${ICONS.vpMobile}</button>
                </div>
                <span class="bw-sep" aria-hidden="true"></span>
                <button type="button" class="bw-icon-btn ${state.showTimeline ? 'active' : ''}" data-bw-act="toggle-tl" title="Toggle event timeline" aria-label="Toggle event timeline">${ICONS.timeline}</button>
                <button type="button" class="bw-icon-btn ${state.syncThread ? 'active' : ''}" data-bw-act="toggle-sync" title="Follow active chat" aria-label="Follow active chat">${ICONS.sync}</button>
                <button type="button" class="bw-icon-btn" data-bw-act="reload" title="Reload preview" aria-label="Reload preview">${ICONS.reload}</button>
                <button type="button" class="bw-icon-btn" data-bw-act="popout" title="Open page in browser" aria-label="Open page in browser">${ICONS.popout}</button>
              </div>
            </div>
            <iframe class="bw-frame" id="bw-preview-iframe" sandbox="allow-scripts allow-forms allow-same-origin allow-popups allow-modals" allow="clipboard-write; fullscreen"></iframe>
          </div>
        `;
        wireContainer(container);
        wrap = container.querySelector('.bw-panel-wrap[data-bw-live="1"]');
        state.iframeEl = wrap.querySelector('#bw-preview-iframe');
        state.iframeEl.addEventListener('load', () => {
          pushThemeToIframe();
          syncIframe();
          setTimeout(pushThemeToIframe, 180);
        });
        const url = buildFrameUrl(state.activeView);
        state.loadedUrl = url;
        state.iframeEl.src = url;
        syncToolbarActive(wrap);
      } else {
        state.iframeEl = wrap.querySelector('#bw-preview-iframe');
        syncToolbarActive(wrap);
        syncIframe();
      }
    }

    function wireContainer(container) {
      if (!container || container.dataset.bwWired === '1') return;
      container.dataset.bwWired = '1';
      container.addEventListener('click', async (e) => {
        const errBtn = e.target.closest('[data-bw-errs]');
        if (errBtn) {
          e.stopPropagation();
          postToIframe({ type: 'bw:toggle-errors' });
          return;
        }
        const tabBtn = e.target.closest('[data-bw-tab]');
        if (tabBtn) {
          state.activeTab = tabBtn.dataset.bwTab;
          syncToolbarActive(container);
          postToIframe({ type: 'bw:tab', tab: state.activeTab });
          return;
        }
        const vpBtn = e.target.closest('[data-bw-vp]');
        if (vpBtn) {
          state.viewport = vpBtn.dataset.bwVp;
          try { localStorage.setItem('modesty_preview_vp', state.viewport); } catch {}
          syncToolbarActive(container);
          postToIframe({ type: 'bw:viewport', mode: state.viewport });
          return;
        }
        const actBtn = e.target.closest('[data-bw-act]');
        if (!actBtn) return;
        const act = actBtn.dataset.bwAct;
        if (act === 'start') {
          await startDaemon();
        } else if (act === 'probe') {
          await probe();
          renderInto(container);
        } else if (act === 'toggle-files') {
          state.showFiles = !state.showFiles;
          try { localStorage.setItem('modesty_preview_files', state.showFiles ? '1' : '0'); } catch {}
          syncToolbarActive(container);
          postToIframe({ type: 'bw:sync', files: state.showFiles });
        } else if (act === 'toggle-tl') {
          state.showTimeline = !state.showTimeline;
          try { localStorage.setItem('modesty_preview_timeline', state.showTimeline ? '1' : '0'); } catch {}
          syncToolbarActive(container);
          postToIframe({ type: 'bw:sync', timeline: state.showTimeline });
        } else if (act === 'toggle-sync') {
          state.syncThread = !state.syncThread;
          syncToolbarActive(container);
          syncIframe();
        } else if (act === 'reload') {
          postToIframe({ type: 'bw:reload' });
          pollNow();
        } else if (act === 'popout') {
          const apiBase = (host.getApi?.() || '').replace(/\/+$/, '');
          const allowedOrigin = (() => {
            try { return apiBase ? new URL(apiBase).origin : window.location.origin; } catch { return ''; }
          })();
          const isSafePopUrl = (raw) => {
            try {
              const base = apiBase ? `${apiBase}/` : window.location.href;
              const u = new URL(raw, base);
              if (u.protocol !== 'http:' && u.protocol !== 'https:') return null;
              const isLocalhost = u.hostname === '127.0.0.1' || u.hostname === 'localhost' || u.hostname === '[::1]';
              if (allowedOrigin && u.origin !== allowedOrigin && !isLocalhost) return null;
              if (!u.pathname.startsWith('/')) return null;
              // Never leak bearer/API token into external browser URL bar or history
              u.searchParams.delete('token');
              return u.toString();
            } catch {
              return null;
            }
          };
          if (state.status?.popUrl) {
            const safeTarget = isSafePopUrl(state.status.popUrl);
            if (safeTarget) {
              window.open(safeTarget, '_blank', 'noopener,noreferrer');
            } else {
              host.showToast?.('Blocked unsafe preview popout URL.', 'warn');
            }
          } else {
            const cleanHash = buildFrameUrl(state.activeView)
              .split('#')[1] || '';
            const filteredHash = cleanHash
              .split('&')
              .filter((kv) => kv && !/^(embed|host|theme|scheme|tl|files)=/.test(kv))
              .join('&');
            const rawTarget = `${apiBase}${state.panelUrl}${filteredHash ? '#' + filteredHash : ''}`;
            const safeTarget = isSafePopUrl(rawTarget);
            if (safeTarget) {
              window.open(safeTarget, '_blank', 'noopener,noreferrer');
            }
          }
        }
      });
    }

    function open(viewId) {
      state.activeView = viewId || 'build';
      host.openSplitCanvas?.({
        tab: 'build-watch',
        title: 'Preview Pane',
        subtitle: 'Live preview, code & diffs',
      });
      if (!state.probedOnce) {
        probe().then(() => {
          if (host.getSplitState?.()?.tab === 'build-watch') {
            renderInto(document.getElementById('split-inspector-body'));
          }
        });
      }
    }

    function toggle() {
      const sp = host.getSplitState?.();
      if (sp?.open && sp?.tab === 'build-watch') {
        host.closeSplitCanvas?.();
      } else {
        open('build');
      }
    }

    const topBtn = document.getElementById('build-watch-toggle-btn');
    if (topBtn) {
      topBtn.onclick = () => toggle();
    }

    document.addEventListener('keydown', (e) => {
      if ((e.ctrlKey || e.metaKey) && e.shiftKey && e.key.toLowerCase() === 'w') {
        e.preventDefault();
        toggle();
      }
    });

    window.addEventListener('message', (ev) => {
      if (!state.iframeEl || ev.source !== state.iframeEl.contentWindow) return;
      const expectedOrigin = getIframeOrigin();
      const sb = state.iframeEl.getAttribute('sandbox') || '';
      const isOpaqueSandbox = state.iframeEl.hasAttribute('sandbox') && !sb.includes('allow-same-origin');
      if (isOpaqueSandbox) {
        if (ev.origin !== 'null' && (!expectedOrigin || ev.origin !== expectedOrigin)) return;
      } else if (expectedOrigin && ev.origin !== expectedOrigin) {
        return;
      }
      const d = ev.data;
      if (!d || typeof d !== 'object') return;
      if (d.type === 'bw:ready') {
        pushThemeToIframe();
        syncIframe();
      } else if (d.type === 'bw:status') {
        state.status = {
          file: d.file || '',
          fileName: d.fileName || '',
          fileCount: Number(d.fileCount || 0),
          tab: d.tab || state.activeTab,
          errors: Number(d.errors || 0),
          popUrl: d.popUrl || '',
          streaming: Boolean(d.streaming),
          streamingLabel: d.streamingLabel || '',
          hasFile: Boolean(d.hasFile),
          canPreview: Boolean(d.canPreview),
        };
        if (d.tab && ['preview', 'code', 'diff'].includes(d.tab)) {
          state.activeTab = d.tab;
        }
        syncToolbarActive();
      } else if (d.type === 'bw:timeline-toggled' && typeof d.show === 'boolean') {
        state.showTimeline = d.show;
        syncToolbarActive();
      } else if (d.type === 'bw:files-toggled' && typeof d.show === 'boolean') {
        state.showFiles = d.show;
        syncToolbarActive();
      }
    });

    // Keep iframe theme in lockstep with Modesty theme switches (single subscription)
    if (typeof host.on === 'function') {
      host.on('theme:changed', () => pushThemeToIframe());
    } else if (typeof MutationObserver !== 'undefined' && document.body) {
      new MutationObserver(() => pushThemeToIframe()).observe(document.body, {
        attributes: true,
        attributeFilter: ['data-theme'],
      });
    }

    host.on?.('session:changed', () => {
      if (state.syncThread && state.iframeEl) {
        syncIframe();
      }
    });
    host.on?.('split:opened', () => updateTopbarButton());
    host.on?.('split:closed', () => updateTopbarButton());
    host.on?.('split:tab', () => updateTopbarButton());

    probe();

    return {
      open,
      toggle,
      renderInto,
      probe,
      startDaemon,
      pushLiveHtml,
      clearLiveHtml,
      pollNow,
      isOnline: () => state.online,
    };
  }

  let instance = null;
  window.StudioModules.BuildWatchPanel = {
    init(host) {
      instance = init(host);
      return instance;
    },
    open: (viewId) => instance?.open(viewId),
    toggle: () => instance?.toggle(),
    renderInto: (el) => instance?.renderInto(el),
    probe: () => instance?.probe(),
    pushLiveHtml: (draft) => instance?.pushLiveHtml(draft),
    clearLiveHtml: (session, opts) => instance?.clearLiveHtml(session, opts),
    pollNow: () => instance?.pollNow(),
  };
})();
