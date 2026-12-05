/* =========================================================================
   Modesty Studio — Subagent Fleet Dock, Live Stream Inspector & Steering
   Zero-build vanilla JS module; registered on window.StudioModules.SubagentsPanel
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

  function fmtElapsed(ms) {
    const n = Number(ms);
    if (!Number.isFinite(n) || n <= 0) return '0.0s';
    const sec = n / 1000;
    if (sec < 60) return `${sec.toFixed(1)}s`;
    const m = Math.floor(sec / 60);
    const s = Math.floor(sec % 60);
    return `${m}m${String(s).padStart(2, '0')}s`;
  }

  function isActiveStatus(status) {
    const s = String(status || '').toLowerCase();
    return s === 'running' || s === 'paused';
  }

  function statusTone(status) {
    const s = String(status || '').toLowerCase();
    if (s === 'running') return 'running';
    if (s === 'paused') return 'paused';
    if (s === 'done' || s === 'stopped') return 'done';
    if (s === 'interrupted' || s === 'timeout') return 'warn';
    return 'err';
  }

  function statusLabel(status) {
    const s = String(status || '').toLowerCase();
    if (s === 'running') return 'Running';
    if (s === 'paused') return 'Paused';
    if (s === 'done') return 'Done';
    if (s === 'stopped') return 'Stopped';
    if (s === 'killed') return 'Killed';
    if (s === 'cancelled') return 'Cancelled';
    if (s === 'timeout') return 'Timed out';
    if (s === 'interrupted') return 'Interrupted';
    if (s === 'error' || s === 'failed') return 'Error';
    return status || 'Unknown';
  }

  function init(host) {
    const state = {
      allSubagents: [],
      sessionSubagents: [],
      summary: { total: 0, running: 0, paused: 0, done: 0, error: 0, max_concurrent: 4 },
      open: false,
      filter: 'session', // 'session' | 'all' | 'active'
      selectedId: null,
      detail: null, // { subagent, events, messages }
      tab: 'trace', // 'trace' | 'summary' | 'transcript'
      spawnOpen: false,
      dockCollapsed: false,
      quickSteerId: null,
      liveDeltaText: '',
      liveDeltaKind: '',
      streamAbort: null,
      streamForId: null,
      busyAction: false,
      pollTimer: null,
    };

    function currentSessionId() {
      return host.getSessionId?.() || '';
    }

    function updateFooterPill() {
      const btn = document.getElementById('subagents-pill-btn');
      if (!btn) return;
      const running = state.summary.running || 0;
      const paused = state.summary.paused || 0;
      const active = running + paused;
      const total = state.allSubagents.length;
      if (total === 0) {
        btn.classList.add('hidden');
        return;
      }
      btn.classList.remove('hidden');
      btn.classList.toggle('is-active', running > 0);
      btn.classList.toggle('is-warn', running === 0 && paused > 0);
      let label = `${total} agent${total === 1 ? '' : 's'}`;
      if (running > 0) label = `${running}/${state.summary.max_concurrent || 4} running`;
      else if (paused > 0) label = `${paused} paused`;
      btn.innerHTML = `<span class="bg-dot" aria-hidden="true"></span><span>${esc(label)}</span>`;
      btn.title = `Subagent Fleet (${active} active, ${total} total) · Ctrl+Shift+A`;
    }

    function renderDock() {
      const dock = document.getElementById('subagents-dock');
      if (!dock) return;
      const sid = currentSessionId();
      const items = sid
        ? state.sessionSubagents
        : state.allSubagents.filter((s) => isActiveStatus(s.status));

      if (!items.length) {
        dock.classList.add('hidden');
        dock.innerHTML = '';
        return;
      }

      const activeItems = items.filter((s) => isActiveStatus(s.status));
      const maxSlots = state.summary.max_concurrent || 4;
      const totalActive = (state.summary.running || 0) + (state.summary.paused || 0);
      const visible = items.slice(0, 6);

      dock.classList.remove('hidden');
      dock.classList.toggle('collapsed', state.dockCollapsed);

      const headerHtml = `
        <div class="subagents-dock-head">
          <button type="button" class="subagents-dock-toggle" data-sa-action="toggle-dock" aria-expanded="${!state.dockCollapsed}">
            <span class="subagents-dock-led ${activeItems.length > 0 ? 'running' : 'done'}" aria-hidden="true"></span>
            <span class="subagents-dock-title">Subagents</span>
            <span class="subagents-dock-count">${activeItems.length > 0 ? `${activeItems.length} active · ` : ''}${items.length} in thread · ${totalActive}/${maxSlots} slots</span>
            <span class="subagents-dock-chev">${state.dockCollapsed ? '▸' : '▾'}</span>
          </button>
          <div class="subagents-dock-actions">
            <button type="button" class="subagents-mini-btn" data-sa-action="open-spawn" title="Delegate a subtask directly">+ Delegate</button>
            <button type="button" class="subagents-mini-btn" data-sa-action="open-fleet" title="Open Subagent Fleet (Ctrl+Shift+A)">Fleet ↗</button>
          </div>
        </div>
      `;

      if (state.dockCollapsed) {
        dock.innerHTML = headerHtml;
        return;
      }

      const cardsHtml = visible.map((s) => {
        const tone = statusTone(s.status);
        const active = isActiveStatus(s.status);
        const pct = s.max_steps > 0 ? Math.min(100, Math.round((s.step / s.max_steps) * 100)) : (active ? 18 : 100);
        const stepTxt = s.max_steps > 0 ? `${s.step}/${s.max_steps}` : '—';
        const showQuick = state.quickSteerId === s.id;
        return `
          <div class="subagent-card tone-${tone}" data-sa-id="${esc(s.id)}">
            <div class="subagent-card-top" data-sa-action="inspect" data-sa-id="${esc(s.id)}">
              <span class="subagent-card-dot tone-${tone}" aria-hidden="true"></span>
              <span class="subagent-card-role">${esc(s.role)}</span>
              ${s.read_only ? '<span class="subagent-tag">RO</span>' : '<span class="subagent-tag rw">RW</span>'}
              <span class="subagent-card-meta">${esc(stepTxt)} · ${s.tir_hops || 0}h · ${fmtElapsed(s.elapsed_ms)}</span>
            </div>
            <div class="subagent-card-progress"><div class="subagent-card-progress-fill tone-${tone}" style="width:${pct}%"></div></div>
            <div class="subagent-card-activity" title="${esc(s.last_activity || s.prompt_preview || '')}">${esc(s.last_activity || s.prompt_preview || statusLabel(s.status))}</div>
            <div class="subagent-card-controls">
              <button type="button" class="subagent-ctrl-btn primary" data-sa-action="toggle-quick-steer" data-sa-id="${esc(s.id)}" title="${active ? 'Steer mid-run' : 'Send follow-up task'}">${active ? '↗ Steer' : '↻ Follow up'}</button>
              ${active ? `<button type="button" class="subagent-ctrl-btn" data-sa-action="control" data-sa-ctrl="${s.status === 'paused' ? 'resume' : 'pause'}" data-sa-id="${esc(s.id)}" title="${s.status === 'paused' ? 'Resume' : 'Pause'}">${s.status === 'paused' ? '▶' : '⏸'}</button>` : ''}
              ${active ? `<button type="button" class="subagent-ctrl-btn" data-sa-action="control" data-sa-ctrl="stop" data-sa-id="${esc(s.id)}" title="Stop gracefully & summarize">■</button>` : ''}
              ${active ? `<button type="button" class="subagent-ctrl-btn danger" data-sa-action="control" data-sa-ctrl="kill" data-sa-id="${esc(s.id)}" title="Kill immediately">✕</button>` : ''}
              <button type="button" class="subagent-ctrl-btn" data-sa-action="inspect" data-sa-id="${esc(s.id)}" title="Inspect live trace & summary">Inspect</button>
            </div>
            ${showQuick ? `
              <form class="subagent-quick-steer" data-sa-quick-form="${esc(s.id)}">
                <input type="text" class="subagent-quick-input" placeholder="${active ? 'Redirect this subagent…' : 'Follow up with preserved context…'}" autocomplete="off" />
                ${active ? `<label class="subagent-int-toggle" title="Interrupt current LLM step immediately"><input type="checkbox" class="subagent-int-cb" checked /><span>⚡Now</span></label>` : ''}
                <button type="submit" class="subagent-ctrl-btn primary">Send</button>
              </form>
            ` : ''}
          </div>
        `;
      }).join('');

      dock.innerHTML = `${headerHtml}<div class="subagents-dock-grid">${cardsHtml}</div>`;
      if (state.quickSteerId) {
        dock.querySelector('.subagent-quick-input')?.focus();
      }
    }

    function ensureModal() {
      let backdrop = document.getElementById('subagents-modal');
      if (backdrop) return backdrop;
      backdrop = document.createElement('div');
      backdrop.id = 'subagents-modal';
      backdrop.className = 'nocturne-modal-backdrop hidden';
      backdrop.setAttribute('role', 'dialog');
      backdrop.setAttribute('aria-modal', 'true');
      backdrop.setAttribute('aria-label', 'Subagent Fleet');
      backdrop.innerHTML = `
        <div class="nocturne-modal wide subagents-modal">
          <div class="nocturne-modal-head">
            <div class="subagents-modal-title-wrap">
              <h3>Subagent Fleet</h3>
              <span class="subagents-modal-slots" id="sa-modal-slots">0/4 slots</span>
            </div>
            <div class="subagents-modal-head-actions">
              <button type="button" class="btn-secondary small" id="sa-modal-spawn-btn">+ Spawn Subagent</button>
              <button type="button" class="btn-secondary small" id="sa-modal-refresh-btn">Refresh</button>
              <button type="button" class="icon-btn" id="sa-modal-close-btn" aria-label="Close">✕</button>
            </div>
          </div>
          <div class="subagents-modal-body">
            <aside class="subagents-modal-list">
              <div class="subagents-filter-bar" id="sa-filter-bar">
                <button type="button" class="sa-filter-btn active" data-sa-filter="session">This Thread</button>
                <button type="button" class="sa-filter-btn" data-sa-filter="active">Active</button>
                <button type="button" class="sa-filter-btn" data-sa-filter="all">All</button>
              </div>
              <div class="subagents-list-items" id="sa-modal-list-items"></div>
            </aside>
            <section class="subagents-modal-detail" id="sa-modal-detail"></section>
          </div>
        </div>
      `;
      document.body.appendChild(backdrop);

      backdrop.addEventListener('click', (e) => {
        if (e.target === backdrop) close();
      });
      backdrop.querySelector('#sa-modal-close-btn').onclick = () => close();
      backdrop.querySelector('#sa-modal-refresh-btn').onclick = () => {
        refresh(true);
        if (state.selectedId) loadDetail(state.selectedId);
      };
      backdrop.querySelector('#sa-modal-spawn-btn').onclick = () => {
        state.spawnOpen = !state.spawnOpen;
        renderModal();
        if (state.spawnOpen) {
          backdrop.querySelector('#sa-spawn-prompt')?.focus();
        }
      };
      backdrop.querySelector('#sa-filter-bar').addEventListener('click', (e) => {
        const b = e.target.closest('[data-sa-filter]');
        if (!b) return;
        state.filter = b.dataset.saFilter;
        state.spawnOpen = false;
        renderModal();
      });
      backdrop.querySelector('#sa-modal-list-items').addEventListener('click', (e) => {
        const row = e.target.closest('[data-sa-select]');
        if (!row) return;
        const id = row.dataset.saSelect;
        state.spawnOpen = false;
        selectSubagent(id);
      });
      backdrop.querySelector('#sa-modal-detail').addEventListener('click', (e) => {
        const tabBtn = e.target.closest('[data-sa-tab]');
        if (tabBtn) {
          state.tab = tabBtn.dataset.saTab;
          renderDetailPane();
          return;
        }
        const ctrlBtn = e.target.closest('[data-sa-ctrl]');
        if (ctrlBtn && state.selectedId) {
          sendControl(state.selectedId, ctrlBtn.dataset.saCtrl);
          return;
        }
        const presetBtn = e.target.closest('[data-sa-role-preset]');
        if (presetBtn) {
          const roleInput = backdrop.querySelector('#sa-spawn-role');
          const roCheck = backdrop.querySelector('#sa-spawn-ro');
          const preset = presetBtn.dataset.saRolePreset;
          if (roleInput) roleInput.value = preset;
          if (roCheck) roCheck.checked = (preset === 'researcher' || preset === 'security-reviewer');
          return;
        }
      });
      backdrop.querySelector('#sa-modal-detail').addEventListener('submit', async (e) => {
        e.preventDefault();
        if (e.target.id === 'sa-steer-form' && state.selectedId) {
          const input = e.target.querySelector('#sa-steer-input');
          const intCb = e.target.querySelector('#sa-steer-interrupt');
          const msg = (input?.value || '').trim();
          if (!msg) return;
          const ok = await sendSteer(state.selectedId, msg, Boolean(intCb?.checked));
          if (ok && input) input.value = '';
        } else if (e.target.id === 'sa-spawn-form') {
          const role = (e.target.querySelector('#sa-spawn-role')?.value || 'researcher').trim();
          const prompt = (e.target.querySelector('#sa-spawn-prompt')?.value || '').trim();
          const readOnly = Boolean(e.target.querySelector('#sa-spawn-ro')?.checked);
          const maxSteps = Number(e.target.querySelector('#sa-spawn-steps')?.value || 8);
          const model = (e.target.querySelector('#sa-spawn-model')?.value || '').trim();
          if (!prompt) {
            host.showToast?.('Enter a subtask prompt first.', 'warn');
            return;
          }
          await spawnDirect({ role, persona: role, prompt, read_only: readOnly, max_steps: maxSteps, model: model || undefined });
        }
      });

      return backdrop;
    }

    function filteredModalItems() {
      const sid = currentSessionId();
      if (state.filter === 'session' && sid) {
        return state.sessionSubagents;
      }
      if (state.filter === 'active') {
        return state.allSubagents.filter((s) => isActiveStatus(s.status));
      }
      return state.allSubagents;
    }

    function renderModal() {
      const backdrop = document.getElementById('subagents-modal');
      if (!backdrop || !state.open) return;

      const slotsEl = backdrop.querySelector('#sa-modal-slots');
      if (slotsEl) {
        const act = (state.summary.running || 0) + (state.summary.paused || 0);
        slotsEl.textContent = `${act}/${state.summary.max_concurrent || 4} active slots · ${state.allSubagents.length} total`;
      }

      backdrop.querySelectorAll('.sa-filter-btn').forEach((b) => {
        b.classList.toggle('active', b.dataset.saFilter === state.filter);
      });

      const items = filteredModalItems();
      const listEl = backdrop.querySelector('#sa-modal-list-items');
      if (listEl) {
        if (!items.length) {
          listEl.innerHTML = `<div class="sa-empty-list">No subagents in this view.<br/><span class="muted">Click "+ Spawn Subagent" to delegate directly.</span></div>`;
        } else {
          listEl.innerHTML = items.map((s) => {
            const tone = statusTone(s.status);
            const active = isActiveStatus(s.status);
            const pct = s.max_steps > 0 ? Math.min(100, Math.round((s.step / s.max_steps) * 100)) : (active ? 15 : 100);
            const sel = s.id === state.selectedId;
            return `
              <button type="button" class="sa-list-row ${sel ? 'selected' : ''}" data-sa-select="${esc(s.id)}">
                <div class="sa-list-row-top">
                  <span class="subagent-card-dot tone-${tone}"></span>
                  <span class="sa-list-role">${esc(s.role)}</span>
                  ${s.read_only ? '<span class="subagent-tag">RO</span>' : '<span class="subagent-tag rw">RW</span>'}
                  <span class="sa-list-time">${fmtElapsed(s.elapsed_ms)}</span>
                </div>
                <div class="sa-list-progress"><div class="subagent-card-progress-fill tone-${tone}" style="width:${pct}%"></div></div>
                <div class="sa-list-sub">${esc(s.last_activity || s.prompt_preview || statusLabel(s.status))}</div>
              </button>
            `;
          }).join('');
        }
      }

      renderDetailPane();
    }

    function renderSpawnForm() {
      const models = host.getLastModelsData?.()?.models || [];
      const modelOptions = ['<option value="">Default (current model)</option>']
        .concat(models.map((m) => `<option value="${esc(m.id || m.name)}">${esc(m.label || m.id || m.name)}</option>`))
        .join('');
      return `
        <form id="sa-spawn-form" class="sa-spawn-form">
          <div class="sa-detail-head">
            <h4>Spawn Specialist Subagent</h4>
            <p class="sa-detail-sub">Runs concurrently on its own GPU slot while you continue working. You can watch live steps and steer it anytime.</p>
          </div>
          <div class="sa-preset-row">
            <button type="button" class="sa-preset-chip" data-sa-role-preset="researcher">Researcher (RO)</button>
            <button type="button" class="sa-preset-chip" data-sa-role-preset="coder">Coder (RW)</button>
            <button type="button" class="sa-preset-chip" data-sa-role-preset="security-reviewer">Security Reviewer (RO)</button>
            <button type="button" class="sa-preset-chip" data-sa-role-preset="accountant">Accountant</button>
          </div>
          <div class="sa-form-grid">
            <label class="sa-field">
              <span>Role / Specialist</span>
              <input id="sa-spawn-role" type="text" value="researcher" required />
            </label>
            <label class="sa-field">
              <span>Max Steps</span>
              <input id="sa-spawn-steps" type="number" min="1" max="20" value="8" />
            </label>
            <label class="sa-field">
              <span>Model Override</span>
              <select id="sa-spawn-model">${modelOptions}</select>
            </label>
            <label class="sa-field sa-field-check">
              <input id="sa-spawn-ro" type="checkbox" checked />
              <span>Read-only (no file mutations)</span>
            </label>
          </div>
          <label class="sa-field">
            <span>Subtask Prompt</span>
            <textarea id="sa-spawn-prompt" rows="5" placeholder="Describe the focused task, target files, and what you want returned…"></textarea>
          </label>
          <div class="sa-form-actions">
            <button type="submit" class="btn-primary">⚡ Launch Subagent</button>
          </div>
        </form>
      `;
    }

    function renderDetailPane() {
      const pane = document.querySelector('#sa-modal-detail');
      if (!pane) return;

      if (state.spawnOpen) {
        pane.innerHTML = renderSpawnForm();
        return;
      }

      const d = state.detail;
      const info = d?.subagent || state.allSubagents.find((s) => s.id === state.selectedId);
      if (!info) {
        pane.innerHTML = `<div class="sa-empty-detail">Select a subagent from the left to watch live trace, read its summary, or steer it.<br/><br/><button type="button" class="btn-primary" onclick="document.getElementById('sa-modal-spawn-btn')?.click()">+ Spawn Subagent</button></div>`;
        return;
      }

      const tone = statusTone(info.status);
      const active = isActiveStatus(info.status);
      const pct = info.max_steps > 0 ? Math.min(100, Math.round((info.step / info.max_steps) * 100)) : (active ? 15 : 100);
      const events = d?.events || [];
      const messages = d?.messages || [];

      let tabBody = '';
      if (state.tab === 'trace') {
        const rows = events.map((ev) => {
          const okCls = ev.ok === false ? 'err' : (ev.kind === 'steer' ? 'steer' : (ev.kind === 'tir_hop' ? 'tir' : ''));
          return `
            <div class="sa-trace-row ${okCls}">
              <span class="sa-trace-ts">+${fmtElapsed(ev.elapsed_ms)}</span>
              <span class="sa-trace-kind">${esc(ev.kind)}</span>
              <div class="sa-trace-body">
                <div class="sa-trace-lbl">${esc(ev.label)}</div>
                ${ev.detail ? `<div class="sa-trace-det">${esc(ev.detail)}</div>` : ''}
              </div>
            </div>
          `;
        }).join('');
        const liveStreamBox = (active && state.liveDeltaText)
          ? `<div class="sa-live-delta"><div class="sa-live-delta-head">Live ${esc(state.liveDeltaKind || 'stream')}…</div><pre>${esc(state.liveDeltaText.slice(-1600))}</pre></div>`
          : '';
        tabBody = `<div class="sa-trace-list">${rows || '<div class="sa-empty-sub">Waiting for trace events…</div>'}${liveStreamBox}</div>`;
      } else if (state.tab === 'summary') {
        const md = info.summary && info.summary.trim()
          ? (host.renderMarkdown ? host.renderMarkdown(info.summary, false) : `<pre>${esc(info.summary)}</pre>`)
          : '<div class="sa-empty-sub">No summary yet — subagent is still working.</div>';
        tabBody = `<div class="sa-summary-md">${md}</div>`;
      } else {
        const visibleMsgs = messages.filter((m) => m.role !== 'system');
        if (!visibleMsgs.length) {
          tabBody = `<div class="sa-empty-sub">Prompt:\n<pre>${esc(info.prompt || info.prompt_preview || '')}</pre></div>`;
        } else {
          tabBody = `<div class="sa-transcript">${visibleMsgs.map((m) => `
            <div class="sa-msg role-${esc(m.role)}">
              <div class="sa-msg-role">${esc(m.role)}${m.name ? ` · ${esc(m.name)}` : ''}</div>
              <pre class="sa-msg-text">${esc(String(m.content || '').slice(0, 4000))}</pre>
            </div>
          `).join('')}</div>`;
        }
      }

      pane.innerHTML = `
        <div class="sa-detail-wrap">
          <div class="sa-detail-head">
            <div class="sa-detail-title-row">
              <span class="subagent-card-dot tone-${tone}"></span>
              <h4>${esc(info.role)}</h4>
              <code class="sa-id-code">${esc(info.id)}</code>
              <span class="sa-status-pill tone-${tone}">${esc(statusLabel(info.status))}</span>
              ${info.read_only ? '<span class="subagent-tag">READ-ONLY</span>' : '<span class="subagent-tag rw">WRITE</span>'}
            </div>
            <div class="sa-detail-metrics">
              <span>Step ${info.step || 0}/${info.max_steps || 8}</span>
              <span>·</span>
              <span>${info.tir_hops || 0} TIR hops</span>
              <span>·</span>
              <span>${info.tool_calls || 0} tools</span>
              <span>·</span>
              <span>${info.steering_count || 0} steers</span>
              <span>·</span>
              <span>${fmtElapsed(info.elapsed_ms)}</span>
              ${info.model ? `<span>·</span><span>${esc(info.model)}</span>` : ''}
            </div>
            <div class="sa-detail-progress"><div class="subagent-card-progress-fill tone-${tone}" style="width:${pct}%"></div></div>
            <div class="sa-detail-prompt" title="${esc(info.prompt || info.prompt_preview || '')}">${esc(info.prompt_preview || info.prompt || '')}</div>
            <div class="sa-detail-controls">
              ${active ? `<button type="button" class="btn-secondary small" data-sa-ctrl="${info.status === 'paused' ? 'resume' : 'pause'}">${info.status === 'paused' ? '▶ Resume' : '⏸ Pause'}</button>` : ''}
              ${active ? `<button type="button" class="btn-secondary small" data-sa-ctrl="stop">■ Stop & Summarize</button>` : ''}
              ${active ? `<button type="button" class="btn-secondary small danger" data-sa-ctrl="kill">✕ Kill</button>` : ''}
            </div>
          </div>

          <div class="sa-detail-tabs">
            <button type="button" class="sa-tab-btn ${state.tab === 'trace' ? 'active' : ''}" data-sa-tab="trace">Live Trace (${events.length})</button>
            <button type="button" class="sa-tab-btn ${state.tab === 'summary' ? 'active' : ''}" data-sa-tab="summary">Summary</button>
            <button type="button" class="sa-tab-btn ${state.tab === 'transcript' ? 'active' : ''}" data-sa-tab="transcript">Transcript (${Math.max(0, messages.length - 1)})</button>
          </div>

          <div class="sa-detail-scroll">${tabBody}</div>

          <form id="sa-steer-form" class="sa-steer-bar">
            <input id="sa-steer-input" type="text" placeholder="${active ? 'Steer this subagent mid-run…' : 'Send a follow-up task (resumes with full context)…'}" autocomplete="off" />
            ${active ? `<label class="subagent-int-toggle" title="Interrupt the in-flight LLM step immediately"><input id="sa-steer-interrupt" type="checkbox" checked /><span>⚡ Interrupt now</span></label>` : ''}
            <button type="submit" class="btn-primary small">${active ? '↗ Steer' : '↻ Continue'}</button>
          </form>
        </div>
      `;
    }

    function stopDetailStream() {
      if (state.streamAbort) {
        try { state.streamAbort.abort(); } catch {}
        state.streamAbort = null;
      }
      state.streamForId = null;
      state.liveDeltaText = '';
      state.liveDeltaKind = '';
    }

    async function startDetailStream(id) {
      if (!id) return;
      if (state.streamForId === id && state.streamAbort) return;
      stopDetailStream();
      const ctrl = new AbortController();
      state.streamAbort = ctrl;
      state.streamForId = id;
      try {
        const res = await host.apiFetch(`/api/subagents/${encodeURIComponent(id)}/stream`, {
          method: 'GET',
          signal: ctrl.signal,
        });
        if (!res.ok || !res.body) return;
        const reader = res.body.getReader();
        const decoder = new TextDecoder();
        let buf = '';
        while (true) {
          const { value, done } = await reader.read();
          if (done) break;
          buf += decoder.decode(value, { stream: true });
          const frames = buf.split('\n\n');
          buf = frames.pop() || '';
          for (const frame of frames) {
            for (const line of frame.split('\n')) {
              if (!line.startsWith('data:')) continue;
              const raw = line.slice(5).trim();
              if (!raw) continue;
              let ev;
              try { ev = JSON.parse(raw); } catch { continue; }
              if (ev.event === 'snapshot') {
                state.detail = {
                  subagent: ev.subagent,
                  events: ev.events || [],
                  messages: ev.messages || [],
                };
                upsertLocalInfo(ev.subagent);
                renderModal();
              } else if (ev.event === 'trace') {
                if (state.detail && state.detail.subagent?.id === id) {
                  state.detail.subagent = ev.info;
                  state.detail.events = [...(state.detail.events || []), ev.trace].slice(-200);
                }
                state.liveDeltaText = '';
                upsertLocalInfo(ev.info);
                renderModal();
              } else if (ev.event === 'status') {
                if (state.detail && state.detail.subagent?.id === id) {
                  state.detail.subagent = ev.info;
                }
                upsertLocalInfo(ev.info);
                renderModal();
              } else if (ev.event === 'delta') {
                if (state.liveDeltaKind !== ev.kind) {
                  state.liveDeltaKind = ev.kind;
                  state.liveDeltaText = '';
                }
                state.liveDeltaText += ev.text || '';
                const pre = document.querySelector('#sa-modal-detail .sa-live-delta pre');
                if (pre) {
                  pre.textContent = state.liveDeltaText.slice(-1600);
                } else if (state.tab === 'trace') {
                  renderDetailPane();
                }
              } else if (ev.event === 'done') {
                upsertLocalInfo(ev.info);
                await loadDetail(id);
                refresh(true);
              }
            }
          }
        }
      } catch (err) {
        if (err?.name !== 'AbortError') {
          // Stream closed or endpoint unavailable; silent fallback to polling
        }
      } finally {
        if (state.streamAbort === ctrl) {
          state.streamAbort = null;
          state.streamForId = null;
        }
      }
    }

    async function loadDetail(id) {
      if (!id) return;
      try {
        const res = await host.apiFetch(`/api/subagents/${encodeURIComponent(id)}?events_limit=150&include_messages=true`);
        if (!res.ok) return;
        const data = await res.json();
        if (data?.ok && data.subagent) {
          state.detail = {
            subagent: data.subagent,
            events: data.events || [],
            messages: data.messages || [],
          };
          upsertLocalInfo(data.subagent);
          renderModal();
        }
      } catch {}
    }

    function selectSubagent(id) {
      state.selectedId = id;
      state.liveDeltaText = '';
      renderModal();
      loadDetail(id);
      startDetailStream(id);
    }

    function upsertLocalInfo(info) {
      if (!info || !info.id) return;
      const upsert = (arr) => {
        const idx = arr.findIndex((x) => x.id === info.id);
        if (idx >= 0) arr[idx] = { ...arr[idx], ...info };
        else arr.unshift(info);
      };
      upsert(state.allSubagents);
      const sid = currentSessionId();
      if (!sid || !info.parent_session_id || info.parent_session_id === sid) {
        upsert(state.sessionSubagents);
      }
      recomputeSummary();
      updateFooterPill();
      renderDock();
    }

    function recomputeSummary() {
      let running = 0, paused = 0, done = 0, error = 0;
      for (const s of state.allSubagents) {
        if (s.status === 'running') running++;
        else if (s.status === 'paused') paused++;
        else if (s.status === 'done' || s.status === 'stopped') done++;
        else error++;
      }
      state.summary = {
        total: state.allSubagents.length,
        running,
        paused,
        done,
        error,
        max_concurrent: state.summary.max_concurrent || 4,
      };
    }

    async function refresh(force) {
      if (!force && document.hidden) return;
      try {
        const sid = currentSessionId();
        const [allRes, sessRes] = await Promise.all([
          host.apiFetch('/api/subagents'),
          sid ? host.apiFetch(`/api/subagents?session_id=${encodeURIComponent(sid)}`) : Promise.resolve(null),
        ]);
        if (allRes?.ok) {
          const d = await allRes.json();
          if (d?.ok) {
            state.allSubagents = Array.isArray(d.subagents) ? d.subagents : [];
            if (d.summary) state.summary = d.summary;
          }
        }
        if (sessRes?.ok) {
          const d = await sessRes.json();
          if (d?.ok) {
            state.sessionSubagents = Array.isArray(d.subagents) ? d.subagents : [];
          }
        } else if (!sid) {
          state.sessionSubagents = [];
        }
        updateFooterPill();
        renderDock();
        if (state.open) renderModal();
        schedulePoll();
      } catch {}
    }

    function schedulePoll() {
      if (state.pollTimer) clearTimeout(state.pollTimer);
      const anyActive = (state.summary.running || 0) + (state.summary.paused || 0) > 0;
      const ms = anyActive ? 2500 : 9000;
      state.pollTimer = setTimeout(() => refresh(false), ms);
    }

    async function sendSteer(id, message, interrupt) {
      if (!id || !message) return false;
      try {
        const res = await host.apiFetch(`/api/subagents/${encodeURIComponent(id)}/steer`, {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ message, interrupt: Boolean(interrupt) }),
        });
        const data = await res.json().catch(() => ({}));
        if (!res.ok || !data.ok) {
          host.showToast?.(data.error || 'Failed to steer subagent', 'err');
          return false;
        }
        if (data.subagent) upsertLocalInfo(data.subagent);
        state.quickSteerId = null;
        renderDock();
        host.showToast?.(
          data.resumed
            ? `Resumed ${data.subagent?.role || id} with follow-up`
            : (interrupt ? `Redirected ${data.subagent?.role || id} immediately` : `Queued steering for ${data.subagent?.role || id}`),
          'ok'
        );
        if (state.open && state.selectedId === id) {
          startDetailStream(id);
          loadDetail(id);
        }
        return true;
      } catch (e) {
        host.showToast?.(`Steer error: ${e.message || e}`, 'err');
        return false;
      }
    }

    async function sendControl(id, control) {
      if (!id || !control) return;
      try {
        const res = await host.apiFetch(`/api/subagents/${encodeURIComponent(id)}/control`, {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ control }),
        });
        const data = await res.json().catch(() => ({}));
        if (!res.ok || !data.ok) {
          host.showToast?.(data.error || `Failed to ${control} subagent`, 'err');
          return;
        }
        if (data.subagent) upsertLocalInfo(data.subagent);
        host.showToast?.(`Subagent ${data.subagent?.role || id}: ${control}`, 'info');
        if (state.open && state.selectedId === id) {
          loadDetail(id);
        }
      } catch (e) {
        host.showToast?.(`Control error: ${e.message || e}`, 'err');
      }
    }

    async function spawnDirect(payload) {
      try {
        const res = await host.apiFetch('/api/subagents/spawn', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({
            session_id: currentSessionId(),
            ...payload,
          }),
        });
        const data = await res.json().catch(() => ({}));
        if (!res.ok || !data.ok) {
          host.showToast?.(data.error || 'Failed to spawn subagent', 'err');
          return null;
        }
        state.spawnOpen = false;
        upsertLocalInfo(data.subagent);
        host.showToast?.(`Spawned ${data.subagent.role} (${data.subagent.id})`, 'ok');
        if (state.open) {
          selectSubagent(data.subagent.id);
        }
        return data.subagent;
      } catch (e) {
        host.showToast?.(`Spawn error: ${e.message || e}`, 'err');
        return null;
      }
    }

    function open(targetId, openSpawn) {
      const backdrop = ensureModal();
      state.open = true;
      state.spawnOpen = Boolean(openSpawn);
      backdrop.classList.remove('hidden');
      if (targetId) {
        state.selectedId = targetId;
        const inSession = state.sessionSubagents.some((s) => s.id === targetId);
        if (!inSession && state.filter === 'session') state.filter = 'all';
        selectSubagent(targetId);
      } else {
        const items = filteredModalItems();
        if (!items.length && state.allSubagents.length) state.filter = 'all';
        const nextItems = filteredModalItems();
        if (!state.selectedId && nextItems.length) {
          state.selectedId = nextItems[0].id;
        }
        renderModal();
        if (state.selectedId && !state.spawnOpen) {
          selectSubagent(state.selectedId);
        }
      }
      refresh(true);
    }

    function close() {
      state.open = false;
      stopDetailStream();
      document.getElementById('subagents-modal')?.classList.add('hidden');
    }

    function handleSubagentStart(ev) {
      if (!ev || !ev.id) return;
      upsertLocalInfo({
        id: ev.id,
        parent_session_id: currentSessionId(),
        role: ev.role || 'specialist',
        persona: ev.persona || ev.role || 'specialist',
        status: 'running',
        step: 0,
        max_steps: ev.max_steps || 8,
        tir_hops: 0,
        tool_calls: 0,
        elapsed_ms: 0,
        last_activity: 'running…',
        prompt_preview: ev.prompt_preview || '',
        summary: '',
        steering_count: 0,
      });
      schedulePoll();
    }

    function handleSubagentProgress(ev) {
      if (!ev || !ev.id) return;
      upsertLocalInfo({
        id: ev.id,
        parent_session_id: currentSessionId(),
        role: ev.role || 'specialist',
        status: ev.status || 'running',
        step: ev.step ?? 0,
        max_steps: ev.max_steps ?? 8,
        tir_hops: ev.tir_hops ?? 0,
        tool_calls: ev.tool_calls ?? 0,
        elapsed_ms: ev.elapsed_ms ?? 0,
        last_activity: ev.activity || 'running…',
      });
    }

    function handleSubagentDone(ev) {
      if (!ev || !ev.id) return;
      upsertLocalInfo({
        id: ev.id,
        parent_session_id: currentSessionId(),
        role: ev.role || 'specialist',
        status: ev.status || 'done',
        tir_hops: ev.tir_hops ?? 0,
        elapsed_ms: ev.elapsed_ms ?? 0,
        last_activity: statusLabel(ev.status || 'done'),
        summary: ev.summary || '',
      });
      refresh(true);
    }

    // Wire dock & footer button interactions
    const dockEl = document.getElementById('subagents-dock');
    if (dockEl) {
      dockEl.addEventListener('click', (e) => {
        const el = e.target.closest('[data-sa-action]');
        if (!el) return;
        const act = el.dataset.saAction;
        const id = el.dataset.saId;
        if (act === 'toggle-dock') {
          state.dockCollapsed = !state.dockCollapsed;
          renderDock();
        } else if (act === 'open-fleet') {
          open(null, false);
        } else if (act === 'open-spawn') {
          open(null, true);
        } else if (act === 'inspect' && id) {
          open(id, false);
        } else if (act === 'toggle-quick-steer' && id) {
          state.quickSteerId = state.quickSteerId === id ? null : id;
          renderDock();
        } else if (act === 'control' && id) {
          sendControl(id, el.dataset.saCtrl);
        }
      });
      dockEl.addEventListener('submit', async (e) => {
        const form = e.target.closest('[data-sa-quick-form]');
        if (!form) return;
        e.preventDefault();
        const id = form.dataset.saQuickForm;
        const input = form.querySelector('.subagent-quick-input');
        const cb = form.querySelector('.subagent-int-cb');
        const msg = (input?.value || '').trim();
        if (!msg) return;
        await sendSteer(id, msg, Boolean(cb?.checked));
      });
    }

    const pillBtn = document.getElementById('subagents-pill-btn');
    if (pillBtn) {
      pillBtn.onclick = () => open(null, false);
    }

    // Keyboard shortcut Ctrl+Shift+A
    document.addEventListener('keydown', (e) => {
      if ((e.ctrlKey || e.metaKey) && e.shiftKey && e.key.toLowerCase() === 'a') {
        e.preventDefault();
        if (state.open) close();
        else open(null, false);
      }
    });

    host.on?.('session:changed', () => {
      state.quickSteerId = null;
      refresh(true);
    });
    host.on?.('turn:completed', () => {
      refresh(true);
    });

    refresh(true);

    return {
      open,
      close,
      isOpen: () => state.open,
      refresh,
      handleSubagentStart,
      handleSubagentProgress,
      handleSubagentDone,
      spawnDirect,
      steer: sendSteer,
      control: sendControl,
    };
  }

  let instance = null;
  window.StudioModules.SubagentsPanel = {
    init(host) {
      instance = init(host);
      return instance;
    },
    open: (id, openSpawn) => instance?.open(id, openSpawn),
    close: () => instance?.close(),
    isOpen: () => Boolean(instance?.isOpen()),
    refresh: (force) => instance?.refresh(force),
    handleSubagentStart: (ev) => instance?.handleSubagentStart(ev),
    handleSubagentProgress: (ev) => instance?.handleSubagentProgress(ev),
    handleSubagentDone: (ev) => instance?.handleSubagentDone(ev),
  };
})();
