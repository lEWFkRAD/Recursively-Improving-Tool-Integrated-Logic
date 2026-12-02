/* ==========================================================================
   Sovereign Studio — Quiet Peripheral Sentinel Pulse Rail (Pillar 3)
   "Ambient Calm, Loud Only on Proof" · Zero silent disk mutation
   Zero-build classic script module (file:// & http:// compatible)
   ========================================================================== */
(function () {
  'use strict';

  window.StudioModules = window.StudioModules || {};

  const DOMAINS = [
    { key: 'code', label: 'Code' },
    { key: 'ledger', label: 'Ledger' },
    { key: 'fleet', label: 'Fleet' },
  ];

  function createPulseRail() {
    let host = null;
    let expanded = false;
    let cases = [];
    let domainState = { code: 'healthy', ledger: 'healthy', fleet: 'healthy' };
    let sseAbort = null;
    let reconnectDelayMs = 2000;
    let reconnectTimer = null;
    let pollTimer = null;
    let streamDisabled = false;

    const $ = (sel) => document.querySelector(sel);

    function normalizeCase(raw) {
      if (!raw) return null;
      const domain = String(raw.domain || raw.scope || 'code').toLowerCase();
      const normDomain = domain.includes('ledger') || domain.includes('account')
        ? 'ledger'
        : domain.includes('fleet') || domain.includes('sys')
          ? 'fleet'
          : 'code';
      return {
        id: String(raw.id || raw.case_id || Math.random().toString(36).slice(2, 10)),
        domain: normDomain,
        title: raw.title || raw.what_happened || raw.summary || 'Reproduced issue',
        what_happened: raw.what_happened || raw.description || raw.summary || '',
        proof_chip: raw.proof_chip || raw.proof || (
          raw.verified
            ? `Reproduced in bwrap${raw.repro_ms ? ` (${Math.round(raw.repro_ms)}ms)` : ''} · Ghost Fix Verified ✓`
            : 'Reproduced in bwrap shadow'
        ),
        diff: raw.diff || raw.unified_diff || raw.patch || '',
        log: raw.log || raw.repro_output || '',
        created_at: raw.created_at || raw.ts || '',
        status: raw.status || 'pending',
        verified: raw.verified !== false,
      };
    }

    function recomputeDomains() {
      const next = { code: 'healthy', ledger: 'healthy', fleet: 'healthy' };
      for (const c of cases) {
        if (c.status === 'dismissed' || c.status === 'applied') continue;
        next[c.domain] = 'alert';
      }
      domainState = next;
    }

    function activeCases() {
      return cases.filter((c) => c.status !== 'dismissed' && c.status !== 'applied');
    }

    function render() {
      const rail = $('#pulse-rail');
      if (!rail) return;
      recomputeDomains();

      const pending = activeCases();
      rail.classList.toggle('expanded', expanded);
      rail.classList.toggle('has-cases', pending.length > 0);

      // Update collapsed dots
      for (const dom of DOMAINS) {
        const dot = $(`#pulse-dot-${dom.key}`);
        if (dot) {
          const st = domainState[dom.key] || 'healthy';
          dot.classList.toggle('alert', st === 'alert');
          dot.title = `${dom.label}: ${st === 'alert' ? 'Verified case waiting for review' : 'Healthy & quiet'}`;
        }
      }

      const countEl = $('#pulse-count-badge');
      if (countEl) {
        countEl.textContent = String(pending.length);
        countEl.classList.toggle('hidden', pending.length === 0);
      }

      const topBtn = $('#pulse-toggle-btn');
      if (topBtn) {
        topBtn.classList.toggle('active', expanded);
        topBtn.classList.toggle('has-alert', pending.length > 0);
      }

      // Render expanded drawer body
      const body = $('#pulse-drawer-body');
      if (!body) return;
      const esc = host.escHtml;

      if (!pending.length) {
        body.innerHTML = `
          <div class="pulse-quiet-card">
            <div class="pulse-quiet-dots">
              <span class="pulse-mini-chip ok">● Code</span>
              <span class="pulse-mini-chip ok">● Ledger</span>
              <span class="pulse-mini-chip ok">● Fleet</span>
            </div>
            <div class="pulse-quiet-title">All 3 domains quiet</div>
            <p class="pulse-quiet-sub">
              Sentinels stay whisper-quiet while monitoring saves, ledgers, and fleet health. A case appears here only after deterministic reproduction inside <code>bwrap</code>.
            </p>
          </div>
        `;
        return;
      }

      body.innerHTML = pending.map((c) => {
        const domLabel = c.domain === 'ledger' ? 'Ledger' : c.domain === 'fleet' ? 'Fleet' : 'Code';
        const tsLabel = c.created_at ? String(c.created_at).slice(11, 19) : 'Verified';
        return `
          <article class="sentinel-card" data-case-id="${host.escAttr(c.id)}">
            <div class="sentinel-card-head">
              <span class="sentinel-domain-pill ${esc(c.domain)}">${esc(domLabel)}</span>
              <span class="sentinel-ts">${esc(tsLabel)}</span>
            </div>
            <div class="sentinel-what">
              <div class="sentinel-k">What happened</div>
              <div class="sentinel-v">${esc(c.what_happened || c.title)}</div>
            </div>
            <div class="sentinel-proof-chip">${esc(c.proof_chip)}</div>
            <div class="sentinel-actions">
              <button type="button" class="btn-ghost btn-xs" data-sentinel-inspect="${host.escAttr(c.id)}">Inspect Diff</button>
              <button type="button" class="btn-approve btn-xs" data-sentinel-approve="${host.escAttr(c.id)}">Approve &amp; Apply</button>
              <button type="button" class="btn-ghost btn-xs" data-sentinel-dismiss="${host.escAttr(c.id)}">Dismiss</button>
            </div>
          </article>
        `;
      }).join('');

      body.querySelectorAll('[data-sentinel-inspect]').forEach((btn) => {
        btn.onclick = () => inspectCase(btn.dataset.sentinelInspect);
      });
      body.querySelectorAll('[data-sentinel-approve]').forEach((btn) => {
        btn.onclick = () => decideCase(btn.dataset.sentinelApprove, 'approve', btn);
      });
      body.querySelectorAll('[data-sentinel-dismiss]').forEach((btn) => {
        btn.onclick = () => decideCase(btn.dataset.sentinelDismiss, 'dismiss', btn);
      });
    }

    function inspectCase(id) {
      const c = cases.find((x) => x.id === id);
      if (!c) return;
      host.switchView('chat');
      host.openSplitCanvas({
        tab: 'screen',
        title: `Sentinel Case · ${c.domain.toUpperCase()}`,
        subtitle: c.proof_chip,
        kind: c.diff ? 'diff' : 'markdown',
        diff: c.diff || '',
        markdown: `### What happened\n\n${c.what_happened || c.title}\n\n**Proof:** ${c.proof_chip}${c.log ? `\n\n\`\`\`\n${c.log}\n\`\`\`` : ''}`,
        onApplyDiff: () => decideCase(c.id, 'approve'),
      });
    }

    async function decideCase(id, action, btnEl) {
      if (btnEl) btnEl.disabled = true;
      const endpoint = action === 'approve'
        ? `/api/sentinels/cases/${encodeURIComponent(id)}/approve`
        : `/api/sentinels/cases/${encodeURIComponent(id)}/dismiss`;

      try {
        const res = await host.apiFetch(endpoint, {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ id }),
        });
        if (!res.ok) {
          throw new Error(`HTTP ${res.status}`);
        }
        const target = cases.find((c) => c.id === id);
        if (target) target.status = action === 'approve' ? 'applied' : 'dismissed';
        render();
        host.showToast(
          action === 'approve'
            ? 'Sentinel fix approved and applied with backup snapshot.'
            : 'Sentinel case dismissed.',
          action === 'approve' ? 'ok' : 'info'
        );
        host.pollStatus();
      } catch (err) {
        if (btnEl) btnEl.disabled = false;
        host.showToast(`Could not ${action} Sentinel case (${err.message}).`, 'warn');
      }
    }

    function upsertCase(raw) {
      const c = normalizeCase(raw);
      if (!c) return;
      const idx = cases.findIndex((x) => x.id === c.id);
      if (idx >= 0) cases[idx] = c;
      else cases.unshift(c);
      render();
      host.emit('sentinel:cases', activeCases());
    }

    async function loadCases() {
      try {
        const res = await host.apiFetch('/api/sentinels/cases');
        if (!res.ok) return;
        const data = await res.json();
        const list = Array.isArray(data) ? data : (data.cases || []);
        cases = list.map(normalizeCase).filter(Boolean);
        render();
        host.emit('sentinel:cases', activeCases());
      } catch {}
    }

    function scheduleReconnect() {
      if (streamDisabled) return;
      clearTimeout(reconnectTimer);
      reconnectTimer = setTimeout(() => {
        connectStream();
      }, reconnectDelayMs);
      reconnectDelayMs = Math.min(30000, Math.round(reconnectDelayMs * 1.8));
    }

    async function connectStream() {
      if (streamDisabled) return;
      if (sseAbort) {
        sseAbort.abort();
        sseAbort = null;
      }
      sseAbort = new AbortController();

      try {
        const res = await host.apiFetch('/api/sentinels/stream', {
          headers: { Accept: 'text/event-stream' },
          signal: sseAbort.signal,
        });
        if (res.status === 404 || res.status === 501) {
          streamDisabled = true;
          clearInterval(pollTimer);
          pollTimer = setInterval(loadCases, 30000);
          return;
        }
        if (!res.ok || !res.body) {
          scheduleReconnect();
          return;
        }

        reconnectDelayMs = 2000;
        const reader = res.body.getReader();
        const dec = new TextDecoder();
        let buf = '';
        while (true) {
          const { done, value } = await reader.read();
          if (done) break;
          buf += dec.decode(value, { stream: true });
          let start = 0;
          let idx;
          while ((idx = buf.indexOf('\n\n', start)) !== -1) {
            const frame = buf.slice(start, idx);
            start = idx + 2;
            const line = frame.split('\n').find((l) => l.startsWith('data:'));
            if (!line) continue;
            let ev;
            try { ev = JSON.parse(line.slice(5).trim()); } catch { continue; }
            if (ev.case) upsertCase(ev.case);
            else if (ev.id || ev.what_happened) upsertCase(ev);
            else if (Array.isArray(ev.cases)) {
              cases = ev.cases.map(normalizeCase).filter(Boolean);
              render();
            }
          }
          if (start > 0) buf = buf.slice(start);
        }
        scheduleReconnect();
      } catch (err) {
        if (err.name !== 'AbortError') {
          scheduleReconnect();
        }
      }
    }

    function setExpanded(next) {
      expanded = Boolean(next);
      render();
      if (expanded) loadCases();
    }

    function toggle() {
      setExpanded(!expanded);
    }

    function init(studioHost) {
      host = studioHost;
      expanded = false; // Always starts whisper-quiet & collapsed (36px)

      $('#pulse-rail-strip')?.addEventListener('click', () => setExpanded(true));
      $('#pulse-collapse-btn')?.addEventListener('click', () => setExpanded(false));
      $('#pulse-refresh-btn')?.addEventListener('click', () => loadCases());
      $('#pulse-toggle-btn')?.addEventListener('click', () => toggle());

      render();
      loadCases();
      connectStream();
    }

    return {
      init,
      toggle,
      setExpanded,
      isExpanded: () => expanded,
      loadCases,
      getActiveCases: activeCases,
    };
  }

  window.StudioModules.PulseRail = createPulseRail();
})();
