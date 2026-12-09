/* ==========================================================================
   Modesty Updates Panel — Launch Auto-Check Banner + Settings Updater
   Zero-build classic script (works on Electron file:// & gateway http://)
   ========================================================================== */
(function () {
  'use strict';

  const DISMISS_KEY = 'modesty_dismissed_update_sig';
  const CHANNEL_KEY = 'modesty_update_channel';

  const state = {
    host: null,
    desktopVersion: '0.1.0',
    desktopPlatform: 'desktop',
    serverPlatform: 'server',
    serverVersion: '—',
    channel: 'stable',
    checking: false,
    installing: false,
    desktopCheck: null,
    serverCheck: null,
    lastError: '',
    lastCheckedAt: null,
  };

  function $(sel) {
    return document.querySelector(sel);
  }

  function esc(s) {
    return String(s == null ? '' : s)
      .replace(/&/g, '&amp;')
      .replace(/</g, '&lt;')
      .replace(/>/g, '&gt;')
      .replace(/"/g, '&quot;')
      .replace(/'/g, '&#39;');
  }

  function formatBytes(n) {
    const num = Number(n || 0);
    if (!Number.isFinite(num) || num <= 0) return '';
    if (num >= 1024 * 1024) return `${(num / (1024 * 1024)).toFixed(1)} MB`;
    if (num >= 1024) return `${(num / 1024).toFixed(0)} KB`;
    return `${num} B`;
  }

  function activeUpdates() {
    const out = [];
    if (state.desktopCheck?.update_available && state.desktopCheck?.latest) {
      out.push({ kind: 'desktop', label: 'Desktop', latest: state.desktopCheck.latest });
    }
    if (state.serverCheck?.update_available && state.serverCheck?.latest) {
      out.push({ kind: 'server', label: 'Server', latest: state.serverCheck.latest });
    }
    return out;
  }

  function updateSignature(items) {
    return items.map((i) => `${i.kind}:${i.latest.version}:${i.latest.channel || 'stable'}`).join('|');
  }

  function renderBanner() {
    const banner = $('#update-available-banner');
    const badge = $('#sidebar-update-badge');
    const items = activeUpdates();

    if (badge) {
      badge.textContent = String(items.length || 1);
      badge.classList.toggle('hidden', items.length === 0);
    }

    if (!banner) return;
    const sig = updateSignature(items);
    const dismissed = localStorage.getItem(DISMISS_KEY) || '';
    if (items.length === 0 || (sig && sig === dismissed)) {
      banner.classList.add('hidden');
      banner.innerHTML = '';
      return;
    }

    const primary = items[0];
    const summary = items.map((i) => `${i.label} v${i.latest.version}`).join(' · ');
    const notes = primary.latest.release_notes
      ? ` — ${primary.latest.release_notes.split('\n')[0].slice(0, 120)}`
      : '';

    banner.innerHTML = `
      <span class="upd-banner-dot" aria-hidden="true"></span>
      <span class="upd-banner-text"><strong>Update available:</strong> ${esc(summary)}${esc(notes)}</span>
      <button type="button" class="btn-primary upd-banner-btn" id="upd-banner-install">Install Update</button>
      <button type="button" class="btn-ghost upd-banner-btn" id="upd-banner-details">Details</button>
      <button type="button" class="icon-btn upd-banner-dismiss" id="upd-banner-dismiss" title="Dismiss" aria-label="Dismiss update banner">✕</button>
    `;
    banner.classList.remove('hidden');

    $('#upd-banner-install')?.addEventListener('click', () => installUpdate(primary.kind, primary.latest));
    $('#upd-banner-details')?.addEventListener('click', () => {
      state.host?.switchView?.('settings');
      document.getElementById('updates-settings-card')?.scrollIntoView({ behavior: 'smooth', block: 'center' });
    });
    $('#upd-banner-dismiss')?.addEventListener('click', () => {
      try { localStorage.setItem(DISMISS_KEY, sig); } catch {}
      banner.classList.add('hidden');
    });
  }

  function renderSettingsCard() {
    const dVer = $('#upd-desktop-ver');
    const sVer = $('#upd-server-ver');
    const pill = $('#upd-status-pill');
    const detail = $('#upd-detail-box');
    const checkBtn = $('#upd-check-btn');
    const desktopBtn = $('#upd-install-desktop-btn');
    const serverBtn = $('#upd-install-server-btn');

    if (dVer) dVer.textContent = `v${state.desktopVersion}`;
    if (sVer) sVer.textContent = state.serverVersion.startsWith('v') || state.serverVersion === '—'
      ? state.serverVersion
      : `v${state.serverVersion}`;
    if (checkBtn) {
      checkBtn.disabled = state.checking || state.installing;
      checkBtn.textContent = state.checking ? 'Checking…' : 'Check for Updates';
    }

    const items = activeUpdates();
    if (pill) {
      pill.className = 'updates-status-pill';
      if (state.checking) {
        pill.textContent = 'Checking…';
      } else if (state.lastError) {
        pill.textContent = 'Check failed';
        pill.classList.add('err');
      } else if (items.length > 0) {
        pill.textContent = `${items.length} update${items.length > 1 ? 's' : ''} available`;
        pill.classList.add('avail');
      } else if (state.lastCheckedAt) {
        pill.textContent = 'Up to date';
        pill.classList.add('ok');
      } else {
        pill.textContent = 'Not checked';
      }
    }

    if (desktopBtn) {
      const hasDesk = Boolean(state.desktopCheck?.update_available && state.desktopCheck?.latest);
      desktopBtn.classList.toggle('hidden', !hasDesk);
      desktopBtn.disabled = state.installing;
      if (hasDesk) {
        desktopBtn.textContent = `Install Desktop v${state.desktopCheck.latest.version}`;
      }
    }
    if (serverBtn) {
      const hasSrv = Boolean(state.serverCheck?.update_available && state.serverCheck?.latest);
      serverBtn.classList.toggle('hidden', !hasSrv);
      serverBtn.disabled = state.installing;
      if (hasSrv) {
        serverBtn.textContent = `Install Server v${state.serverCheck.latest.version}`;
      }
    }

    if (detail) {
      if (state.lastError) {
        detail.innerHTML = `<div class="upd-err">${esc(state.lastError)}</div>`;
        detail.classList.remove('hidden');
      } else if (items.length > 0) {
        detail.innerHTML = items.map(({ label, latest }) => {
          const sizeStr = formatBytes(latest.bytes);
          const shaShort = latest.sha256 ? `SHA-256 ${latest.sha256.slice(0, 12)}…` : '';
          const meta = [latest.channel, sizeStr, shaShort].filter(Boolean).join(' · ');
          return `
            <div class="upd-release-row">
              <div class="upd-release-head">
                <strong>${esc(label)} v${esc(latest.version)}</strong>
                <span class="upd-release-meta">${esc(meta)}</span>
              </div>
              ${latest.release_notes ? `<div class="upd-release-notes">${esc(latest.release_notes)}</div>` : ''}
            </div>
          `;
        }).join('');
        detail.classList.remove('hidden');
      } else if (state.lastCheckedAt) {
        detail.innerHTML = `<div class="upd-ok-note">All Modesty components are up to date on the <strong>${esc(state.channel)}</strong> channel.</div>`;
        detail.classList.remove('hidden');
      } else {
        detail.classList.add('hidden');
        detail.innerHTML = '';
      }
    }
  }

  async function checkForUpdates(opts = {}) {
    if (state.checking) return;
    state.checking = true;
    state.lastError = '';
    renderSettingsCard();
    try {
      const api = state.host?.api;
      if (!api) throw new Error('Gateway API not ready');
      const ch = encodeURIComponent(state.channel);

      const deskParams = new URLSearchParams({
        platform: state.desktopPlatform,
        current_version: state.desktopVersion,
        channel: state.channel,
      });
      const deskRes = await api(`/api/updates/check?${deskParams.toString()}`);
      state.desktopCheck = deskRes;
      if (deskRes?.server_version) {
        state.serverVersion = String(deskRes.server_version);
      }

      const srvParams = new URLSearchParams({
        platform: state.serverPlatform,
        current_version: state.serverVersion === '—' ? '0.1.0' : state.serverVersion,
        channel: state.channel,
      });
      const srvRes = await api(`/api/updates/check?${srvParams.toString()}`);
      state.serverCheck = srvRes;
      state.lastCheckedAt = new Date();

      if (opts.manual) {
        const items = activeUpdates();
        if (items.length > 0) {
          try { localStorage.removeItem(DISMISS_KEY); } catch {}
          state.host?.showToast?.(`Update available: ${items.map((i) => `${i.label} v${i.latest.version}`).join(', ')}`);
        } else {
          state.host?.showToast?.('Modesty is up to date.');
        }
      }
    } catch (err) {
      state.lastError = err?.message || String(err);
      if (opts.manual) {
        state.host?.showToast?.(`Update check failed: ${state.lastError}`, 'error');
      }
    } finally {
      state.checking = false;
      renderBanner();
      renderSettingsCard();
    }
  }

  async function installUpdate(kind, latest) {
    if (state.installing || !latest) return;
    const progressWrap = $('#upd-progress-wrap');
    const progressFill = $('#upd-progress-fill');
    const progressLbl = $('#upd-progress-lbl');
    const relaunchBtn = $('#upd-relaunch-btn');

    if (!window.modestyDesktop?.installUpdate) {
      // Browser fallback (non-Electron web UI)
      const targetUrl = latest.download_path || latest.install_url;
      if (targetUrl) {
        window.open(targetUrl, '_blank', 'noopener,noreferrer');
        state.host?.showToast?.(`Started download for v${latest.version}`);
      }
      return;
    }

    state.installing = true;
    renderSettingsCard();
    if (progressWrap) progressWrap.classList.remove('hidden');
    if (progressFill) progressFill.style.width = '8%';
    if (progressLbl) progressLbl.textContent = `Downloading ${kind} v${latest.version}…`;

    try {
      const res = await window.modestyDesktop.installUpdate({
        kind,
        version: latest.version,
        channel: latest.channel || state.channel,
        downloadPath: latest.download_path || '',
        installUrl: latest.install_url || '',
        sha256: latest.sha256 || '',
        filename: latest.filename || '',
      });
      if (!res?.ok) {
        throw new Error(res?.error || 'Update installation failed');
      }
      if (progressFill) progressFill.style.width = '100%';
      if (progressLbl) progressLbl.textContent = res.message || `Updated to v${latest.version}`;
      if (relaunchBtn && res.needsRelaunch) {
        relaunchBtn.classList.remove('hidden');
      }
      state.host?.showToast?.(res.message || `Updated to v${latest.version}`);
    } catch (err) {
      const msg = err?.message || String(err);
      state.lastError = msg;
      if (progressWrap) progressWrap.classList.add('hidden');
      state.host?.showToast?.(`Update failed: ${msg}`, 'error');
    } finally {
      state.installing = false;
      renderSettingsCard();
    }
  }

  async function init(host) {
    state.host = host;
    const savedCh = localStorage.getItem(CHANNEL_KEY);
    if (savedCh === 'canary' || savedCh === 'stable') {
      state.channel = savedCh;
    }

    if (window.modestyDesktop?.getConfig) {
      try {
        const cfg = await window.modestyDesktop.getConfig();
        if (cfg?.appVersion) state.desktopVersion = String(cfg.appVersion);
        if (cfg?.desktopPlatform) state.desktopPlatform = String(cfg.desktopPlatform);
        if (cfg?.serverPlatform) state.serverPlatform = String(cfg.serverPlatform);
      } catch {}
    }

    if (window.modestyDesktop?.onUpdateProgress) {
      window.modestyDesktop.onUpdateProgress((p) => {
        const fill = $('#upd-progress-fill');
        const lbl = $('#upd-progress-lbl');
        if (!p) return;
        const pct = p.totalBytes > 0 ? Math.min(100, Math.round((p.receivedBytes / p.totalBytes) * 100)) : 50;
        if (fill) fill.style.width = `${pct}%`;
        if (lbl) {
          lbl.textContent = p.totalBytes > 0
            ? `Downloading v${p.version}… ${pct}% (${formatBytes(p.receivedBytes)} / ${formatBytes(p.totalBytes)})`
            : `Downloading v${p.version}… ${formatBytes(p.receivedBytes)}`;
        }
      });
    }

    const chSel = $('#upd-channel');
    if (chSel) {
      chSel.value = state.channel;
      chSel.addEventListener('change', () => {
        state.channel = chSel.value === 'canary' ? 'canary' : 'stable';
        try { localStorage.setItem(CHANNEL_KEY, state.channel); } catch {}
        checkForUpdates({ manual: false });
      });
    }

    $('#upd-check-btn')?.addEventListener('click', () => checkForUpdates({ manual: true }));
    $('#upd-install-desktop-btn')?.addEventListener('click', () => {
      if (state.desktopCheck?.latest) installUpdate('desktop', state.desktopCheck.latest);
    });
    $('#upd-install-server-btn')?.addEventListener('click', () => {
      if (state.serverCheck?.latest) installUpdate('server', state.serverCheck.latest);
    });
    $('#upd-relaunch-btn')?.addEventListener('click', () => {
      window.modestyDesktop?.relaunch?.();
    });

    renderSettingsCard();
    setTimeout(() => { checkForUpdates({ manual: false }); }, 1500);
  }

  window.StudioModules = window.StudioModules || {};
  window.StudioModules.UpdatesPanel = {
    init,
    checkForUpdates,
    getState: () => ({ ...state }),
  };
})();
