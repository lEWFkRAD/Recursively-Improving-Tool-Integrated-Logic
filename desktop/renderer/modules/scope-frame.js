/* ==========================================================================
   Sovereign Studio — Living Scope Frame & Live Audit Seal (Pillar 5)
   Zero-build classic script module (file:// & http:// compatible)
   ========================================================================== */
(function () {
  'use strict';

  window.StudioModules = window.StudioModules || {};

  const DEFAULT_SCOPES = [
    {
      name: 'code',
      label: 'Code',
      icon: '',
      subtitle: '~/modesty, ~/basalt-tir-rsi',
      badge: 'Code · TIR + RSI Learning',
      no_rsi_export: false,
      encrypt_melange_timeline: false,
      read_only_fs: false,
      allowed_roots: ['~/modesty', '~/basalt-tir-rsi', '~/melange'],
      lock_reason: null,
    },
    {
      name: 'accounting',
      label: 'Accounting',
      icon: '🔒',
      subtitle: '~/bearden-ledger, ~/bearden-portal',
      badge: 'Vaulted · No Training Export',
      no_rsi_export: true,
      encrypt_melange_timeline: true,
      read_only_fs: false,
      allowed_roots: ['~/bearden-ledger', '~/bearden-portal'],
      lock_reason: 'Training export is locked in the Accounting scope so private ledger data never enters rsi.db.',
    },
    {
      name: 'fleet',
      label: 'Fleet',
      icon: '',
      subtitle: 'Tailscale + systemd (Read-Only FS)',
      badge: 'Fleet · Read-Only FS',
      no_rsi_export: false,
      encrypt_melange_timeline: false,
      read_only_fs: true,
      allowed_roots: [],
      lock_reason: 'Home-directory file tools are locked in the Fleet scope; only sys_probe and fleet health tools run here.',
    },
    {
      name: 'personal',
      label: 'Personal',
      icon: '🔒',
      subtitle: 'Private Bank · No Training Export',
      badge: 'Vaulted · No Training Export',
      no_rsi_export: true,
      encrypt_melange_timeline: true,
      read_only_fs: false,
      allowed_roots: [],
      lock_reason: 'Training export is locked in the Personal scope so private notes never leave the local vault.',
    },
  ];

  const TAMPER_BANNER_TEXT =
    'This recording does not check out. A step is missing or was changed after the fact. You can watch it, but do not trust it.';

  function normalizeScope(raw) {
    if (!raw) return DEFAULT_SCOPES[0];
    const name = String(raw.name || raw.id || 'code').toLowerCase();
    const fallback = DEFAULT_SCOPES.find((s) => s.name === name) || {
      name,
      label: name.charAt(0).toUpperCase() + name.slice(1),
      icon: raw.no_rsi_export ? '🔒' : '',
      subtitle: (raw.allowed_roots || []).join(', ') || 'Scoped workspace',
      badge: raw.no_rsi_export ? 'Vaulted · No Training Export' : `${name} scope`,
      no_rsi_export: Boolean(raw.no_rsi_export),
      encrypt_melange_timeline: Boolean(raw.encrypt_melange_timeline),
      read_only_fs: Boolean(raw.read_only_fs),
      allowed_roots: raw.allowed_roots || [],
      lock_reason: null,
    };

    const noRsi = raw.no_rsi_export != null ? Boolean(raw.no_rsi_export) : fallback.no_rsi_export;
    const enc = raw.encrypt_melange_timeline != null
      ? Boolean(raw.encrypt_melange_timeline)
      : fallback.encrypt_melange_timeline;
    const roots = Array.isArray(raw.allowed_roots) ? raw.allowed_roots : fallback.allowed_roots;
    const readOnlyFs = raw.read_only_fs != null
      ? Boolean(raw.read_only_fs)
      : (name === 'fleet' || (fallback.read_only_fs && roots.length === 0));

    let badge = raw.badge || fallback.badge;
    if (noRsi && !/No Training Export/i.test(badge)) {
      badge = 'Vaulted · No Training Export';
    }

    return {
      name,
      label: raw.label || fallback.label,
      icon: raw.icon || (noRsi ? '🔒' : fallback.icon),
      subtitle: raw.subtitle || (roots.length ? roots.join(', ') : fallback.subtitle),
      badge,
      no_rsi_export: noRsi,
      encrypt_melange_timeline: enc,
      read_only_fs: readOnlyFs,
      allowed_roots: roots,
      denied_subpaths: Array.isArray(raw.denied_subpaths) ? raw.denied_subpaths : [],
      hindsight_bank: raw.hindsight_bank || `hermes-${name}`,
      lock_reason: raw.lock_reason || fallback.lock_reason || (
        noRsi
          ? `Training export is locked in the ${fallback.label} scope so vaulted data never enters rsi.db.`
          : null
      ),
    };
  }

  function createScopeFrame() {
    let host = null;
    let scopes = DEFAULT_SCOPES.slice();
    let activeScope = DEFAULT_SCOPES[0];
    let backendConnected = false;
    let lastAuditReport = null;
    let scopeMenuOpen = false;
    let auditPopoverOpen = false;

    const $ = (sel) => document.querySelector(sel);

    function getActive() {
      return activeScope;
    }

    function getScopes() {
      return scopes.slice();
    }

    function applyScopeVisuals() {
      const name = activeScope.name || 'code';
      document.documentElement.dataset.scope = name;
      document.body.dataset.scope = name;

      const hairline = $('#scope-hairline');
      if (hairline) {
        hairline.dataset.scope = name;
        hairline.title = `Active scope: ${activeScope.label} — ${activeScope.badge}`;
      }

      const pill = $('#scope-pill');
      if (pill) {
        pill.dataset.scope = name;
        const iconEl = $('#scope-pill-icon');
        const labelEl = $('#scope-pill-label');
        if (iconEl) iconEl.textContent = activeScope.no_rsi_export ? '🔒' : activeScope.icon;
        if (labelEl) labelEl.textContent = activeScope.label;
        pill.title = `Switch scope (Ctrl+G) · ${activeScope.badge}`;
      }

      const compBadge = $('#scope-compartment-badge');
      if (compBadge) {
        const showBadge = activeScope.no_rsi_export || activeScope.read_only_fs;
        compBadge.classList.toggle('hidden', !showBadge);
        compBadge.classList.toggle('vaulted', Boolean(activeScope.no_rsi_export));
        compBadge.classList.toggle('readonly', Boolean(activeScope.read_only_fs && !activeScope.no_rsi_export));
        if (activeScope.no_rsi_export) {
          compBadge.textContent = '🔒 Vaulted · No Training Export';
          compBadge.title = activeScope.lock_reason || 'Vaulted scope: zero training export.';
        } else if (activeScope.read_only_fs) {
          compBadge.textContent = 'Read-Only FS';
          compBadge.title = activeScope.lock_reason || 'Home-directory file tools are locked in this scope.';
        }
      }

      enforceRuleZeroLocks();
      renderScopeMenu();
    }

    function enforceRuleZeroLocks() {
      const lockedRsi = Boolean(activeScope.no_rsi_export);
      const exportBtn = $('#rsi-export-btn');
      if (exportBtn) {
        exportBtn.classList.toggle('btn-locked', lockedRsi);
        exportBtn.dataset.lockedReason = lockedRsi
          ? (activeScope.lock_reason || 'Training export is locked in this vaulted scope.')
          : '';
        exportBtn.title = lockedRsi
          ? exportBtn.dataset.lockedReason
          : 'Export zero-PII traces for nightly RSI consolidation';
        exportBtn.textContent = lockedRsi ? '🔒 Export Traces' : 'Export Traces';
      }

      const compNotice = $('#scope-lock-banner');
      if (compNotice) {
        if (lockedRsi) {
          compNotice.classList.remove('hidden');
          compNotice.innerHTML =
            `<span class="lock-ico">🔒</span>` +
            `<span><strong>${host.escHtml(activeScope.label)} compartment active:</strong> ` +
            `${host.escHtml(activeScope.lock_reason || 'No training export; encrypted local timeline.')}</span>`;
        } else {
          compNotice.classList.add('hidden');
          compNotice.innerHTML = '';
        }
      }
    }

    function renderScopeMenu() {
      const pop = $('#scope-popover');
      if (!pop) return;
      const esc = host ? host.escHtml : (s) => String(s);
      const escA = host ? host.escAttr : (s) => esc(s).replace(/"/g, '&quot;').replace(/'/g, '&#39;');
      const rows = scopes.map((sc) => {
        const isCurrent = sc.name === activeScope.name;
        const lockTag = sc.no_rsi_export
          ? '<span class="scope-tag vault">No Training Export</span>'
          : (sc.read_only_fs ? '<span class="scope-tag fleet">Read-Only FS</span>' : '<span class="scope-tag code">TIR + RSI</span>');
        return `
          <button type="button" class="scope-option ${isCurrent ? 'active' : ''}" data-pick-scope="${escA(sc.name)}">
            <span class="scope-dot" data-scope="${escA(sc.name)}"></span>
            <span class="scope-opt-main">
              <span class="scope-opt-title">${esc(sc.label)} ${sc.no_rsi_export ? '🔒' : ''}</span>
              <span class="scope-opt-sub">${esc(sc.subtitle)}</span>
            </span>
            ${lockTag}
          </button>`;
      }).join('');

      const footer = backendConnected
        ? 'Compartment rules enforced via ~/.modesty/scopes.toml and X-Basalt-Scope.'
        : 'Backend /api/scopes offline — showing local scope profiles (read-only fallback).';

      pop.innerHTML = `
        <div class="popover-head">
          <span>Workspace Scope</span>
          <kbd>Ctrl+G</kbd>
        </div>
        <div class="scope-option-list">${rows}</div>
        <div class="popover-foot">${esc(footer)}</div>
      `;
    }

    function closeAllPopovers() {
      scopeMenuOpen = false;
      auditPopoverOpen = false;
      $('#scope-popover')?.classList.add('hidden');
      $('#audit-seal-popover')?.classList.add('hidden');
      $('#audit-seal-wrap')?.classList.remove('force-visible');
      $('#scope-pill')?.setAttribute('aria-expanded', 'false');
      $('#audit-seal-pill')?.setAttribute('aria-expanded', 'false');
    }

    function toggleScopeMenu(force) {
      const next = force != null ? Boolean(force) : !scopeMenuOpen;
      closeAllPopovers();
      scopeMenuOpen = next;
      const pop = $('#scope-popover');
      if (!pop) {
        scopeMenuOpen = false;
        window.StudioModules?.Omnibox?.open?.('scope');
        return;
      }
      pop.classList.toggle('hidden', !scopeMenuOpen);
      $('#scope-pill')?.setAttribute('aria-expanded', scopeMenuOpen ? 'true' : 'false');
      if (scopeMenuOpen) renderScopeMenu();
    }

    async function loadScopes() {
      try {
        const res = await host.apiFetch('/api/scopes');
        if (!res.ok) throw new Error(`HTTP ${res.status}`);
        const data = await res.json();
        backendConnected = true;

        let list = [];
        if (Array.isArray(data)) {
          list = data;
        } else if (Array.isArray(data.scopes)) {
          list = data.scopes;
        } else if (data.scopes && typeof data.scopes === 'object') {
          list = Object.entries(data.scopes).map(([name, cfg]) => ({ name, ...cfg }));
        }
        if (list.length) {
          scopes = list.map(normalizeScope);
        }
        const activeName = String(
          data.active || data.active_scope || data.current || localStorage.getItem('modesty_scope') || 'code'
        ).toLowerCase();
        const activeDef = (data.active_definition && typeof data.active_definition === 'object')
          ? data.active_definition
          : ((data.scope && typeof data.scope === 'object')
            ? data.scope
            : ((data.active_scope && typeof data.active_scope === 'object') ? data.active_scope : null));
        const found = scopes.find((s) => s.name === activeName);
        if (activeDef) activeScope = normalizeScope(activeDef);
        else if (found) activeScope = found;
      } catch {
        backendConnected = false;
        const saved = localStorage.getItem('modesty_scope');
        if (saved) {
          const found = scopes.find((s) => s.name === saved);
          if (found) activeScope = found;
        }
      }
      applyScopeVisuals();
      host.emit('scope:changed', activeScope);
      return activeScope;
    }

    async function setActiveScope(name) {
      const targetName = String(name || 'code').toLowerCase();
      const target = scopes.find((s) => s.name === targetName) || normalizeScope({ name: targetName });
      closeAllPopovers();

      const prev = activeScope;
      activeScope = target;
      localStorage.setItem('modesty_scope', target.name);
      applyScopeVisuals();

      try {
        const res = await host.apiFetch('/api/scopes/active', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({
            scope: target.name,
            session_id: host.getSessionId(),
          }),
        });
        if (res.ok) {
          backendConnected = true;
          const d = await res.json().catch(() => ({}));
          const activeDef = (d.active_definition && typeof d.active_definition === 'object')
            ? d.active_definition
            : ((d.scope && typeof d.scope === 'object')
              ? d.scope
              : ((d.active_scope && typeof d.active_scope === 'object') ? d.active_scope : null));
          if (activeDef) {
            activeScope = normalizeScope(activeDef);
          }
          applyScopeVisuals();
          host.showToast(
            activeScope.no_rsi_export
              ? `Switched to ${activeScope.label} 🔒 — Vaulted · No Training Export.`
              : `Switched workspace scope to ${activeScope.label}.`,
            'info'
          );
        } else {
          host.showToast(
            `Scope set to ${activeScope.label} locally (backend returned HTTP ${res.status}).`,
            'warn'
          );
        }
      } catch {
        backendConnected = false;
        host.showToast(
          `Scope set to ${activeScope.label} locally (backend /api/scopes/active unreachable).`,
          'warn'
        );
      }

      if (prev.name !== activeScope.name) {
        host.emit('scope:changed', activeScope);
      }
      return activeScope;
    }

    function cycleScope() {
      if (!scopes.length) return;
      const idx = scopes.findIndex((s) => s.name === activeScope.name);
      const next = scopes[(idx + 1) % scopes.length];
      setActiveScope(next.name);
    }

    function renderAuditSeal(report, state) {
      const pill = $('#audit-seal-pill');
      const banner = $('#audit-tamper-banner');
      if (!pill) return;

      pill.classList.remove('verified', 'tampered', 'checking', 'offline');
      if (state === 'checking') {
        pill.classList.add('checking');
        pill.innerHTML = '<span class="seal-ico">◌</span><span>Checking…</span>';
        return;
      }

      if (state === 'offline' || !report) {
        pill.classList.add('offline');
        pill.innerHTML = '<span class="seal-ico">○</span><span>Audit offline</span>';
        if (banner) banner.classList.add('hidden');
        return;
      }

      const ok = report.ok !== false && report.valid !== false && !report.tampered;
      if (ok) {
        pill.classList.add('verified');
        pill.innerHTML = '<span class="seal-ico">✓</span><span>Recording checked</span>';
        if (banner) banner.classList.add('hidden');
      } else {
        pill.classList.add('tampered');
        pill.innerHTML = '<span class="seal-ico">⚠</span><span>Does not check out</span>';
        if (banner) {
          const brokenRef = report.broken_rowid ?? report.broken_at ?? report.broken_id;
          const msgDetail = report.message || report.error || '';
          const detail = brokenRef != null
            ? ` (first mismatch at record #${brokenRef}${msgDetail ? `: ${msgDetail}` : ''})`
            : (msgDetail ? ` (${msgDetail})` : '');
          banner.innerHTML = `
            <span class="tamper-ico">⚠</span>
            <span class="tamper-text">${host.escHtml(TAMPER_BANNER_TEXT + detail)}</span>
            <button type="button" class="btn-ghost tamper-recheck" id="tamper-recheck-btn">Re-check</button>
          `;
          banner.classList.remove('hidden');
          const recheck = $('#tamper-recheck-btn');
          if (recheck) recheck.onclick = () => verifyAudit(true);
        }
      }
    }

    function renderAuditPopover() {
      const pop = $('#audit-seal-popover');
      if (!pop) return;
      const esc = host.escHtml;
      const escA = host.escAttr;

      if (!lastAuditReport) {
        pop.innerHTML = `
          <div class="popover-head">
            <span>Audit Seal</span>
            <span class="seal-state-chip offline">Offline</span>
          </div>
          <div class="popover-body-msg">
            Could not reach <code>POST /api/audit/verify</code>. Check that the Modesty gateway is running to verify the SHA-256 chain.
          </div>
          <div class="popover-actions">
            <button type="button" class="btn-ghost" id="audit-reverify-btn">Retry Verification</button>
          </div>
        `;
      } else {
        const r = lastAuditReport;
        const ok = r.ok !== false && r.valid !== false && !r.tampered;
        const total = r.total_records ?? r.total ?? r.records ?? r.count ?? 0;
        const verified = r.verified_records ?? r.verified ?? (ok ? total : 0);
        const headFull = String(r.head_hash || r.chain_head || r.head || '0000000000000000');
        const headShort = headFull.length > 16 ? headFull.slice(0, 16) + '…' : headFull;
        const checkedAt = r.checked_at || new Date().toLocaleTimeString();
        const brokenRef = r.broken_rowid ?? r.broken_at ?? r.broken_id;
        const detailMsg = r.message || r.error || '';
        const tamperText = TAMPER_BANNER_TEXT
          + (brokenRef != null
            ? ` (record #${brokenRef}${detailMsg ? `: ${detailMsg}` : ''})`
            : (detailMsg ? ` (${detailMsg})` : ''));

        pop.innerHTML = `
          <div class="popover-head">
            <span>Recording Seal</span>
            <span class="seal-state-chip ${ok ? 'ok' : 'bad'}">${ok ? '✓ Verified' : '⚠ Tampered'}</span>
          </div>
          ${ok ? '' : `<div class="popover-tamper-alert">${esc(tamperText)}</div>`}
          <div class="seal-metrics">
            <div class="seal-kv"><span>Records checked</span><strong>${esc(verified)} / ${esc(total)}</strong></div>
            <div class="seal-kv">
              <span>Chain head</span>
              <code title="${escA(headFull)}">${esc(headShort)}</code>
            </div>
            <div class="seal-kv"><span>Scope</span><strong>${esc(activeScope.label)}${activeScope.no_rsi_export ? ' 🔒' : ''}</strong></div>
            <div class="seal-kv"><span>Checked at</span><span>${esc(checkedAt)}</span></div>
          </div>
          <div class="popover-actions">
            <button type="button" class="btn-ghost" id="audit-reverify-btn">Re-check</button>
            <button type="button" class="btn-ghost" id="audit-copy-head-btn">Copy Hash</button>
            <button type="button" class="btn-primary" id="audit-export-proof-btn">Export Proof</button>
          </div>
        `;
      }

      const reBtn = $('#audit-reverify-btn');
      if (reBtn) reBtn.onclick = () => verifyAudit(true);

      const copyBtn = $('#audit-copy-head-btn');
      if (copyBtn && lastAuditReport) {
        copyBtn.onclick = () => {
          const hash = lastAuditReport.head_hash || lastAuditReport.chain_head || lastAuditReport.head || '';
          if (hash && navigator.clipboard) {
            navigator.clipboard.writeText(hash);
            copyBtn.textContent = 'Copied';
            setTimeout(() => { copyBtn.textContent = 'Copy Hash'; }, 1200);
          }
        };
      }

      const expBtn = $('#audit-export-proof-btn');
      if (expBtn && lastAuditReport) {
        expBtn.onclick = () => exportProofBundle(lastAuditReport);
      }
    }

    function exportProofBundle(report) {
      const bundle = {
        format: 'modesty-audit-proof-v1',
        exported_at: new Date().toISOString(),
        scope: activeScope.name,
        verified: report.ok !== false && report.valid !== false && !report.tampered,
        report,
      };
      const blob = new Blob([JSON.stringify(bundle, null, 2)], { type: 'application/json' });
      const url = URL.createObjectURL(blob);
      const a = document.createElement('a');
      a.href = url;
      a.download = `modesty-audit-proof-${new Date().toISOString().slice(0, 10)}.json`;
      document.body.appendChild(a);
      a.click();
      a.remove();
      setTimeout(() => URL.revokeObjectURL(url), 1000);
      host.showToast('Audit proof bundle exported.', 'ok');
    }

    async function verifyAudit(openPopover) {
      if (openPopover) {
        $('#audit-seal-wrap')?.classList.add('force-visible');
      }
      renderAuditSeal(null, 'checking');
      try {
        const res = await host.apiFetch('/api/audit/verify', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ scope: activeScope.name }),
        });
        if (!res.ok) throw new Error(`HTTP ${res.status}`);
        const d = await res.json();
        d.checked_at = new Date().toLocaleTimeString();
        lastAuditReport = d;
        renderAuditSeal(d, 'done');
      } catch {
        lastAuditReport = null;
        renderAuditSeal(null, 'offline');
      }

      if (openPopover) {
        closeAllPopovers();
        auditPopoverOpen = true;
        $('#audit-seal-wrap')?.classList.add('force-visible');
        const pop = $('#audit-seal-popover');
        if (pop) pop.classList.remove('hidden');
        $('#audit-seal-pill')?.setAttribute('aria-expanded', 'true');
        renderAuditPopover();
      } else if (auditPopoverOpen) {
        renderAuditPopover();
      }
      return lastAuditReport;
    }

    function init(studioHost) {
      host = studioHost;

      const scopePill = $('#scope-pill');
      if (scopePill) {
        scopePill.addEventListener('click', (e) => {
          e.stopPropagation();
          toggleScopeMenu();
        });
      }

      const scopePop = $('#scope-popover');
      if (scopePop) {
        scopePop.addEventListener('click', (e) => {
          const btn = e.target.closest('[data-pick-scope]');
          if (btn) {
            setActiveScope(btn.dataset.pickScope);
          }
        });
      }

      const sealPill = $('#audit-seal-pill');
      if (sealPill) {
        sealPill.addEventListener('click', (e) => {
          e.stopPropagation();
          if (auditPopoverOpen) {
            closeAllPopovers();
          } else {
            verifyAudit(true);
          }
        });
      }

      const auditVerifyPageBtn = $('#verify-audit-chain-btn');
      if (auditVerifyPageBtn) {
        auditVerifyPageBtn.addEventListener('click', (e) => {
          e.stopPropagation();
          verifyAudit(true);
        });
      }

      document.addEventListener('click', (e) => {
        if (!e.target.closest('#scope-control-wrap') && !e.target.closest('#audit-seal-wrap')) {
          closeAllPopovers();
        }
      });

      document.addEventListener('keydown', (e) => {
        if (e.key === 'Escape' && (scopeMenuOpen || auditPopoverOpen)) {
          closeAllPopovers();
        }
      });

      applyScopeVisuals();
      loadScopes();
      verifyAudit(false);
    }

    return {
      init,
      loadScopes,
      getActive,
      getScopes,
      setActiveScope,
      cycleScope,
      toggleScopeMenu,
      verifyAudit,
      closeAllPopovers,
      isRsiExportLocked: () => Boolean(activeScope.no_rsi_export),
      getLockReason: () => activeScope.lock_reason || '',
    };
  }

  window.StudioModules.ScopeFrame = createScopeFrame();
})();
