/* Modesty Tailscale Hosted Sites Panel (Zero-Build, XSS-Safe)
 * - Sidebar nav button ("Sites") with live count badge
 * - Auto-discovers live `tailscale serve` routes, manages Modesty-hosted static/proxy
 *   sites (with supervised dev-server controls & logs), and pins remote tailnet sites
 * - Inline live sandboxed preview pane (Desktop/Tablet/Mobile viewports), Dock-to-Inspector,
 *   Open in Browser, Copy URL, Adopt Discovered, and stable creation form (never wiped by polling)
 */
(function () {
  'use strict';

  window.StudioModules = window.StudioModules || {};

  function isSafeHttpUrl(raw) {
    try {
      const u = new URL(String(raw || '').trim());
      return u.protocol === 'https:' || u.protocol === 'http:';
    } catch (_) {
      return false;
    }
  }

  function openExternalUrl(url) {
    if (!isSafeHttpUrl(url)) return;
    if (window.modestyDesktop && typeof window.modestyDesktop.openPath === 'function') {
      window.modestyDesktop.openPath(url).catch(() => {});
    } else {
      window.open(url, '_blank', 'noopener,noreferrer');
    }
  }

  async function copyText(text) {
    try {
      if (navigator.clipboard && typeof navigator.clipboard.writeText === 'function') {
        await navigator.clipboard.writeText(text);
        return true;
      }
    } catch (_) {}
    try {
      const ta = document.createElement('textarea');
      ta.value = text;
      ta.style.position = 'fixed';
      ta.style.opacity = '0';
      document.body.appendChild(ta);
      ta.select();
      document.execCommand('copy');
      ta.remove();
      return true;
    } catch (_) {
      return false;
    }
  }

  function init(host) {
    const esc = (s) => host.escHtml(String(s ?? ''));
    const escA = (s) => host.escAttr(String(s ?? ''));

    const state = {
      open: false,
      tailscale: null,
      nextPort: 8500,
      sites: [],
      filter: 'all', // all | managed | pinned | discovered
      search: '',
      formMode: null, // null | 'static' | 'proxy' | 'external'
      previewSite: null,
      previewViewport: 'desktop', // desktop | tablet | mobile
      logsSite: null,
      logsData: null,
      logsLoading: false,
      pollTimer: null,
      refreshInFlight: false,
      dockedSite: null,
    };

    // ---- Modal Shell ----
    const backdrop = document.createElement('div');
    backdrop.className = 'nocturne-modal-backdrop hidden';
    backdrop.innerHTML = `
      <div class="nocturne-modal sites-modal" role="dialog" aria-label="Tailscale Hosted Sites">
        <div class="nocturne-modal-head">
          <div class="sites-head-left">
            <div class="sites-head-title-row">
              <h3>Tailscale Sites</h3>
              <span class="sites-ts-pill" id="sites-ts-pill">Checking Tailscale…</span>
            </div>
            <div class="sites-head-sub" id="sites-head-sub">Host static folders &amp; local apps over private Tailscale HTTPS</div>
          </div>
          <div class="sites-head-actions">
            <button type="button" class="btn-primary btn-xs" id="sites-new-btn">+ New Site</button>
            <button type="button" class="btn-ghost btn-xs" id="sites-pin-btn">Pin Remote</button>
            <button type="button" class="btn-ghost btn-xs" id="sites-refresh-btn" title="Refresh live Tailscale serve status">Refresh</button>
            <button type="button" class="icon-btn" id="sites-close-btn" aria-label="Close">×</button>
          </div>
        </div>

        <div class="sites-body">
          <div class="peers-banner error hidden" id="sites-error" role="alert">
            <span id="sites-error-text"></span>
            <button type="button" class="icon-btn" id="sites-error-dismiss" aria-label="Dismiss error">×</button>
          </div>
          <div class="peers-banner info hidden" id="sites-info" role="status">
            <span id="sites-info-text"></span>
          </div>

          <!-- Collapsible Create / Pin Form (stable DOM so polling never resets inputs) -->
          <section class="sites-form-card hidden" id="sites-form-card">
            <div class="sites-form-tabs" role="tablist">
              <button type="button" class="sites-tab-btn" data-form-mode="static">Static Folder / HTML</button>
              <button type="button" class="sites-tab-btn" data-form-mode="proxy">Local App Proxy</button>
              <button type="button" class="sites-tab-btn" data-form-mode="external">Pin Remote Tailnet Site</button>
              <span class="sites-spacer"></span>
              <button type="button" class="icon-btn" id="sites-form-close" aria-label="Close form">×</button>
            </div>
            <form id="sites-create-form" class="sites-form-grid">
              <div class="sites-field-row">
                <label class="sites-field">
                  <span>Slug (kebab-case)</span>
                  <input type="text" id="site-f-slug" placeholder="grocery-list" required pattern="[a-zA-Z0-9][a-zA-Z0-9-]{0,47}" />
                </label>
                <label class="sites-field">
                  <span>Display Name</span>
                  <input type="text" id="site-f-name" placeholder="Grocery List" />
                </label>
              </div>
              <label class="sites-field">
                <span>Description (optional)</span>
                <input type="text" id="site-f-desc" placeholder="Short note shown in Desktop, iOS &amp; Android apps" />
              </label>

              <!-- Static fields -->
              <div class="sites-mode-group" data-mode="static">
                <label class="sites-field">
                  <span>Folder Path (leave blank for ~/.modesty/sites/&lt;slug&gt;)</span>
                  <input type="text" id="site-f-dir" placeholder="~/projects/my-site/dist" />
                </label>
                <label class="sites-field">
                  <span>Quick Starter index.html (optional)</span>
                  <textarea id="site-f-html" rows="3" placeholder="<!doctype html><h1>Hello Tailnet</h1>"></textarea>
                </label>
              </div>

              <!-- Proxy fields -->
              <div class="sites-mode-group hidden" data-mode="proxy">
                <div class="sites-field-row">
                  <label class="sites-field">
                    <span>Local Port or Loopback URL</span>
                    <input type="text" id="site-f-upstream" placeholder="5173 or http://127.0.0.1:5173" />
                  </label>
                  <label class="sites-field">
                    <span>Working Directory (optional)</span>
                    <input type="text" id="site-f-cwd" placeholder="~/projects/my-app" />
                  </label>
                </div>
                <label class="sites-field">
                  <span>Supervised Dev Command (optional — Modesty starts &amp; auto-restarts)</span>
                  <input type="text" id="site-f-cmd" placeholder="npm run dev -- --host 127.0.0.1 --port 5173" />
                </label>
                <label class="sites-check-row">
                  <input type="checkbox" id="site-f-autostart" checked />
                  <span>Auto-start supervised command when Modesty server boots</span>
                </label>
              </div>

              <!-- External pin fields -->
              <div class="sites-mode-group hidden" data-mode="external">
                <label class="sites-field">
                  <span>Tailscale URL (e.g. from SHATNER or another tailnet node)</span>
                  <input type="url" id="site-f-exturl" placeholder="https://shatner.tail3bf242.ts.net:8463" />
                </label>
              </div>

              <!-- Route & Exposure (Static + Proxy only) -->
              <div class="sites-route-group" id="sites-route-group">
                <div class="sites-field-row">
                  <label class="sites-field">
                    <span>Route Mode</span>
                    <select id="site-f-routemode">
                      <option value="port">Dedicated HTTPS Port (recommended)</option>
                      <option value="path">Subpath on :443 (/sites/&lt;slug&gt;)</option>
                    </select>
                  </label>
                  <label class="sites-field" id="site-f-port-wrap">
                    <span>HTTPS Port (blank = auto)</span>
                    <input type="number" id="site-f-httpsport" min="1" max="65535" placeholder="8500" />
                  </label>
                  <label class="sites-field hidden" id="site-f-path-wrap">
                    <span>Mount Path</span>
                    <input type="text" id="site-f-mountpath" placeholder="/sites/my-site" />
                  </label>
                </div>
                <div class="sites-field-row sites-exposure-row">
                  <label class="sites-check-row">
                    <input type="checkbox" id="site-f-pinned" />
                    <span>Pin to top of Sites</span>
                  </label>
                  <label class="sites-check-row sites-funnel-check">
                    <input type="checkbox" id="site-f-funnel" />
                    <span>Public Funnel (exposes to internet on :443 / :8443 / :10000)</span>
                  </label>
                </div>
              </div>

              <div class="sites-form-foot">
                <button type="button" class="btn-ghost btn-xs" id="sites-form-cancel">Cancel</button>
                <button type="submit" class="btn-primary btn-xs" id="sites-form-submit">Deploy Site</button>
              </div>
            </form>
          </section>

          <!-- Filter Bar -->
          <div class="sites-toolbar">
            <div class="sites-filters" role="tablist" aria-label="Filter sites">
              <button type="button" class="sites-filter-pill active" data-filter="all">All</button>
              <button type="button" class="sites-filter-pill" data-filter="managed">Managed</button>
              <button type="button" class="sites-filter-pill" data-filter="pinned">Pinned</button>
              <button type="button" class="sites-filter-pill" data-filter="discovered">Discovered</button>
            </div>
            <input type="search" class="sites-search" id="sites-search" placeholder="Filter by name, port, or URL…" aria-label="Filter sites" />
          </div>

          <!-- Split Stage: List + optional Inline Preview / Logs -->
          <div class="sites-stage" id="sites-stage">
            <div class="sites-list" id="sites-list"></div>

            <!-- Inline Preview / Logs Drawer -->
            <div class="sites-detail hidden" id="sites-detail">
              <div class="sites-detail-head">
                <div class="sites-detail-meta">
                  <strong id="sites-detail-title">Preview</strong>
                  <span class="sites-detail-url" id="sites-detail-url"></span>
                </div>
                <div class="sites-detail-controls">
                  <div class="sites-vp-group" id="sites-vp-group">
                    <button type="button" class="sites-vp-btn active" data-vp="desktop" title="Desktop viewport">Desktop</button>
                    <button type="button" class="sites-vp-btn" data-vp="tablet" title="Tablet viewport">Tablet</button>
                    <button type="button" class="sites-vp-btn" data-vp="mobile" title="Mobile viewport">Mobile</button>
                  </div>
                  <button type="button" class="btn-ghost btn-xs" id="sites-detail-reload" title="Reload">Reload</button>
                  <button type="button" class="btn-ghost btn-xs" id="sites-detail-dock" title="Dock side-by-side with chat">Dock</button>
                  <button type="button" class="btn-ghost btn-xs" id="sites-detail-open" title="Open in system browser">Browser ↗</button>
                  <button type="button" class="icon-btn" id="sites-detail-close" aria-label="Close preview">×</button>
                </div>
              </div>
              <div class="sites-preview-frame-wrap" id="sites-preview-wrap">
                <iframe
                  id="sites-preview-iframe"
                  class="sites-preview-iframe"
                  sandbox="allow-scripts allow-forms allow-same-origin allow-popups allow-downloads"
                  referrerpolicy="no-referrer"
                  title="Tailscale Site Preview"
                ></iframe>
              </div>
              <div class="sites-logs-wrap hidden" id="sites-logs-wrap">
                <pre class="sites-logs-pre" id="sites-logs-pre"></pre>
              </div>
            </div>
          </div>
        </div>
      </div>
    `;
    document.body.appendChild(backdrop);

    // ---- Sidebar Nav Button ----
    const navBtn = document.createElement('button');
    navBtn.type = 'button';
    navBtn.className = 'peers-nav-btn';
    navBtn.id = 'sites-nav-btn';
    navBtn.title = 'Tailscale Sites — host, preview & manage tailnet web apps (Ctrl+Shift+S)';
    navBtn.innerHTML = `
      <svg viewBox="0 0 16 16" width="14" height="14" aria-hidden="true">
        <circle cx="8" cy="8" r="6" fill="none" stroke="currentColor" stroke-width="1.35"/>
        <ellipse cx="8" cy="8" rx="2.8" ry="6" fill="none" stroke="currentColor" stroke-width="1.2"/>
        <path d="M2.2 8h11.6M3.2 5h9.6M3.2 11h9.6" fill="none" stroke="currentColor" stroke-width="1.15"/>
      </svg>
      <span class="nav-lbl">Sites</span>
      <span class="nav-badge ok hidden" id="sites-nav-badge">0</span>`;
    navBtn.addEventListener('click', () => open());
    const sidebarBottom = document.querySelector('.sidebar-bottom .nav')?.parentElement
      || document.querySelector('.sidebar-bottom');
    const peersBtn = document.getElementById('peers-nav-btn');
    if (sidebarBottom) {
      if (peersBtn && peersBtn.parentElement === sidebarBottom) {
        sidebarBottom.insertBefore(navBtn, peersBtn.nextSibling);
      } else {
        sidebarBottom.insertBefore(navBtn, sidebarBottom.firstChild);
      }
    }

    // ---- Element Refs ----
    const $id = (id) => backdrop.querySelector(`#${id}`);
    const badgeEl = navBtn.querySelector('#sites-nav-badge');
    const tsPillEl = $id('sites-ts-pill');
    const headSubEl = $id('sites-head-sub');
    const errBox = $id('sites-error');
    const errTxt = $id('sites-error-text');
    const infoBox = $id('sites-info');
    const infoTxt = $id('sites-info-text');
    const formCard = $id('sites-form-card');
    const formEl = $id('sites-create-form');
    const routeGroup = $id('sites-route-group');
    const stageEl = $id('sites-stage');
    const listEl = $id('sites-list');
    const detailEl = $id('sites-detail');
    const detailTitleEl = $id('sites-detail-title');
    const detailUrlEl = $id('sites-detail-url');
    const previewWrap = $id('sites-preview-wrap');
    const previewIframe = $id('sites-preview-iframe');
    const logsWrap = $id('sites-logs-wrap');
    const logsPre = $id('sites-logs-pre');
    const vpGroup = $id('sites-vp-group');
    const dockBtn = $id('sites-detail-dock');
    const openBtn = $id('sites-detail-open');
    const reloadBtn = $id('sites-detail-reload');

    let infoTimer = null;
    function showError(msg) {
      errTxt.textContent = String(msg || 'Request failed');
      errBox.classList.remove('hidden');
    }
    function clearError() {
      errBox.classList.add('hidden');
    }
    function showInfo(msg) {
      infoTxt.textContent = String(msg || '');
      infoBox.classList.remove('hidden');
      clearTimeout(infoTimer);
      infoTimer = setTimeout(() => infoBox.classList.add('hidden'), 3500);
    }

    async function apiJson(path, opts, { silent = false } = {}) {
      let resp;
      try {
        resp = await host.apiFetch(path, opts);
      } catch (err) {
        const msg = err?.message || 'Network error contacting Modesty gateway';
        if (!silent) showError(msg);
        throw new Error(msg);
      }
      const text = await resp.text();
      let data = null;
      if (text) {
        try { data = JSON.parse(text); } catch (_) {}
      }
      if (!resp.ok || (data && data.ok === false)) {
        const msg = data?.error || (text && text.length < 240 ? text : `HTTP ${resp.status}`);
        if (!silent) showError(msg);
        throw new Error(msg);
      }
      return data || {};
    }

    function setFormMode(mode) {
      state.formMode = mode;
      if (!mode) {
        formCard.classList.add('hidden');
        return;
      }
      formCard.classList.remove('hidden');
      backdrop.querySelectorAll('.sites-tab-btn').forEach((btn) => {
        btn.classList.toggle('active', btn.dataset.formMode === mode);
      });
      backdrop.querySelectorAll('.sites-mode-group').forEach((g) => {
        g.classList.toggle('hidden', g.dataset.mode !== mode);
      });
      routeGroup.classList.toggle('hidden', mode === 'external');
      const submitBtn = $id('sites-form-submit');
      if (mode === 'external') submitBtn.textContent = 'Pin Site';
      else if (mode === 'proxy') submitBtn.textContent = 'Start & Host App';
      else submitBtn.textContent = 'Deploy Static Site';
      $id('site-f-httpsport').placeholder = String(state.nextPort || 8500);
      setTimeout(() => $id('site-f-slug')?.focus(), 30);
    }

    function updateRouteModeFields() {
      const rm = $id('site-f-routemode').value;
      $id('site-f-port-wrap').classList.toggle('hidden', rm === 'path');
      $id('site-f-path-wrap').classList.toggle('hidden', rm !== 'path');
    }

    function updateBadge() {
      const liveCount = state.sites.filter((s) => s.serving).length;
      if (liveCount > 0) {
        badgeEl.textContent = String(liveCount);
        badgeEl.classList.remove('hidden');
      } else {
        badgeEl.classList.add('hidden');
      }
    }

    function renderHeader() {
      const ts = state.tailscale;
      if (!ts) {
        tsPillEl.textContent = 'Checking…';
        tsPillEl.className = 'sites-ts-pill';
        return;
      }
      if (ts.online) {
        tsPillEl.textContent = `● ${ts.dns_name || ts.hostname || 'Tailscale Online'}`;
        tsPillEl.className = 'sites-ts-pill online';
        const sub = [
          ts.tailnet_name ? `Tailnet ${ts.tailnet_name}` : null,
          `Next free port :${state.nextPort}`,
          ts.funnel_capable ? 'Funnel ready' : 'Tailnet-only',
        ].filter(Boolean).join(' · ');
        headSubEl.textContent = sub;
      } else {
        tsPillEl.textContent = ts.available ? '○ Tailscale Offline' : '○ Tailscale Not Found';
        tsPillEl.className = 'sites-ts-pill offline';
        headSubEl.textContent = ts.error || 'Start Tailscale on this host to serve sites';
      }
    }

    function filteredSites() {
      const q = state.search.trim().toLowerCase();
      return state.sites.filter((s) => {
        if (state.filter === 'managed' && s.source !== 'managed') return false;
        if (state.filter === 'pinned' && !s.pinned && s.source !== 'pinned') return false;
        if (state.filter === 'discovered' && s.source !== 'discovered') return false;
        if (!q) return true;
        const hay = `${s.id} ${s.name} ${s.description} ${s.url} ${s.https_port || ''} ${s.live_target || ''}`.toLowerCase();
        return hay.includes(q);
      });
    }

    function renderSiteCard(s) {
      const activePreview = state.previewSite && state.previewSite.id === s.id;
      const statusCls = !s.serving
        ? 'stopped'
        : (s.process && (s.process.state === 'crashed' || s.process.state === 'restarting'))
          ? 'warn'
          : 'live';
      const statusLbl = s.source === 'pinned'
        ? 'Pinned'
        : s.serving
          ? 'Live'
          : 'Stopped';
      const kindLbl = s.has_command ? 'Supervised' : (s.kind || 'static');
      const expBadge = s.exposure === 'funnel'
        ? '<span class="sites-tag funnel">Funnel · Public</span>'
        : '<span class="sites-tag tailnet">Tailnet</span>';
      const srcBadge = `<span class="sites-tag src-${escA(s.source)}">${esc(s.source)}</span>`;
      const procHtml = s.process
        ? `<div class="sites-proc-line">Process: <strong>${esc(s.process.state)}</strong>${s.process.pid ? ` · pid ${esc(s.process.pid)}` : ''}${s.process.restarts ? ` · restarts ${esc(s.process.restarts)}` : ''}${s.process.last_error ? ` · <span class="sites-proc-err">${esc(s.process.last_error)}</span>` : ''}</div>`
        : '';
      const targetLine = s.source_dir
        ? `<div class="sites-target-line" title="${escA(s.source_dir)}">Dir: <code>${esc(s.source_dir)}</code></div>`
        : s.upstream_url
          ? `<div class="sites-target-line">Proxy: <code>${esc(s.upstream_url)}</code></div>`
          : '';

      const controls = [];
      if (isSafeHttpUrl(s.url)) {
        controls.push(`<button type="button" class="btn-primary btn-xs" data-act="preview" data-id="${escA(s.id)}">Preview</button>`);
        controls.push(`<button type="button" class="btn-ghost btn-xs" data-act="dock" data-id="${escA(s.id)}" title="Open side-by-side with chat">Dock</button>`);
        controls.push(`<button type="button" class="btn-ghost btn-xs" data-act="open" data-id="${escA(s.id)}">Browser ↗</button>`);
        controls.push(`<button type="button" class="btn-ghost btn-xs" data-act="copy" data-id="${escA(s.id)}">Copy URL</button>`);
      }
      if (s.source === 'managed') {
        if (s.serving) {
          controls.push(`<button type="button" class="btn-ghost btn-xs" data-act="stop" data-id="${escA(s.id)}">Stop</button>`);
          controls.push(`<button type="button" class="btn-ghost btn-xs" data-act="restart" data-id="${escA(s.id)}">Restart</button>`);
        } else {
          controls.push(`<button type="button" class="btn-ghost btn-xs" data-act="start" data-id="${escA(s.id)}">Start</button>`);
        }
        if (s.has_command) {
          controls.push(`<button type="button" class="btn-ghost btn-xs" data-act="logs" data-id="${escA(s.id)}">Logs</button>`);
        }
      }
      if (s.source === 'discovered') {
        controls.push(`<button type="button" class="btn-ghost btn-xs" data-act="adopt" data-id="${escA(s.id)}">Label &amp; Save</button>`);
      }
      if (s.source === 'managed' || s.source === 'pinned') {
        controls.push(`<button type="button" class="btn-ghost btn-xs" data-act="pin-toggle" data-id="${escA(s.id)}" title="${s.pinned ? 'Unpin' : 'Pin to top'}">${s.pinned ? '★' : '☆'}</button>`);
        controls.push(`<button type="button" class="btn-ghost btn-xs sites-danger-btn" data-act="remove" data-id="${escA(s.id)}">Remove</button>`);
      }

      return `
        <article class="sites-card ${activePreview ? 'selected' : ''}" data-site-id="${escA(s.id)}">
          <div class="sites-card-top">
            <div class="sites-card-title-wrap">
              <span class="sites-led ${statusCls}" title="${escA(statusLbl)}"></span>
              <span class="sites-card-name">${esc(s.name)}</span>
              <span class="sites-card-slug">${esc(s.id)}</span>
            </div>
            <div class="sites-card-tags">
              ${srcBadge}
              <span class="sites-tag kind">${esc(kindLbl)}</span>
              ${expBadge}
            </div>
          </div>
          ${s.description ? `<div class="sites-card-desc">${esc(s.description)}</div>` : ''}
          <div class="sites-card-url-row">
            <a class="sites-card-url" href="${escA(s.url)}" data-act="open" data-id="${escA(s.id)}">${esc(s.url)}</a>
          </div>
          ${targetLine}
          ${procHtml}
          <div class="sites-card-actions">${controls.join('')}</div>
        </article>`;
    }

    function renderList() {
      const items = filteredSites();
      if (!items.length) {
        listEl.innerHTML = `
          <div class="sites-empty">
            <div class="sites-empty-title">No Tailscale sites match this view</div>
            <div class="sites-empty-sub">Click <strong>+ New Site</strong> to publish a static folder or local web app, or ask Modesty in chat to build and host a site on Tailscale.</div>
          </div>`;
        return;
      }
      listEl.innerHTML = items.map(renderSiteCard).join('');
    }

    function applyViewportClass() {
      previewWrap.classList.remove('vp-desktop', 'vp-tablet', 'vp-mobile');
      previewWrap.classList.add(`vp-${state.previewViewport}`);
      vpGroup.querySelectorAll('.sites-vp-btn').forEach((b) => {
        b.classList.toggle('active', b.dataset.vp === state.previewViewport);
      });
    }

    function openPreview(site) {
      if (!site || !isSafeHttpUrl(site.url)) return;
      state.logsSite = null;
      state.previewSite = site;
      stageEl.classList.add('has-detail');
      detailEl.classList.remove('hidden');
      previewWrap.classList.remove('hidden');
      logsWrap.classList.add('hidden');
      vpGroup.classList.remove('hidden');
      dockBtn.classList.remove('hidden');
      openBtn.classList.remove('hidden');
      detailTitleEl.textContent = site.name || site.id;
      detailUrlEl.textContent = site.url;
      applyViewportClass();
      if (previewIframe.src !== site.url) {
        previewIframe.src = site.url;
      }
      renderList();
    }

    async function openLogs(site) {
      if (!site) return;
      state.previewSite = null;
      state.logsSite = site;
      stageEl.classList.add('has-detail');
      detailEl.classList.remove('hidden');
      previewWrap.classList.add('hidden');
      logsWrap.classList.remove('hidden');
      vpGroup.classList.add('hidden');
      dockBtn.classList.add('hidden');
      openBtn.classList.toggle('hidden', !isSafeHttpUrl(site.url));
      detailTitleEl.textContent = `${site.name || site.id} · Logs`;
      detailUrlEl.textContent = site.command || '';
      logsPre.textContent = 'Loading logs…';
      try {
        const res = await apiJson(`/api/sites/${encodeURIComponent(site.id)}/logs?lines=200`);
        state.logsData = res;
        const lines = Array.isArray(res.lines) ? res.lines : [];
        logsPre.textContent = lines.length
          ? lines.join('\n')
          : `(No output captured yet. Log file: ${res.log_path || 'n/a'})`;
        logsPre.scrollTop = logsPre.scrollHeight;
      } catch (_) {}
      renderList();
    }

    function closeDetail() {
      state.previewSite = null;
      state.logsSite = null;
      previewIframe.src = 'about:blank';
      detailEl.classList.add('hidden');
      stageEl.classList.remove('has-detail');
      renderList();
    }

    function dockSiteInInspector(site) {
      if (!site || !isSafeHttpUrl(site.url)) return;
      state.dockedSite = site;
      const inspector = document.getElementById('split-inspector');
      const body = document.getElementById('split-inspector-body');
      const title = document.querySelector('.split-inspector-title');
      if (!inspector || !body) {
        openPreview(site);
        return;
      }
      close();
      inspector.classList.remove('hidden');
      document.getElementById('split-toggle-btn')?.setAttribute('aria-pressed', 'true');
      if (title) title.textContent = `Site · ${site.name || site.id}`;
      body.innerHTML = `
        <div class="sites-docked-shell">
          <div class="sites-docked-bar">
            <span class="sites-docked-url" title="${escA(site.url)}">${esc(site.url)}</span>
            <button type="button" class="btn-ghost btn-xs" id="sites-dock-reload">Reload</button>
            <button type="button" class="btn-ghost btn-xs" id="sites-dock-browser">Browser ↗</button>
            <button type="button" class="btn-ghost btn-xs" id="sites-dock-all">All Sites</button>
          </div>
          <iframe
            id="sites-dock-iframe"
            class="sites-docked-iframe"
            src="${escA(site.url)}"
            sandbox="allow-scripts allow-forms allow-same-origin allow-popups allow-downloads"
            referrerpolicy="no-referrer"
            title="${escA(site.name || site.id)}"
          ></iframe>
        </div>`;
      body.querySelector('#sites-dock-reload')?.addEventListener('click', () => {
        const f = body.querySelector('#sites-dock-iframe');
        if (f) f.src = site.url;
      });
      body.querySelector('#sites-dock-browser')?.addEventListener('click', () => openExternalUrl(site.url));
      body.querySelector('#sites-dock-all')?.addEventListener('click', () => open());
    }

    async function refresh({ silent = false } = {}) {
      if (state.refreshInFlight) return;
      state.refreshInFlight = true;
      try {
        const data = await apiJson('/api/sites', undefined, { silent });
        state.tailscale = data.tailscale || null;
        state.nextPort = Number(data.next_port || 8500);
        state.sites = Array.isArray(data.sites) ? data.sites : [];
        updateBadge();
        if (state.open) {
          renderHeader();
          renderList();
        }
      } catch (_) {
        // Error banner handled by apiJson unless silent
      } finally {
        state.refreshInFlight = false;
      }
    }

    function findSite(id) {
      return state.sites.find((s) => s.id === id) || null;
    }

    // ---- Event Wiring ----
    $id('sites-error-dismiss').addEventListener('click', clearError);
    $id('sites-close-btn').addEventListener('click', close);
    $id('sites-refresh-btn').addEventListener('click', () => refresh());
    $id('sites-new-btn').addEventListener('click', () => setFormMode('static'));
    $id('sites-pin-btn').addEventListener('click', () => setFormMode('external'));
    $id('sites-form-close').addEventListener('click', () => setFormMode(null));
    $id('sites-form-cancel').addEventListener('click', () => setFormMode(null));
    $id('site-f-routemode').addEventListener('change', updateRouteModeFields);

    backdrop.querySelectorAll('.sites-tab-btn').forEach((btn) => {
      btn.addEventListener('click', () => setFormMode(btn.dataset.formMode));
    });

    backdrop.querySelectorAll('.sites-filter-pill').forEach((pill) => {
      pill.addEventListener('click', () => {
        state.filter = pill.dataset.filter || 'all';
        backdrop.querySelectorAll('.sites-filter-pill').forEach((p) => {
          p.classList.toggle('active', p === pill);
        });
        renderList();
      });
    });

    $id('sites-search').addEventListener('input', (ev) => {
      state.search = ev.target.value || '';
      renderList();
    });

    vpGroup.querySelectorAll('.sites-vp-btn').forEach((b) => {
      b.addEventListener('click', () => {
        state.previewViewport = b.dataset.vp || 'desktop';
        applyViewportClass();
      });
    });

    $id('sites-detail-close').addEventListener('click', closeDetail);
    reloadBtn.addEventListener('click', () => {
      if (state.logsSite) openLogs(state.logsSite);
      else if (state.previewSite) previewIframe.src = state.previewSite.url;
    });
    openBtn.addEventListener('click', () => {
      const s = state.previewSite || state.logsSite;
      if (s) openExternalUrl(s.url);
    });
    dockBtn.addEventListener('click', () => {
      if (state.previewSite) dockSiteInInspector(state.previewSite);
    });

    backdrop.addEventListener('click', (ev) => {
      if (ev.target === backdrop) close();
    });

    // Card actions
    listEl.addEventListener('click', async (ev) => {
      const btn = ev.target.closest('[data-act]');
      if (!btn) return;
      ev.preventDefault();
      const act = btn.dataset.act;
      const id = btn.dataset.id;
      const site = findSite(id);
      if (!site) return;

      clearError();
      if (act === 'preview') {
        openPreview(site);
      } else if (act === 'dock') {
        dockSiteInInspector(site);
      } else if (act === 'open') {
        openExternalUrl(site.url);
      } else if (act === 'copy') {
        if (await copyText(site.url)) showInfo(`Copied ${site.url}`);
      } else if (act === 'logs') {
        await openLogs(site);
      } else if (act === 'start' || act === 'stop' || act === 'restart') {
        btn.disabled = true;
        try {
          await apiJson(`/api/sites/${encodeURIComponent(id)}/${act}`, { method: 'POST', body: '{}' });
          showInfo(`${site.name}: ${act} complete`);
          await refresh({ silent: true });
        } finally {
          btn.disabled = false;
        }
      } else if (act === 'pin-toggle') {
        await apiJson(`/api/sites/${encodeURIComponent(id)}`, {
          method: 'PATCH',
          body: JSON.stringify({ pinned: !site.pinned }),
        });
        await refresh({ silent: true });
      } else if (act === 'adopt') {
        const defaultSlug = site.id.replace(/^ts-/, 'site-');
        const slug = window.prompt('Save this discovered route with slug:', defaultSlug);
        if (!slug) return;
        const name = window.prompt('Friendly display name:', site.name) || slug;
        await apiJson('/api/sites/adopt', {
          method: 'POST',
          body: JSON.stringify({
            https_port: site.https_port,
            mount_path: site.mount_path || '/',
            slug: slug.trim(),
            name: name.trim(),
            pinned: true,
          }),
        });
        showInfo(`Saved "${name}"`);
        await refresh({ silent: true });
      } else if (act === 'remove') {
        const ok = window.confirm(`Remove "${site.name}" (${site.id}) from Modesty Sites and turn off its Tailscale serve route?`);
        if (!ok) return;
        let delFiles = false;
        if (site.kind === 'static' && site.source_dir && site.source_dir.includes('/sites/')) {
          delFiles = window.confirm(`Also delete managed files in ${site.source_dir}?`);
        }
        await apiJson(`/api/sites/${encodeURIComponent(id)}?delete_files=${delFiles}`, {
          method: 'DELETE',
        });
        if (state.previewSite?.id === id || state.logsSite?.id === id) closeDetail();
        showInfo(`Removed ${site.name}`);
        await refresh({ silent: true });
      }
    });

    // Form submit
    formEl.addEventListener('submit', async (ev) => {
      ev.preventDefault();
      clearError();
      const mode = state.formMode || 'static';
      const slug = $id('site-f-slug').value.trim();
      const name = $id('site-f-name').value.trim();
      const description = $id('site-f-desc').value.trim();
      const payload = {
        slug,
        name: name || undefined,
        description: description || undefined,
        kind: mode,
      };

      if (mode === 'external') {
        payload.external_url = $id('site-f-exturl').value.trim();
        payload.pinned = true;
      } else {
        const routeMode = $id('site-f-routemode').value;
        payload.route_mode = routeMode;
        const portVal = Number($id('site-f-httpsport').value);
        if (routeMode === 'port' && Number.isFinite(portVal) && portVal > 0) {
          payload.https_port = portVal;
        }
        if (routeMode === 'path') {
          const mp = $id('site-f-mountpath').value.trim();
          if (mp) payload.mount_path = mp;
        }
        const funnel = Boolean($id('site-f-funnel').checked);
        payload.exposure = funnel ? 'funnel' : 'tailnet';
        payload.confirm_funnel = funnel;
        payload.pinned = Boolean($id('site-f-pinned').checked);

        if (mode === 'static') {
          const dir = $id('site-f-dir').value.trim();
          const html = $id('site-f-html').value;
          if (dir) payload.source_dir = dir;
          if (html && html.trim()) payload.html = html;
        } else if (mode === 'proxy') {
          const up = $id('site-f-upstream').value.trim();
          if (/^\d+$/.test(up)) payload.local_port = Number(up);
          else if (up) payload.upstream_url = up;
          const cmd = $id('site-f-cmd').value.trim();
          const cwd = $id('site-f-cwd').value.trim();
          if (cmd) payload.command = cmd;
          if (cwd) payload.cwd = cwd;
          payload.auto_start = Boolean($id('site-f-autostart').checked);
        }
      }

      const submitBtn = $id('sites-form-submit');
      submitBtn.disabled = true;
      try {
        const res = await apiJson('/api/sites', {
          method: 'POST',
          body: JSON.stringify(payload),
        });
        formEl.reset();
        setFormMode(null);
        await refresh({ silent: true });
        if (res.site) {
          showInfo(`Hosted ${res.site.name} at ${res.site.url}`);
          if (isSafeHttpUrl(res.site.url)) openPreview(res.site);
        }
      } finally {
        submitBtn.disabled = false;
      }
    });

    function open(initialMode) {
      state.open = true;
      backdrop.classList.remove('hidden');
      navBtn.classList.add('active');
      clearError();
      if (initialMode) setFormMode(initialMode);
      renderHeader();
      renderList();
      refresh();
      clearInterval(state.pollTimer);
      state.pollTimer = setInterval(() => {
        if (state.open) refresh({ silent: true });
      }, 6000);
    }

    function close() {
      state.open = false;
      backdrop.classList.add('hidden');
      navBtn.classList.remove('active');
      clearInterval(state.pollTimer);
      state.pollTimer = null;
    }

    // Keyboard shortcut Ctrl+Shift+S
    document.addEventListener('keydown', (ev) => {
      if ((ev.ctrlKey || ev.metaKey) && ev.shiftKey && ev.key.toLowerCase() === 's') {
        ev.preventDefault();
        if (state.open) close();
        else open();
      }
    });

    // Background badge refresh on startup + gentle 30s cadence
    setTimeout(() => refresh({ silent: true }), 1200);
    setInterval(() => {
      if (!state.open) refresh({ silent: true });
    }, 30000);

    window.StudioModules.SitesPanel = {
      open,
      close,
      isOpen: () => state.open,
      refresh,
      getSites: () => state.sites.slice(),
      openPreview: (siteOrId) => {
        const s = typeof siteOrId === 'string' ? findSite(siteOrId) : siteOrId;
        open();
        if (s) openPreview(s);
      },
      dockSite: (siteOrId) => {
        const s = typeof siteOrId === 'string' ? findSite(siteOrId) : siteOrId;
        if (s) dockSiteInInspector(s);
      },
    };
  }

  window.StudioModules.SitesPanel = { init };
})();
