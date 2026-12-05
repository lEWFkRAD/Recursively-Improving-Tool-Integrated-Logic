/* =========================================================================
   Modesty Studio — Promarchus Build Watch Preview Panel Plugin
   Mounts inside #split-inspector ("Build Watch" tab) and proxies through
   Modesty Gateway (/api/build-watch/) with live session & view sync.
   ========================================================================= */
(function () {
  'use strict';

  window.StudioModules = window.StudioModules || {};

  function esc(s) {
    return String(s ?? '')
      .replace(/&/g, '&amp;')
      .replace(/</g, '&lt;')
      .replace(/>/g, '&gt;')
      .replace(/"/g, '&quot;');
  }

  function init(host) {
    const state = {
      online: false,
      canStart: false,
      starting: false,
      loaded: false,
      views: [
        { id: 'build', title: 'Build' },
        { id: 'home', title: 'Home' },
        { id: 'command-deck', title: 'Command deck' },
        { id: 'model-lab', title: 'Model lab' },
      ],
      activeView: 'build',
      syncThread: true,
      panelUrl: '/api/build-watch/',
      mountedEl: null,
      iframeEl: null,
      loadedUrl: '',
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
      const hashParts = ['embed=1'];
      const v = viewId || state.activeView || 'build';
      if (v && v !== 'auto') hashParts.push(`view=${encodeURIComponent(v)}`);
      const sid = state.syncThread ? currentSessionId() : '';
      if (sid) hashParts.push(`session=${encodeURIComponent(sid)}`);
      return `${base}#${hashParts.join('&')}`;
    }

    function syncIframe(viewOverride) {
      if (!state.iframeEl || !state.iframeEl.contentWindow) return;
      const sid = state.syncThread ? currentSessionId() : 'auto';
      const v = viewOverride || state.activeView || 'build';
      try {
        state.iframeEl.contentWindow.postMessage(
          { type: 'bw:sync', session: sid || 'auto', view: v },
          '*'
        );
      } catch {}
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
          if (Array.isArray(bw.views) && bw.views.length) {
            state.views = bw.views;
          }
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
        ? 'Promarchus Build Watch Preview Panel (Ctrl+Shift+W · online)'
        : 'Promarchus Build Watch Preview Panel (Ctrl+Shift+W)';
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
            host.showToast?.('Build Watch is live — watching Modesty sessions.', 'ok');
          } else {
            host.showToast?.(data.message || 'Build Watch starting…', 'info');
            setTimeout(async () => {
              await probe();
              if (state.mountedEl) renderInto(state.mountedEl);
            }, 1500);
          }
        } else {
          host.showToast?.(data.error || 'Could not start Build Watch', 'err');
        }
      } catch (e) {
        host.showToast?.(`Build Watch launch failed: ${e.message || e}`, 'err');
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
        container.innerHTML = `<div class="bw-offline-card"><div class="bw-offline-title">Connecting to Build Watch…</div><p>Checking <code>/api/build-watch/</code></p></div>`;
        probe().then(() => {
          if (state.mountedEl === container && host.getSplitState?.()?.tab === 'build-watch') {
            renderInto(container);
          }
        });
        return;
      }

      const viewsHtml = state.views.slice(0, 10).map((v) => `
        <button type="button" class="bw-view-pill ${state.activeView === v.id ? 'active' : ''}" data-bw-view="${esc(v.id)}">${esc(v.title || v.id)}</button>
      `).join('');

      if (!state.online) {
        state.iframeEl = null;
        state.loadedUrl = '';
        container.innerHTML = `
          <div class="bw-panel-wrap">
            <div class="bw-toolbar">
              <span class="sa-led tone-err" aria-hidden="true"></span>
              <span class="bw-toolbar-title">Promarchus Build Watch</span>
              <span class="bw-toolbar-state">Offline</span>
              <button type="button" class="bw-mini-btn" data-bw-act="probe" style="margin-left:auto">Retry</button>
            </div>
            <div class="bw-offline-card">
              <div class="bw-offline-title">Build Watch preview server isn't running</div>
              <p>Promarchus Build Watch tails Modesty's <code>sessions.db</code> &amp; subagent runs for live web previews, diffs, rewind, 3D Command Deck, Model Lab, Fleet &amp; VMs.</p>
              <div class="bw-offline-actions">
                ${state.canStart
                  ? `<button type="button" class="btn-primary small" data-bw-act="start" ${state.starting ? 'disabled' : ''}>${state.starting ? 'Starting Build Watch…' : 'Start Build Watch'}</button>`
                  : `<span class="muted">Start <code>python3 ~/build-watch/server.py</code> on port 8777.</span>`}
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
              <span class="sa-led tone-done" aria-hidden="true"></span>
              <div class="bw-views-strip" data-bw-views>${viewsHtml}</div>
              <div class="bw-toolbar-right">
                <button type="button" class="bw-mini-btn ${state.syncThread ? 'active' : ''}" data-bw-act="toggle-sync" title="Follow active Modesty chat thread">Sync</button>
                <button type="button" class="bw-mini-btn" data-bw-act="reload" title="Reload Build Watch">↻</button>
                <button type="button" class="bw-mini-btn" data-bw-act="popout" title="Open in browser">↗</button>
              </div>
            </div>
            <iframe class="bw-frame" id="bw-preview-iframe" allow="clipboard-write; fullscreen"></iframe>
          </div>
        `;
        wireContainer(container);
        wrap = container.querySelector('.bw-panel-wrap[data-bw-live="1"]');
        state.iframeEl = wrap.querySelector('#bw-preview-iframe');
        const url = buildFrameUrl(state.activeView);
        state.loadedUrl = url;
        state.iframeEl.src = url;
      } else {
        const strip = wrap.querySelector('[data-bw-views]');
        if (strip) strip.innerHTML = viewsHtml;
        const syncBtn = wrap.querySelector('[data-bw-act="toggle-sync"]');
        if (syncBtn) syncBtn.classList.toggle('active', state.syncThread);
        state.iframeEl = wrap.querySelector('#bw-preview-iframe');
        syncIframe();
      }
    }

    function wireContainer(container) {
      if (!container || container.dataset.bwWired === '1') return;
      container.dataset.bwWired = '1';
      container.addEventListener('click', async (e) => {
        const vBtn = e.target.closest('[data-bw-view]');
        if (vBtn) {
          state.activeView = vBtn.dataset.bwView;
          container.querySelectorAll('.bw-view-pill').forEach((b) => {
            b.classList.toggle('active', b.dataset.bwView === state.activeView);
          });
          syncIframe(state.activeView);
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
        } else if (act === 'toggle-sync') {
          state.syncThread = !state.syncThread;
          actBtn.classList.toggle('active', state.syncThread);
          syncIframe();
        } else if (act === 'reload') {
          if (state.iframeEl) {
            state.iframeEl.src = buildFrameUrl(state.activeView);
          }
        } else if (act === 'popout') {
          window.open(buildFrameUrl(state.activeView).replace('embed=1&', '').replace('embed=1', ''), '_blank');
        }
      });
    }

    function open(viewId) {
      if (viewId) state.activeView = viewId;
      host.openSplitCanvas?.({
        tab: 'build-watch',
        title: 'Build Watch',
        subtitle: 'Promarchus live preview, diffs, rewind & plugins',
      });
      probe().then(() => {
        if (host.getSplitState?.()?.tab === 'build-watch') {
          renderInto(document.getElementById('split-inspector-body'));
        }
      });
    }

    function toggle() {
      const sp = host.getSplitState?.();
      if (sp?.open && sp?.tab === 'build-watch') {
        host.closeSplitCanvas?.();
      } else {
        open();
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

    host.on?.('session:changed', () => {
      if (state.syncThread && state.iframeEl) {
        syncIframe();
      }
    });
    host.on?.('split:opened', () => updateTopbarButton());
    host.on?.('split:closed', () => updateTopbarButton());

    probe();

    return {
      open,
      toggle,
      renderInto,
      probe,
      startDaemon,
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
  };
})();
