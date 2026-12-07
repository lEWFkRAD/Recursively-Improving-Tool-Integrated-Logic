/* Modesty Durable Long-Running Jobs Panel (Zero-Build, XSS-Safe)
 * - Quiet ambient chip in sidebar footer (hidden at 0 jobs; surfaces on running / awaiting_approval)
 * - Structured Job Inspector modal (Ctrl+Shift+J) with Pause / Resume / Stop / Kill controls
 * - Human-only parked step Approve / Deny actions (/api/jobs/:id/approve & /deny)
 * - Narrative vs Raw Journal toggle (all untrusted journal strings rendered via esc/textContent)
 */
(function () {
  'use strict';

  window.StudioModules = window.StudioModules || {};

  function fmtMs(ms) {
    const n = Number(ms || 0);
    if (n < 1000) return `${Math.round(n)}ms`;
    const s = Math.floor(n / 1000);
    if (s < 60) return `${s}s`;
    const m = Math.floor(s / 60);
    const remS = s % 60;
    if (m < 60) return `${m}m ${remS}s`;
    const h = Math.floor(m / 60);
    return `${h}h ${m % 60}m`;
  }

  function statusTone(status) {
    switch (status) {
      case 'running':
      case 'pending':
      case 'awaiting_handoff':
      case 'awaiting_verification':
        return 'live';
      case 'awaiting_approval':
      case 'budget_parked':
      case 'paused':
        return 'warn';
      case 'completed':
        return 'ok';
      case 'blocked':
      case 'failed':
      case 'killed':
      case 'needs_attention':
        return 'bad';
      default:
        return 'muted';
    }
  }

  function statusLabel(status) {
    return String(status || 'unknown').replace(/_/g, ' ');
  }

  function init(host) {
    const esc = (s) => host.escHtml(String(s ?? ''));
    const escA = (s) => host.escAttr(String(s ?? ''));

    const state = {
      jobs: [],
      summary: { total: 0, running: 0, awaiting_approval: 0, parked: 0, blocked: 0 },
      selectedId: null,
      detail: null,
      tab: 'steps', // steps | narrative | journal
      open: false,
      busyAction: false,
      refreshInFlight: false,
      pollTimer: null,
      pollErrorCount: 0,
    };

    const pillBtn = document.getElementById('jobs-pill-btn');

    function updateAmbientPill() {
      if (!pillBtn) return;
      const { total, running, awaiting_approval: waiting, blocked, parked } = state.summary;
      if (!total) {
        pillBtn.classList.add('hidden');
        return;
      }
      pillBtn.classList.remove('hidden', 'warn', 'live', 'bad');
      if (waiting > 0) {
        pillBtn.classList.add('warn');
        pillBtn.textContent = `${waiting} job approval`;
        pillBtn.title = `${waiting} long-running job awaiting your approval (Ctrl+Shift+J)`;
      } else if (blocked > 0) {
        pillBtn.classList.add('bad');
        pillBtn.textContent = `${blocked} job blocked`;
        pillBtn.title = `${blocked} job blocked or needs attention (Ctrl+Shift+J)`;
      } else if (running > 0) {
        pillBtn.classList.add('live');
        pillBtn.textContent = `${running} job running`;
        pillBtn.title = `${running} active long-running job (Ctrl+Shift+J)`;
      } else if (parked > 0) {
        pillBtn.classList.add('warn');
        pillBtn.textContent = `${parked} job parked`;
        pillBtn.title = `${parked} paused or budget-parked job (Ctrl+Shift+J)`;
      } else {
        pillBtn.textContent = `${total} ${total === 1 ? 'job' : 'jobs'}`;
        pillBtn.title = `Durable long-running jobs (Ctrl+Shift+J)`;
      }
    }

    function schedulePoll() {
      if (state.pollTimer) clearTimeout(state.pollTimer);
      const ms = state.pollErrorCount > 0
        ? Math.min(120000, 8000 * Math.pow(2, state.pollErrorCount))
        : 8000;
      state.pollTimer = setTimeout(() => {
        if (document.hidden) {
          schedulePoll();
          return;
        }
        refreshList(false);
      }, ms);
    }

    async function refreshList(force = false) {
      if (!force && document.hidden) {
        schedulePoll();
        return;
      }
      if (state.refreshInFlight) {
        if (force) state.refreshQueued = true;
        return;
      }
      state.refreshInFlight = true;
      state.refreshQueued = false;
      if (force) state.pollErrorCount = 0;
      try {
        const r = await host.apiFetch('/api/jobs');
        if (!r.ok) {
          state.pollErrorCount = Math.min(state.pollErrorCount + 1, 5);
          return;
        }
        const d = await r.json();
        if (!d || !d.ok) {
          state.pollErrorCount = Math.min(state.pollErrorCount + 1, 5);
          return;
        }
        state.pollErrorCount = 0;
        state.jobs = Array.isArray(d.jobs) ? d.jobs : [];
        state.summary = d.summary || { total: state.jobs.length, running: 0, awaiting_approval: 0, parked: 0, blocked: 0 };
        updateAmbientPill();
        if (state.open) {
          if (!state.selectedId && state.jobs.length) {
            state.selectedId = state.jobs[0].job_id;
          }
          if (state.selectedId) {
            await loadDetail(state.selectedId, false);
          }
          renderModal();
        }
      } catch {
        state.pollErrorCount = Math.min(state.pollErrorCount + 1, 5);
      } finally {
        state.refreshInFlight = false;
        if (state.refreshQueued) {
          state.refreshQueued = false;
          refreshList(true);
        } else {
          schedulePoll();
        }
      }
    }

    async function loadDetail(jobId, shouldRender = true) {
      if (!jobId) {
        state.detail = null;
        if (shouldRender) renderModal();
        return;
      }
      try {
        const r = await host.apiFetch(`/api/jobs/${encodeURIComponent(jobId)}?events_limit=120`);
        if (r.ok) {
          const d = await r.json();
          if (d && d.ok) state.detail = d;
        }
      } catch {}
      if (shouldRender) renderModal();
    }

    async function sendControl(jobId, control) {
      if (state.busyAction) return;
      state.busyAction = true;
      try {
        const r = await host.apiFetch(`/api/jobs/${encodeURIComponent(jobId)}/control`, {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ control }),
        });
        const d = await r.json().catch(() => ({}));
        if (r.ok && d.ok) {
          host.showToast(`Job control set to ${control}.`, 'ok');
          await refreshList(true);
        } else {
          host.showToast(d.error || `Failed to set control (${r.status})`, 'warn');
        }
      } catch (e) {
        host.showToast(`Control failed: ${e.message}`, 'warn');
      } finally {
        state.busyAction = false;
      }
    }

    async function decideStep(jobId, stepId, approve) {
      if (state.busyAction) return;
      state.busyAction = true;
      try {
        const path = approve ? 'approve' : 'deny';
        const r = await host.apiFetch(`/api/jobs/${encodeURIComponent(jobId)}/${path}`, {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify(stepId ? { step_id: stepId } : {}),
        });
        const d = await r.json().catch(() => ({}));
        if (r.ok && d.ok) {
          host.showToast(
            approve ? `Approved step ${d.step_id || ''}.` : `Denied step ${d.step_id || ''}.`,
            approve ? 'ok' : 'warn'
          );
          await refreshList(true);
        } else {
          host.showToast(d.error || `Decision failed (${r.status})`, 'warn');
        }
      } catch (e) {
        host.showToast(`Decision failed: ${e.message}`, 'warn');
      } finally {
        state.busyAction = false;
      }
    }

    function ensureModal() {
      let modal = document.getElementById('jobs-modal');
      if (!modal) {
        modal = document.createElement('div');
        modal.id = 'jobs-modal';
        modal.className = 'nocturne-modal-backdrop hidden';
        modal.setAttribute('role', 'dialog');
        modal.setAttribute('aria-modal', 'true');
        modal.setAttribute('aria-label', 'Durable Long-Running Jobs');
        modal.onclick = (e) => {
          if (e.target === modal) close();
        };
        document.body.appendChild(modal);
      }
      return modal;
    }

    function renderDetailBody(st, detail) {
      const steps = st.steps || [];
      const planSteps = st.plan?.steps || [];
      const curIdx = st.current_step;
      const curSpec = curIdx != null ? planSteps[curIdx] : null;
      const isAwaitingApproval = st.status === 'awaiting_approval';
      const isPaused = st.status === 'paused' || st.control === 'pause';
      const isTerminal = ['completed', 'failed', 'killed', 'stopped'].includes(st.status);

      const pin = st.plan?.pin || st.plan?.version_pin || {};
      const budget = st.plan?.budget || {};
      const verifyBadge =
        st.verification_passes === true
          ? '<span class="jobs-pill ok">✓ Independent Verifier Passed</span>'
          : st.verification_passes === false
            ? '<span class="jobs-pill bad">✗ Verifier Failed</span>'
            : '<span class="jobs-pill muted">Verifier Pending</span>';

      let tabContent = '';
      if (state.tab === 'steps') {
        tabContent = `
          <div class="jobs-steps-list">
            ${planSteps.map((spec, idx) => {
              const sState = steps[idx] || { status: 'pending', attempts: 0 };
              const isCur = curIdx === idx;
              const approved = (st.approvals || []).includes(spec.id);
              const denied = (st.denied || []).includes(spec.id);
              return `
                <div class="jobs-step-row ${isCur ? 'current' : ''} st-${escA(sState.status)}">
                  <div class="jobs-step-top">
                    <span class="jobs-step-id">${esc(spec.id)}</span>
                    <span class="jobs-step-cls">${esc(String(spec.class || 'plain').replace(/_/g, ' '))}</span>
                    <span class="jobs-step-st">${esc(sState.status)}${sState.attempts ? ` · #${Number(sState.attempts)}` : ''}</span>
                    ${approved ? '<span class="jobs-pill ok">approved</span>' : ''}
                    ${denied ? '<span class="jobs-pill bad">denied</span>' : ''}
                  </div>
                  <div class="jobs-step-desc">${esc(spec.title || spec.description || '')}</div>
                </div>
              `;
            }).join('')}
          </div>
        `;
      } else if (state.tab === 'narrative') {
        const entries = detail?.narrative || [];
        tabContent = entries.length
          ? `<div class="jobs-narrative-list">${entries.map((n) => `
              <div class="jobs-narr-row">
                <div class="jobs-narr-head">
                  <span class="jobs-step-cls">${esc(n.kind || 'note')}</span>
                  <span class="jobs-step-st">#${Number(n.id || n.seq || 0)}${n.provenance ? ` · ${esc(n.provenance)}` : ''}</span>
                </div>
                <div class="jobs-narr-body">${esc(n.text || n.body || '')}</div>
              </div>
            `).join('')}</div>`
          : '<div class="nocturne-empty">No verbatim narrative entries recorded yet.</div>';
      } else {
        const evs = detail?.events || [];
        tabContent = evs.length
          ? `<div class="jobs-journal-list">${evs.slice().reverse().map((ev) => `
              <div class="jobs-journal-row">
                <span class="jobs-j-seq">#${Number(ev.seq || 0)}</span>
                <span class="jobs-j-kind">${esc(ev.kind || 'event')}</span>
                <span class="jobs-j-actor">${esc(ev.role || ev.actor_role || '')}</span>
                <span class="jobs-j-payload">${esc(typeof ev.payload === 'string' ? ev.payload : JSON.stringify(ev.payload || {}))}</span>
              </div>
            `).join('')}</div>`
          : '<div class="nocturne-empty">No journal events available.</div>';
      }

      return `
        <div class="jobs-detail-head">
          <div>
            <div class="jobs-detail-goal">${esc(st.plan?.goal || st.job_id)}</div>
            <div class="jobs-detail-meta">
              <code>${esc(st.job_id)}</code> · scope <strong>${esc(st.plan?.scope || 'code')}</strong> ·
              ${Number(st.steps_done || 0)}/${planSteps.length} steps ·
              active ${esc(fmtMs(st.active_wall_ms))} ·
              passes ${Number(st.loop_passes_used || 0)}${budget.max_loop_passes ? `/${Number(budget.max_loop_passes)}` : ''}
            </div>
          </div>
          <span class="jobs-pill ${statusTone(st.status)}">${esc(statusLabel(st.status))}</span>
        </div>

        ${st.block_reason ? `<div class="jobs-alert bad"><strong>Blocked:</strong> ${esc(st.block_reason)}</div>` : ''}

        ${isAwaitingApproval && curSpec ? `
          <div class="jobs-alert warn">
            <div class="jobs-alert-copy">
              <strong>Human Approval Required (${esc(curSpec.id)})</strong>
              <div>${esc(curSpec.title || curSpec.description || 'Waiting for your approval before continuing.')}</div>
            </div>
            <div class="jobs-alert-actions">
              <button type="button" class="btn-primary btn-xs" id="job-approve-btn" data-step="${escA(curSpec.id)}">Approve Step</button>
              <button type="button" class="btn-ghost btn-xs" id="job-deny-btn" data-step="${escA(curSpec.id)}">Deny</button>
            </div>
          </div>
        ` : ''}

        <div class="jobs-control-bar">
          <div class="jobs-control-btns">
            ${!isTerminal ? (isPaused
              ? '<button type="button" class="btn-primary btn-xs" data-job-ctrl="run">▶ Resume</button>'
              : '<button type="button" class="btn-ghost btn-xs" data-job-ctrl="pause">⏸ Pause</button>') : ''}
            ${!isTerminal ? '<button type="button" class="btn-ghost btn-xs" data-job-ctrl="stop">⏹ Stop at Checkpoint</button>' : ''}
            ${!isTerminal ? '<button type="button" class="btn-ghost btn-xs jobs-danger-btn" data-job-ctrl="kill">✕ Kill</button>' : ''}
          </div>
          <div class="jobs-pin-meta">
            ${verifyBadge}
            ${(pin.engine || pin.weights_id) ? `<span class="jobs-pill muted">${esc(pin.engine || pin.weights_id)}${pin.overlay_id ? ` · ${esc(pin.overlay_id)}` : ''}</span>` : ''}
          </div>
        </div>

        <div class="jobs-subtabs">
          <button type="button" class="nocturne-chip ${state.tab === 'steps' ? 'active' : ''}" data-jtab="steps">Milestones (${planSteps.length})</button>
          <button type="button" class="nocturne-chip ${state.tab === 'narrative' ? 'active' : ''}" data-jtab="narrative">Narrative (${(detail?.narrative || []).length})</button>
          <button type="button" class="nocturne-chip ${state.tab === 'journal' ? 'active' : ''}" data-jtab="journal">Raw Journal (${(detail?.events || []).length})</button>
        </div>

        <div class="jobs-tab-body">${tabContent}</div>
      `;
    }

    function renderModal() {
      const modal = ensureModal();
      const selected = state.detail?.state || state.jobs.find((j) => j.job_id === state.selectedId) || null;
      const sig = JSON.stringify({
        tab: state.tab,
        selectedId: state.selectedId,
        jobs: state.jobs,
        detail: state.detail,
      });
      if (modal.dataset.renderSig === sig && modal.firstElementChild) {
        return;
      }
      const prevListScroll = modal.querySelector('.jobs-list-col')?.scrollTop || 0;
      const prevBodyScroll = modal.querySelector('.jobs-tab-body')?.scrollTop || 0;
      modal.dataset.renderSig = sig;

      modal.innerHTML = `
        <div class="nocturne-modal wide jobs-modal-shell">
          <div class="nocturne-modal-head">
            <div>
              <h3>Durable Long-Running Jobs</h3>
              <div class="nocturne-modal-sub">Background tasks that pause for your approval before sensitive steps and resume where they left off.</div>
            </div>
            <div style="display:flex;gap:8px;align-items:center;">
              <button type="button" class="nocturne-mini-btn" id="jobs-refresh-btn">↻ Refresh</button>
              <button type="button" class="icon-btn" id="jobs-close-btn" aria-label="Close" title="Close (Esc)">×</button>
            </div>
          </div>
          <div class="jobs-layout">
            <div class="jobs-list-col">
              ${state.jobs.length ? state.jobs.map((j) => `
                <button type="button" class="jobs-list-item ${j.job_id === state.selectedId ? 'active' : ''}" data-job-id="${escA(j.job_id)}">
                  <div class="jobs-list-top">
                    <span class="jobs-pill ${statusTone(j.status)}">${esc(statusLabel(j.status))}</span>
                    <span class="jobs-list-steps">${Number(j.steps_done || 0)}/${(j.plan?.steps || []).length}</span>
                  </div>
                  <div class="jobs-list-goal">${esc(j.plan?.goal || j.job_id)}</div>
                  <div class="jobs-list-sub">${esc(j.plan?.scope || 'code')} · active ${esc(fmtMs(j.active_wall_ms))}</div>
                </button>
              `).join('') : '<div class="nocturne-empty">No background jobs yet. Ask Modesty to start a long-running task.</div>'}
            </div>
            <div class="jobs-detail-col">
              ${selected ? renderDetailBody(selected, state.detail) : '<div class="nocturne-empty">Select a job to inspect milestones, narrative, and controls.</div>'}
            </div>
          </div>
        </div>
      `;

      modal.querySelector('#jobs-close-btn')?.addEventListener('click', close);
      modal.querySelector('#jobs-refresh-btn')?.addEventListener('click', () => refreshList(true));
      modal.querySelectorAll('[data-job-id]').forEach((btn) => {
        btn.addEventListener('click', () => {
          state.selectedId = btn.dataset.jobId;
          loadDetail(state.selectedId, true);
        });
      });
      modal.querySelectorAll('[data-jtab]').forEach((btn) => {
        btn.addEventListener('click', () => {
          state.tab = btn.dataset.jtab;
          renderModal();
        });
      });
      modal.querySelectorAll('[data-job-ctrl]').forEach((btn) => {
        btn.addEventListener('click', () => {
          if (selected) sendControl(selected.job_id, btn.dataset.jobCtrl);
        });
      });
      modal.querySelector('#job-approve-btn')?.addEventListener('click', (e) => {
        if (selected) decideStep(selected.job_id, e.currentTarget.dataset.step, true);
      });
      modal.querySelector('#job-deny-btn')?.addEventListener('click', (e) => {
        if (selected) decideStep(selected.job_id, e.currentTarget.dataset.step, false);
      });
      const listCol = modal.querySelector('.jobs-list-col');
      if (listCol && prevListScroll > 0) listCol.scrollTop = prevListScroll;
      const tabBody = modal.querySelector('.jobs-tab-body');
      if (tabBody && prevBodyScroll > 0) tabBody.scrollTop = prevBodyScroll;
    }

    function open(jobId) {
      state.open = true;
      if (jobId) state.selectedId = jobId;
      const modal = ensureModal();
      modal.classList.remove('hidden');
      renderModal();
      window.StudioModules?.ModalManager?.open?.(modal, close, { initialFocus: '#jobs-close-btn' });
      refreshList(true);
    }

    function close() {
      state.open = false;
      const modal = document.getElementById('jobs-modal');
      if (modal) {
        modal.classList.add('hidden');
        window.StudioModules?.ModalManager?.close?.(modal);
      }
    }

    function toggle() {
      if (state.open) close();
      else open();
    }

    pillBtn?.addEventListener('click', () => open());

    document.addEventListener('keydown', (e) => {
      if ((e.ctrlKey || e.metaKey) && e.shiftKey && e.key.toLowerCase() === 'j') {
        e.preventDefault();
        toggle();
      }
    });

    document.addEventListener('visibilitychange', () => {
      if (!document.hidden && state.pollErrorCount === 0) {
        refreshList(false);
      }
    });

    refreshList(true);

    return {
      open,
      close,
      toggle,
      isOpen: () => state.open,
      refresh: refreshList,
    };
  }

  window.StudioModules.JobsPanel = {
    _api: null,
    init(host) {
      this._api = init(host);
      return this._api;
    },
    open(id) { this._api?.open?.(id); },
    close() { this._api?.close?.(); },
    toggle() { this._api?.toggle?.(); },
    isOpen() { return Boolean(this._api?.isOpen?.()); },
    refresh() { return this._api?.refresh?.(); },
  };
})();
