/* Modesty Peer-to-Peer Agent Messaging Panel (Zero-Build, XSS-Safe)
 * - Sidebar button ("Peers", styled like .nav-item without hijacking switchView)
 * - Stable modal layout so 5s polling never wipes in-progress form inputs
 * - Relay configuration, explicit contact-card generation (auth-fetched SVG + URI),
 *   Add Peer form, pending handshakes (approve/block), active contacts, thread history,
 *   pending outbound drafts (send/reject), and inline Send Message form.
 */
(function () {
  'use strict';

  window.StudioModules = window.StudioModules || {};

  function fmtTime(ts) {
    if (!ts) return '';
    try {
      return new Date(ts * 1000).toLocaleString([], {
        month: 'short', day: 'numeric', hour: '2-digit', minute: '2-digit',
      });
    } catch (_) {
      return '';
    }
  }

  function tierLabel(tier) {
    switch (tier) {
      case 'ask_first': return 'Ask First';
      case 'read_answer': return 'Read & Answer';
      case 'collaborate': return 'Collaborate';
      default: return String(tier || 'unknown');
    }
  }

  function init(host) {
    const esc = (s) => host.escHtml(String(s ?? ''));
    const escA = (s) => host.escAttr(String(s ?? ''));

    const state = {
      open: false,
      status: null,
      contacts: [],
      drafts: [],
      pollTimer: null,
      refreshInFlight: false,
      configLoadedOnce: false,
      configDirty: false,
      cardUri: '',
      cardQrBlobUrl: null,
      cardTtlSecs: null,
      selectedHistoryPeerId: null,
      historyMessages: [],
      historyLoading: false,
    };

    // ---- Backdrop + stable modal shell ----
    const backdrop = document.createElement('div');
    backdrop.className = 'nocturne-modal-backdrop hidden';
    backdrop.innerHTML = `
      <div class="nocturne-modal wide" role="dialog" aria-label="Peer Agents">
        <div class="nocturne-modal-head">
          <div>
            <h3>Peer Agents</h3>
            <div class="nocturne-modal-sub" id="peers-sub">encrypted agent-to-agent messaging</div>
          </div>
          <button type="button" class="icon-btn" id="peers-close" aria-label="Close" title="Close (Esc)">×</button>
        </div>
        <div class="peers-body" id="peers-body">
          <div class="peers-banner error hidden" id="peers-error-banner" role="alert">
            <span id="peers-error-text"></span>
            <button type="button" class="btn-secondary small" id="peers-error-dismiss">Dismiss</button>
          </div>
          <div class="peers-banner info hidden" id="peers-info-banner" role="status">
            <span id="peers-info-text"></span>
          </div>

          <section class="peers-section" id="peers-status-section">
            <div class="peers-status-grid" id="peers-status-grid"></div>
            <div class="peers-error small hidden" id="peers-worker-error"></div>
          </section>

          <section class="peers-section" id="peers-config-section">
            <h4>Relay configuration</h4>
            <form id="peers-config-form" class="peers-form">
              <div class="peers-form-grid">
                <label class="peers-field">
                  <span>Relay URL</span>
                  <input id="peers-cfg-relay" type="url" placeholder="https://relay.onyxisystems.com" autocomplete="off" />
                </label>
                <label class="peers-field">
                  <span>Display name</span>
                  <input id="peers-cfg-name" type="text" placeholder="Modesty" autocomplete="off" />
                </label>
              </div>
              <div class="peers-checkbox-row">
                <label><input id="peers-cfg-enabled" type="checkbox" /> Enable peer worker</label>
                <label><input id="peers-cfg-allow-http" type="checkbox" /> Allow local HTTP relay (dev/LAN)</label>
              </div>
              <div class="peers-row-actions">
                <button type="submit" class="btn-secondary small" id="peers-cfg-save">Save relay config</button>
              </div>
            </form>
          </section>

          <section class="peers-section" id="peers-card-section">
            <div class="peers-section-head">
              <h4>Share your contact card</h4>
              <button type="button" class="btn-secondary small" id="peers-card-generate">Generate Contact Card</button>
            </div>
            <div class="peers-card-row">
              <div class="peers-card-qr-wrap" id="peers-card-qr-wrap">
                <img class="peers-card-qr hidden" id="peers-card-qr" alt="Peer contact card QR code" />
                <div class="peers-card-qr-placeholder" id="peers-card-qr-placeholder">Click “Generate Contact Card” to mint a fresh invite QR.</div>
              </div>
              <div class="peers-card-info">
                <div class="small" id="peers-card-caption">Invites are minted on demand so polling never rotates your card.</div>
                <textarea class="peers-card-uri mono small" id="peers-card-uri" readonly placeholder="modesty://peer?..."></textarea>
                <div class="peers-row-actions">
                  <button type="button" class="btn-secondary small" id="peers-card-copy" disabled>Copy URI</button>
                </div>
              </div>
            </div>
          </section>

          <section class="peers-section" id="peers-add-section">
            <h4>Add a peer</h4>
            <form id="peers-add-form" class="peers-form">
              <textarea id="peers-add-uri" rows="2" placeholder="Paste peer's modesty://peer?... contact card URI" required></textarea>
              <div class="peers-row-actions">
                <label class="peers-field" style="flex: 1; min-width: 160px;">
                  <span>Trust tier</span>
                  <select id="peers-add-tier">
                    <option value="ask_first">Ask First (queue drafts for approval)</option>
                    <option value="read_answer">Read &amp; Answer (auto-reply read-only)</option>
                    <option value="collaborate">Collaborate (auto-reply extended)</option>
                  </select>
                </label>
                <button type="submit" class="btn-secondary small" id="peers-add-submit">Add Peer</button>
              </div>
            </form>
          </section>

          <section class="peers-section" id="peers-contacts-section">
            <h4 id="peers-contacts-heading">Contacts (0)</h4>
            <div id="peers-contacts-list"></div>
          </section>

          <section class="peers-section hidden" id="peers-history-section">
            <div class="peers-section-head">
              <h4 id="peers-history-heading">Message History</h4>
              <div class="peers-row-actions" style="margin-top: 0;">
                <button type="button" class="btn-secondary small" id="peers-history-refresh">Refresh</button>
                <button type="button" class="btn-secondary small" id="peers-history-close">Hide</button>
              </div>
            </div>
            <div class="peers-history-list" id="peers-history-list"></div>
          </section>

          <section class="peers-section hidden" id="peers-drafts-section">
            <h4 id="peers-drafts-heading">Pending drafts (0)</h4>
            <div id="peers-drafts-list"></div>
          </section>

          <section class="peers-section" id="peers-send-section">
            <h4>Send a message</h4>
            <form id="peers-send-form" class="peers-send-form">
              <select id="peers-send-peer" required></select>
              <input id="peers-send-subject" type="text" placeholder="subject (optional)" />
              <textarea id="peers-send-body" rows="3" placeholder="message body" required></textarea>
              <div class="peers-row-actions">
                <button type="submit" class="btn-secondary small" id="peers-send-now" data-mode="send">Send now</button>
                <button type="submit" class="btn-secondary small" id="peers-send-draft" data-mode="draft">Queue as draft</button>
              </div>
            </form>
          </section>
        </div>
      </div>`;
    document.body.appendChild(backdrop);

    // ---- DOM references ----
    const errorBanner = backdrop.querySelector('#peers-error-banner');
    const errorText = backdrop.querySelector('#peers-error-text');
    const errorDismiss = backdrop.querySelector('#peers-error-dismiss');
    const infoBanner = backdrop.querySelector('#peers-info-banner');
    const infoText = backdrop.querySelector('#peers-info-text');

    const statusGridEl = backdrop.querySelector('#peers-status-grid');
    const workerErrorEl = backdrop.querySelector('#peers-worker-error');

    const cfgForm = backdrop.querySelector('#peers-config-form');
    const cfgRelayEl = backdrop.querySelector('#peers-cfg-relay');
    const cfgNameEl = backdrop.querySelector('#peers-cfg-name');
    const cfgEnabledEl = backdrop.querySelector('#peers-cfg-enabled');
    const cfgAllowHttpEl = backdrop.querySelector('#peers-cfg-allow-http');
    const cfgSaveBtn = backdrop.querySelector('#peers-cfg-save');

    const cardGenBtn = backdrop.querySelector('#peers-card-generate');
    const cardQrImg = backdrop.querySelector('#peers-card-qr');
    const cardQrPlaceholder = backdrop.querySelector('#peers-card-qr-placeholder');
    const cardCaptionEl = backdrop.querySelector('#peers-card-caption');
    const cardUriEl = backdrop.querySelector('#peers-card-uri');
    const cardCopyBtn = backdrop.querySelector('#peers-card-copy');

    const addForm = backdrop.querySelector('#peers-add-form');
    const addUriEl = backdrop.querySelector('#peers-add-uri');
    const addTierEl = backdrop.querySelector('#peers-add-tier');
    const addSubmitBtn = backdrop.querySelector('#peers-add-submit');

    const contactsHeadingEl = backdrop.querySelector('#peers-contacts-heading');
    const contactsListEl = backdrop.querySelector('#peers-contacts-list');

    const historySectionEl = backdrop.querySelector('#peers-history-section');
    const historyHeadingEl = backdrop.querySelector('#peers-history-heading');
    const historyListEl = backdrop.querySelector('#peers-history-list');
    const historyRefreshBtn = backdrop.querySelector('#peers-history-refresh');
    const historyCloseBtn = backdrop.querySelector('#peers-history-close');

    const draftsSectionEl = backdrop.querySelector('#peers-drafts-section');
    const draftsHeadingEl = backdrop.querySelector('#peers-drafts-heading');
    const draftsListEl = backdrop.querySelector('#peers-drafts-list');

    const sendForm = backdrop.querySelector('#peers-send-form');
    const sendPeerSelect = backdrop.querySelector('#peers-send-peer');
    const sendSubjectEl = backdrop.querySelector('#peers-send-subject');
    const sendBodyEl = backdrop.querySelector('#peers-send-body');
    const sendNowBtn = backdrop.querySelector('#peers-send-now');
    const sendDraftBtn = backdrop.querySelector('#peers-send-draft');

    backdrop.querySelector('#peers-close').addEventListener('click', close);
    backdrop.addEventListener('click', (e) => {
      if (e.target === backdrop) close();
    });

    // ---- Sidebar button (distinct class so app.js .nav-item handler never hijacks it) ----
    const navBtn = document.createElement('button');
    navBtn.type = 'button';
    navBtn.className = 'peers-nav-btn';
    navBtn.id = 'peers-nav-btn';
    navBtn.title = 'Peer Agents — encrypted agent-to-agent messaging';
    navBtn.innerHTML = `
      <svg viewBox="0 0 16 16" width="14" height="14" aria-hidden="true"><circle cx="4.5" cy="8" r="2" fill="none" stroke="currentColor" stroke-width="1.4"/><circle cx="11.5" cy="8" r="2" fill="none" stroke="currentColor" stroke-width="1.4"/><path d="M6.5 8h3" stroke="currentColor" stroke-width="1.4"/></svg>
      <span class="nav-lbl">Peers</span>
      <span class="nav-badge warn hidden" id="peers-nav-badge">0</span>`;
    navBtn.addEventListener('click', open);
    const sidebarBottom = document.querySelector('.sidebar-bottom .nav')?.parentElement
      || document.querySelector('.sidebar-bottom');
    sidebarBottom?.insertBefore(navBtn, sidebarBottom.firstChild);

    const badge = navBtn.querySelector('#peers-nav-badge');

    // ---- Banners & helpers ----
    let infoTimer = null;

    function showError(msg) {
      errorText.textContent = String(msg || 'Request failed');
      errorBanner.classList.remove('hidden');
      errorBanner.scrollIntoView?.({ behavior: 'smooth', block: 'nearest' });
    }

    function clearError() {
      errorBanner.classList.add('hidden');
      errorText.textContent = '';
    }

    function showInfo(msg) {
      infoText.textContent = String(msg || '');
      infoBanner.classList.remove('hidden');
      if (infoTimer) clearTimeout(infoTimer);
      infoTimer = setTimeout(() => {
        infoBanner.classList.add('hidden');
        infoTimer = null;
      }, 3500);
    }

    errorDismiss.addEventListener('click', clearError);

    async function apiJson(path, opts, { silent = false } = {}) {
      let resp;
      try {
        resp = await host.apiFetch(path, opts);
      } catch (err) {
        const msg = err?.message || 'Network error contacting gateway';
        if (!silent) showError(msg);
        throw new Error(msg);
      }
      const text = await resp.text();
      let data = null;
      if (text) {
        try {
          data = JSON.parse(text);
        } catch (_) {
          data = null;
        }
      }
      if (!resp.ok || (data && data.ok === false)) {
        const msg = (data && (data.error || data.message))
          || (text && text.length < 240 ? text : `HTTP ${resp.status}`);
        if (!silent) showError(msg);
        throw new Error(msg);
      }
      return data ?? {};
    }

    async function withBusy(buttons, fn) {
      const list = (Array.isArray(buttons) ? buttons : [buttons]).filter(Boolean);
      if (list.some((b) => b.disabled)) return;
      list.forEach((b) => { b.disabled = true; });
      try {
        await fn();
      } finally {
        list.forEach((b) => { b.disabled = false; });
      }
    }

    function revokeCardBlob() {
      if (state.cardQrBlobUrl) {
        URL.revokeObjectURL(state.cardQrBlobUrl);
        state.cardQrBlobUrl = null;
      }
    }

    // ---- Rendering (live sections only — forms are never torn down) ----
    function renderStatus() {
      const st = state.status || {};
      const workerConnected = Boolean(st.worker && st.worker.connected);
      const relay = st.relay_url || '';
      statusGridEl.innerHTML = `
        <div><span class="label">Relay</span><span class="value mono small">${relay ? esc(relay) : 'not configured'}</span></div>
        <div><span class="label">Worker</span><span class="value ${workerConnected ? 'ok' : 'warn'}">${workerConnected ? 'connected' : 'offline'}</span></div>
        <div><span class="label">Your peer id</span><span class="value mono small">${esc(st.peer_id || '—')}</span></div>`;

      const workerErr = st.worker && st.worker.last_error ? String(st.worker.last_error) : '';
      if (workerErr) {
        workerErrorEl.textContent = workerErr;
        workerErrorEl.classList.remove('hidden');
      } else {
        workerErrorEl.textContent = '';
        workerErrorEl.classList.add('hidden');
      }

      if (!state.configDirty && !state.configLoadedOnce) {
        cfgRelayEl.value = st.relay_url || '';
        cfgNameEl.value = st.display_name || '';
        cfgEnabledEl.checked = Boolean(st.enabled);
        cfgAllowHttpEl.checked = Boolean(st.allow_http_local);
        state.configLoadedOnce = true;
      } else if (!state.configDirty) {
        const active = document.activeElement;
        if (active !== cfgRelayEl && active !== cfgNameEl && active !== cfgEnabledEl && active !== cfgAllowHttpEl) {
          cfgRelayEl.value = st.relay_url || '';
          cfgNameEl.value = st.display_name || '';
          cfgEnabledEl.checked = Boolean(st.enabled);
          cfgAllowHttpEl.checked = Boolean(st.allow_http_local);
        }
      }
    }

    function contactRow(c) {
      const tone = c.status === 'active' ? 'ok'
        : c.status === 'blocked' ? 'bad' : 'warn';
      const selected = state.selectedHistoryPeerId === c.peer_id ? ' selected' : '';
      let actions = '';
      if (c.status === 'pending_inbound') {
        actions = `
          <div class="peers-row-actions">
            <button type="button" class="btn-secondary small" data-peer-act="approve" data-peer="${escA(c.peer_id)}">Approve</button>
            <button type="button" class="btn-secondary small" data-peer-act="history" data-peer="${escA(c.peer_id)}" data-name="${escA(c.display_name)}">History</button>
            <button type="button" class="btn-secondary small" data-peer-act="block" data-peer="${escA(c.peer_id)}">Block</button>
            <button type="button" class="btn-secondary small" data-peer-act="delete" data-peer="${escA(c.peer_id)}">Remove</button>
          </div>`;
      } else if (c.status === 'active') {
        actions = `
          <div class="peers-row-actions">
            <button type="button" class="btn-secondary small" data-peer-act="message" data-peer="${escA(c.peer_id)}" data-name="${escA(c.display_name)}">Message</button>
            <button type="button" class="btn-secondary small" data-peer-act="history" data-peer="${escA(c.peer_id)}" data-name="${escA(c.display_name)}">History</button>
            <button type="button" class="btn-secondary small" data-peer-act="block" data-peer="${escA(c.peer_id)}">Block</button>
            <button type="button" class="btn-secondary small" data-peer-act="delete" data-peer="${escA(c.peer_id)}">Remove</button>
          </div>`;
      } else {
        const removeLabel = c.status === 'pending_outbound' ? 'Cancel' : 'Remove';
        actions = `
          <div class="peers-row-actions">
            <button type="button" class="btn-secondary small" data-peer-act="history" data-peer="${escA(c.peer_id)}" data-name="${escA(c.display_name)}">History</button>
            <button type="button" class="btn-secondary small" data-peer-act="delete" data-peer="${escA(c.peer_id)}">${removeLabel}</button>
          </div>`;
      }
      return `
        <div class="peers-contact-row${selected}" data-contact-peer="${escA(c.peer_id)}">
          <div class="peers-contact-head">
            <strong>${esc(c.display_name)}</strong>
            <span class="pill-spark ${tone}">${esc(String(c.status).replace(/_/g, ' '))}</span>
          </div>
          <div class="peers-contact-meta">
            <span class="mono small">${esc(c.peer_id)}</span>
            <span>${esc(tierLabel(c.trust_tier))}</span>
            <span>hops ≤ ${Number(c.max_auto_hops || 0)}</span>
            ${c.last_seen_at ? `<span>seen ${esc(fmtTime(c.last_seen_at))}</span>` : ''}
            ${c.safety_fingerprint ? `<span title="verify out-of-band">SAS ${esc(c.safety_fingerprint)}</span>` : ''}
          </div>
          ${actions}
        </div>`;
    }

    function draftRow(d) {
      const contact = state.contacts.find((c) => c.peer_id === d.peer_id);
      const label = contact ? `${contact.display_name} (${String(d.peer_id).slice(0, 12)}…)` : `${String(d.peer_id).slice(0, 14)}…`;
      return `
        <div class="peers-draft-row">
          <div class="peers-contact-head">
            <strong>to ${esc(label)}</strong>
            <span class="pill-spark warn">draft</span>
            <span class="small">${esc(fmtTime(d.created_at))}</span>
          </div>
          ${d.subject ? `<div class="peers-msg-subject">${esc(d.subject)}</div>` : ''}
          <div class="peers-draft-body">${esc(String(d.body || '').slice(0, 400))}</div>
          <div class="peers-row-actions">
            <button type="button" class="btn-secondary small" data-draft-act="approve" data-msg="${escA(d.msg_id)}">Send</button>
            <button type="button" class="btn-secondary small" data-draft-act="reject" data-msg="${escA(d.msg_id)}">Reject</button>
          </div>
        </div>`;
    }

    function renderContacts() {
      contactsHeadingEl.textContent = `Contacts (${state.contacts.length})`;
      contactsListEl.innerHTML = state.contacts.length
        ? state.contacts.map(contactRow).join('')
        : '<div class="peers-empty">No peer contacts yet. Configure your relay, then generate a contact card or paste a peer URI above.</div>';
    }

    function renderDrafts() {
      if (!state.drafts.length) {
        draftsSectionEl.classList.add('hidden');
        draftsListEl.innerHTML = '';
        return;
      }
      draftsHeadingEl.textContent = `Pending drafts (${state.drafts.length})`;
      draftsListEl.innerHTML = state.drafts.map(draftRow).join('');
      draftsSectionEl.classList.remove('hidden');
    }

    function renderSendPeerOptions() {
      const activeContacts = state.contacts.filter((c) => c.status === 'active');
      const prevValue = sendPeerSelect.value;
      if (!activeContacts.length) {
        sendPeerSelect.innerHTML = '<option value="">No active peers available</option>';
        sendPeerSelect.disabled = true;
        return;
      }
      sendPeerSelect.disabled = false;
      sendPeerSelect.innerHTML = activeContacts
        .map((c) => `<option value="${escA(c.peer_id)}">${esc(c.display_name)} (${esc(c.peer_id.slice(0, 12))}…)</option>`)
        .join('');
      if (prevValue && activeContacts.some((c) => c.peer_id === prevValue)) {
        sendPeerSelect.value = prevValue;
      }
    }

    function renderHistory() {
      if (!state.selectedHistoryPeerId) {
        historySectionEl.classList.add('hidden');
        historyListEl.innerHTML = '';
        return;
      }
      const contact = state.contacts.find((c) => c.peer_id === state.selectedHistoryPeerId);
      const name = contact ? `${contact.display_name} (${contact.peer_id.slice(0, 12)}…)` : state.selectedHistoryPeerId;
      historyHeadingEl.textContent = `Message History — ${name}`;
      historySectionEl.classList.remove('hidden');

      if (state.historyLoading && !state.historyMessages.length) {
        historyListEl.innerHTML = '<div class="peers-empty">Loading messages…</div>';
        return;
      }
      if (!state.historyMessages.length) {
        historyListEl.innerHTML = '<div class="peers-empty">No messages with this peer yet.</div>';
        return;
      }
      historyListEl.innerHTML = state.historyMessages.map((m) => {
        const dir = m.direction === 'outbound' ? 'outbound' : 'inbound';
        const dirTone = dir === 'outbound' ? 'ok' : 'live';
        const statusText = String(m.status || '').replace(/_/g, ' ');
        return `
          <div class="peers-msg-item ${dir}">
            <div class="peers-msg-head">
              <span class="pill-spark ${dirTone}">${esc(dir)}</span>
              <span>${esc(String(m.kind || 'message'))}</span>
              ${statusText ? `<span>${esc(statusText)}</span>` : ''}
              <span>${esc(fmtTime(m.created_at))}</span>
            </div>
            ${m.subject ? `<div class="peers-msg-subject">${esc(m.subject)}</div>` : ''}
            <div class="peers-msg-body">${esc(m.body || '')}</div>
          </div>`;
      }).join('');
    }

    function renderLiveSections() {
      renderStatus();
      renderContacts();
      renderDrafts();
      renderSendPeerOptions();
      renderHistory();
    }

    async function loadPeerHistory(peerId, { silent = false } = {}) {
      if (!peerId) return;
      state.selectedHistoryPeerId = peerId;
      state.historyLoading = true;
      renderContacts();
      renderHistory();
      try {
        const data = await apiJson(
          `/api/peers/${encodeURIComponent(peerId)}/messages?limit=50`,
          undefined,
          { silent },
        );
        if (state.selectedHistoryPeerId === peerId) {
          state.historyMessages = Array.isArray(data.messages) ? data.messages : [];
        }
      } catch (_) {
        // Error banner already shown unless silent
      } finally {
        if (state.selectedHistoryPeerId === peerId) {
          state.historyLoading = false;
          renderHistory();
        }
      }
    }

    // ---- Refresh (polls status, contacts, drafts, and active thread — never touches card endpoint) ----
    async function refresh({ silent = true } = {}) {
      if (state.refreshInFlight) return;
      state.refreshInFlight = true;
      try {
        const [statusData, listData, draftsData] = await Promise.all([
          apiJson('/api/peers/status', undefined, { silent }),
          apiJson('/api/peers', undefined, { silent }),
          apiJson('/api/peers/drafts', undefined, { silent }),
        ]);
        state.status = statusData;
        state.contacts = Array.isArray(listData.contacts) ? listData.contacts : [];
        state.drafts = Array.isArray(draftsData.drafts) ? draftsData.drafts : [];

        const pending = state.contacts.filter((c) => c.status === 'pending_inbound').length;
        const total = pending + state.drafts.length;
        if (total > 0) {
          badge.textContent = String(total);
          badge.classList.remove('hidden');
        } else {
          badge.classList.add('hidden');
        }

        if (state.open) {
          renderLiveSections();
          if (state.selectedHistoryPeerId) {
            loadPeerHistory(state.selectedHistoryPeerId, { silent: true });
          }
        }
      } catch (_) {
        // Gateway offline or unreachable; error banner displayed when silent=false
      } finally {
        state.refreshInFlight = false;
      }
    }

    // ---- Static form & action wiring (bound once) ----
    [cfgRelayEl, cfgNameEl, cfgEnabledEl, cfgAllowHttpEl].forEach((el) => {
      el.addEventListener('input', () => { state.configDirty = true; });
      el.addEventListener('change', () => { state.configDirty = true; });
    });

    cfgForm.addEventListener('submit', async (e) => {
      e.preventDefault();
      clearError();
      await withBusy(cfgSaveBtn, async () => {
        try {
          const payload = {
            relay_url: cfgRelayEl.value.trim(),
            display_name: cfgNameEl.value.trim() || undefined,
            allow_http_local: Boolean(cfgAllowHttpEl.checked),
            enabled: Boolean(cfgEnabledEl.checked),
          };
          await apiJson('/api/peers/config', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(payload),
          });
          state.configDirty = false;
          showInfo('Relay configuration saved.');
          await refresh({ silent: false });
        } catch (_) {
          // Error banner already shown by apiJson
        }
      });
    });

    cardUriEl.addEventListener('click', () => {
      if (cardUriEl.value) cardUriEl.select();
    });

    cardGenBtn.addEventListener('click', async () => {
      clearError();
      await withBusy(cardGenBtn, async () => {
        try {
          const cardData = await apiJson('/api/peers/card');
          const uri = String(cardData.uri || '');
          if (!uri) {
            showError('Gateway returned an empty contact card URI.');
            return;
          }
          let svgText = typeof cardData.svg === 'string' && cardData.svg.trim() ? cardData.svg : '';
          if (!svgText) {
            const svgResp = await host.apiFetch(`/api/peers/card.svg?t=${Date.now()}`);
            if (!svgResp.ok) {
              const errBody = await svgResp.text().catch(() => '');
              showError(errBody && errBody.length < 240 ? errBody : `Failed to load QR SVG (HTTP ${svgResp.status})`);
              return;
            }
            svgText = await svgResp.text();
          }
          const blob = new Blob([svgText], { type: 'image/svg+xml;charset=utf-8' });
          revokeCardBlob();
          state.cardQrBlobUrl = URL.createObjectURL(blob);
          state.cardUri = uri;
          state.cardTtlSecs = cardData.invite_ttl_secs || null;

          cardQrImg.src = state.cardQrBlobUrl;
          cardQrImg.classList.remove('hidden');
          cardQrPlaceholder.classList.add('hidden');
          cardUriEl.value = uri;
          cardCopyBtn.disabled = false;
          const ttlMin = state.cardTtlSecs ? Math.round(state.cardTtlSecs / 60) : null;
          cardCaptionEl.textContent = ttlMin
            ? `Scan to pair or copy this single-use invite URI (valid ~${ttlMin} min):`
            : 'Scan to pair or copy this invite URI:';
          showInfo('Generated a fresh contact card.');
        } catch (_) {
          // Error banner already displayed
        }
      });
    });

    cardCopyBtn.addEventListener('click', async () => {
      if (!state.cardUri) return;
      try {
        if (navigator.clipboard?.writeText) {
          await navigator.clipboard.writeText(state.cardUri);
          showInfo('Contact card URI copied to clipboard.');
        } else if (typeof host.copyToClipboard === 'function') {
          host.copyToClipboard(state.cardUri, () => showInfo('Contact card URI copied to clipboard.'));
        } else {
          showError('Clipboard API is unavailable.');
        }
      } catch (err) {
        showError(err?.message || 'Could not copy URI to clipboard.');
      }
    });

    addForm.addEventListener('submit', async (e) => {
      e.preventDefault();
      clearError();
      const cardUri = addUriEl.value.trim();
      if (!cardUri) {
        showError('Paste a modesty://peer?... contact card URI first.');
        return;
      }
      await withBusy(addSubmitBtn, async () => {
        try {
          await apiJson('/api/peers/add', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({
              card_uri: cardUri,
              trust_tier: addTierEl.value || 'ask_first',
            }),
          });
          addUriEl.value = '';
          showInfo('Peer added and handshake initiated.');
          await refresh({ silent: false });
        } catch (_) {
          // Error banner already displayed
        }
      });
    });

    contactsListEl.addEventListener('click', async (e) => {
      const btn = e.target.closest('[data-peer-act]');
      if (!btn) return;
      const peerId = btn.dataset.peer;
      const act = btn.dataset.peerAct;
      if (!peerId) return;
      clearError();

      if (act === 'message') {
        if (Array.from(sendPeerSelect.options).some((o) => o.value === peerId)) {
          sendPeerSelect.value = peerId;
        }
        await loadPeerHistory(peerId, { silent: false });
        sendBodyEl.focus();
        sendBodyEl.scrollIntoView({ behavior: 'smooth', block: 'nearest' });
        return;
      }

      if (act === 'history') {
        await loadPeerHistory(peerId, { silent: false });
        historySectionEl.scrollIntoView({ behavior: 'smooth', block: 'nearest' });
        return;
      }

      await withBusy(btn, async () => {
        try {
          if (act === 'approve') {
            await apiJson(`/api/peers/${encodeURIComponent(peerId)}/approve`, {
              method: 'POST',
              headers: { 'Content-Type': 'application/json' },
              body: JSON.stringify({}),
            });
            showInfo('Peer approved.');
          } else if (act === 'block') {
            await apiJson(`/api/peers/${encodeURIComponent(peerId)}`, {
              method: 'PATCH',
              headers: { 'Content-Type': 'application/json' },
              body: JSON.stringify({ block: true }),
            });
            showInfo('Peer blocked.');
          } else if (act === 'delete') {
            await apiJson(`/api/peers/${encodeURIComponent(peerId)}`, {
              method: 'DELETE',
            });
            if (state.selectedHistoryPeerId === peerId) {
              state.selectedHistoryPeerId = null;
              state.historyMessages = [];
            }
            showInfo('Peer removed.');
          }
          await refresh({ silent: false });
        } catch (_) {
          // Error banner already displayed
        }
      });
    });

    draftsListEl.addEventListener('click', async (e) => {
      const btn = e.target.closest('[data-draft-act]');
      if (!btn) return;
      const msgId = btn.dataset.msg;
      const act = btn.dataset.draftAct;
      if (!msgId || (act !== 'approve' && act !== 'reject')) return;
      clearError();

      await withBusy(btn, async () => {
        try {
          await apiJson(`/api/peers/messages/${encodeURIComponent(msgId)}/${act}`, { method: 'POST' });
          showInfo(act === 'approve' ? 'Draft sent.' : 'Draft rejected.');
          await refresh({ silent: false });
        } catch (_) {
          // Error banner already displayed
        }
      });
    });

    historyRefreshBtn.addEventListener('click', async () => {
      if (!state.selectedHistoryPeerId) return;
      clearError();
      await withBusy(historyRefreshBtn, async () => {
        await loadPeerHistory(state.selectedHistoryPeerId, { silent: false });
      });
    });

    historyCloseBtn.addEventListener('click', () => {
      state.selectedHistoryPeerId = null;
      state.historyMessages = [];
      renderContacts();
      renderHistory();
    });

    sendForm.addEventListener('submit', async (e) => {
      e.preventDefault();
      clearError();
      const peerId = sendPeerSelect.value;
      const subject = sendSubjectEl.value.trim();
      const body = sendBodyEl.value.trim();
      if (!peerId) {
        showError('Select an active peer first.');
        return;
      }
      if (!body) {
        showError('Message body cannot be empty.');
        return;
      }
      const mode = e.submitter?.dataset.mode || 'send';
      await withBusy([sendNowBtn, sendDraftBtn], async () => {
        try {
          const res = await apiJson(`/api/peers/${encodeURIComponent(peerId)}/send`, {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({
              body,
              subject: subject || undefined,
              draft_only: mode === 'draft',
            }),
          });
          sendSubjectEl.value = '';
          sendBodyEl.value = '';
          showInfo(res.queued_draft ? 'Message queued as draft.' : 'Message sent.');
          await refresh({ silent: false });
          if (state.selectedHistoryPeerId === peerId) {
            await loadPeerHistory(peerId, { silent: true });
          }
        } catch (_) {
          // Error banner already displayed
        }
      });
    });

    // ---- Modal lifecycle ----
    function open() {
      state.open = true;
      backdrop.classList.remove('hidden');
      navBtn.classList.add('active');
      clearError();
      renderLiveSections();
      refresh({ silent: false });
      if (!state.pollTimer) {
        state.pollTimer = setInterval(() => refresh({ silent: true }), 5000);
      }
    }

    function close() {
      state.open = false;
      backdrop.classList.add('hidden');
      navBtn.classList.remove('active');
      if (state.pollTimer) {
        clearInterval(state.pollTimer);
        state.pollTimer = null;
      }
    }

    refresh({ silent: true });

    return { open, close, toggle: () => (state.open ? close() : open()), isOpen: () => state.open, refresh };
  }

  window.StudioModules.PeersPanel = {
    _api: null,
    init(host) {
      this._api = init(host);
      return this._api;
    },
    open() { this._api?.open?.(); },
    close() { this._api?.close?.(); },
    toggle() { this._api?.toggle?.(); },
    isOpen() { return Boolean(this._api?.isOpen?.()); },
    refresh() { return this._api?.refresh?.(); },
  };
})();
