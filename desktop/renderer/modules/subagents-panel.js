/* =========================================================================
   Modesty Studio — Session-Scoped Subagent Task Rows, Slim Composer Rail,
   Side-by-Side Live Background Watcher & Fleet Modal
   Zero-build vanilla JS module; registered on window.StudioModules.SubagentsPanel
   ========================================================================= */
(function () {
  'use strict';

  window.StudioModules = window.StudioModules || {};

  const ICO = {
    pause: '<svg viewBox="0 0 16 16" width="12" height="12" fill="currentColor" aria-hidden="true"><rect x="3.5" y="2.5" width="3" height="11" rx="0.8"/><rect x="9.5" y="2.5" width="3" height="11" rx="0.8"/></svg>',
    play: '<svg viewBox="0 0 16 16" width="12" height="12" fill="currentColor" aria-hidden="true"><path d="M4.5 2.8l8.5 5.2-8.5 5.2V2.8z"/></svg>',
    stop: '<svg viewBox="0 0 16 16" width="12" height="12" fill="currentColor" aria-hidden="true"><rect x="3.5" y="3.5" width="9" height="9" rx="1.5"/></svg>',
    kill: '<svg viewBox="0 0 16 16" width="12" height="12" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" aria-hidden="true"><path d="M4 4l8 8M12 4l-8 8"/></svg>',
    plus: '<svg viewBox="0 0 16 16" width="12" height="12" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" aria-hidden="true"><path d="M8 3v10M3 8h10"/></svg>',
    expand: '<svg viewBox="0 0 16 16" width="12" height="12" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M10 2.5h3.5V6M6 13.5H2.5V10M13.5 2.5L9.2 6.8M2.5 13.5l4.3-4.3"/></svg>',
    chev: '<svg viewBox="0 0 16 16" width="12" height="12" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M6 3.5l4.5 4.5L6 12.5"/></svg>',
    send: '<svg viewBox="0 0 16 16" width="12" height="12" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M2.5 8h10M8.5 3.5L13 8l-4.5 4.5"/></svg>',
  };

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
      sessionSubagents: [], // STRICTLY subagents belonging to currentSessionId()
      summary: { total: 0, running: 0, paused: 0, done: 0, error: 0, max_concurrent: 4 },
      open: false,       // Full Fleet Modal open
      sideOpen: false,   // Side-by-side Split Inspector Watcher open
      sideContainer: null,
      filter: 'session', // 'session' | 'all' | 'active'
      selectedId: null,
      detail: null,      // { subagent, events, messages }
      tab: 'trace',      // 'trace' | 'summary' | 'transcript'
      spawnOpen: false,
      liveReasoning: '',
      liveContent: '',
      streamAbort: null,
      streamForId: null,
      pollTimer: null,
      tickTimer: null,
      pollSeq: 0,
      pollErrorCount: 0,
      inlineCards: new Map(), // id -> HTMLElement
    };

    function currentSessionId() {
      const sid = host.getSessionId?.();
      return typeof sid === 'string' && sid.trim() ? sid.trim() : '';
    }

    function ensureTickTimer() {
      const anyRunning = state.allSubagents.some((s) => s.status === 'running');
      if (anyRunning && !state.tickTimer) {
        state.tickTimer = setInterval(() => {
          if (document.hidden) return;
          let changed = false;
          const elapsedById = new Map();
          const allRefs = [
            ...state.allSubagents,
            ...state.sessionSubagents,
            ...(state.detail?.subagent ? [state.detail.subagent] : []),
          ];
          for (const s of allRefs) {
            if (!s || !s.id || s.status !== 'running') continue;
            if (!elapsedById.has(s.id)) {
              const startedMs = s.started_at ? Date.parse(s.started_at) : NaN;
              const nextMs = Number.isFinite(startedMs)
                ? Math.max(0, Date.now() - startedMs)
                : (Number(s.elapsed_ms) || 0) + 1000;
              elapsedById.set(s.id, nextMs);
              changed = true;
            }
          }
          for (const s of allRefs) {
            if (s && s.id && elapsedById.has(s.id)) {
              s.elapsed_ms = elapsedById.get(s.id);
            }
          }
          if (!changed) {
            clearInterval(state.tickTimer);
            state.tickTimer = null;
            return;
          }
          document.querySelectorAll('[data-sa-elapsed]').forEach((el) => {
            const id = el.dataset.saElapsed;
            if (elapsedById.has(id)) {
              el.textContent = fmtElapsed(elapsedById.get(id));
            }
          });
        }, 1000);
      } else if (!anyRunning && state.tickTimer) {
        clearInterval(state.tickTimer);
        state.tickTimer = null;
      }
    }

    /* ── Inline Chat Subagent Task Rows (strictly inside the originating turn) ── */
    function ensureInlineTray(msgRow) {
      if (!msgRow) return null;
      let tray = msgRow.querySelector('.inline-subagents-tray');
      if (!tray) {
        tray = document.createElement('div');
        tray.className = 'inline-subagents-tray';
        tray.setAttribute('aria-label', 'Delegated subagents');
        const bubble = msgRow.querySelector('.bubble');
        if (bubble) msgRow.insertBefore(tray, bubble);
        else msgRow.appendChild(tray);
      }
      return tray;
    }

    function renderInlineCardInner(card, info) {
      const tone = statusTone(info.status);
      const active = isActiveStatus(info.status);
      const watching = state.sideOpen && state.selectedId === info.id;
      const pct = info.max_steps > 0
        ? Math.min(100, Math.round(((info.step || 0) / info.max_steps) * 100))
        : (active ? 16 : 100);
      const stepTxt = info.max_steps > 0 ? `${info.step || 0}/${info.max_steps}` : statusLabel(info.status);
      const promptTxt = (info.prompt_preview || info.prompt || '').trim();
      const activityTxt = (info.last_activity || statusLabel(info.status)).trim();

      card.className = `inline-sa-row tone-${tone}${watching ? ' watching' : ''}`;
      card.dataset.saId = info.id;
      card.innerHTML = `
        <div class="inline-sa-main">
          <div class="inline-sa-top">
            <span class="sa-led tone-${tone}" aria-hidden="true"></span>
            <span class="inline-sa-role">${esc(info.role || 'specialist')}</span>
            <span class="sa-mode-tag ${info.read_only ? 'ro' : 'rw'}">${info.read_only ? 'RO' : 'RW'}</span>
            <span class="inline-sa-sep">·</span>
            <span class="inline-sa-status tone-${tone}">${esc(statusLabel(info.status))}</span>
            <span class="inline-sa-telemetry">
              <span>${esc(stepTxt)}</span>
              <span>·</span>
              <span>${info.tir_hops || 0}h</span>
              <span>·</span>
              <span data-sa-elapsed="${esc(info.id)}">${fmtElapsed(info.elapsed_ms)}</span>
            </span>
            <span class="inline-sa-cta ${watching ? 'active' : ''}">
              <span>${watching ? 'Watching' : (active ? 'Watch' : 'View')}</span>
              ${ICO.chev}
            </span>
          </div>
          ${promptTxt ? `<div class="inline-sa-prompt" title="${esc(promptTxt)}">${esc(promptTxt)}</div>` : ''}
          <div class="inline-sa-foot">
            <div class="inline-sa-track"><div class="sa-progress-fill tone-${tone}" style="width:${pct}%"></div></div>
            <span class="inline-sa-act" title="${esc(activityTxt)}">${esc(activityTxt)}</span>
          </div>
        </div>
      `;
    }

    function upsertInlineCard(info, msgRow) {
      if (!info || !info.id) return;
      let card = state.inlineCards.get(info.id);
      if (card && !document.contains(card)) {
        state.inlineCards.delete(info.id);
        card = null;
      }
      if (!card && msgRow) {
        const tray = ensureInlineTray(msgRow);
        if (!tray) return;
        card = document.createElement('button');
        card.type = 'button';
        card.addEventListener('click', () => watch(info.id));
        tray.appendChild(card);
        state.inlineCards.set(info.id, card);
      }
      if (card) {
        renderInlineCardInner(card, info);
      }
    }

    function refreshAllInlineCards() {
      for (const [id, card] of state.inlineCards.entries()) {
        if (!document.contains(card)) {
          state.inlineCards.delete(id);
          continue;
        }
        const info = state.sessionSubagents.find((s) => s.id === id)
          || state.allSubagents.find((s) => s.id === id);
        if (info) renderInlineCardInner(card, info);
      }
    }

    /* ── Sidebar Footer Ambient Chip ── */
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
      if (running > 0) label = `${running}/${state.summary.max_concurrent || 4} agents`;
      else if (paused > 0) label = `${paused} paused`;
      btn.innerHTML = `<span class="bg-dot" aria-hidden="true"></span><span>${esc(label)}</span>`;
      btn.title = `Subagent Fleet (${active} active, ${total} total) · Ctrl+Shift+U`;
    }

    /* ── Sleek Single-Row Centered Rail Above Composer (STRICTLY this session) ── */
    function renderDock() {
      const dock = document.getElementById('subagents-dock');
      if (!dock) return;
      const sid = currentSessionId();
      // NEVER leak subagents onto a brand-new or empty session!
      const items = sid
        ? state.sessionSubagents.filter((s) => s.parent_session_id === sid)
        : [];

      if (!items.length) {
        dock.classList.add('hidden');
        dock.innerHTML = '';
        return;
      }

      const activeCount = items.filter((s) => isActiveStatus(s.status)).length;
      dock.classList.remove('hidden');

      const pillsHtml = items.slice(0, 6).map((s) => {
        const tone = statusTone(s.status);
        const watching = state.sideOpen && state.selectedId === s.id;
        const stepTxt = s.max_steps > 0 ? `${s.step || 0}/${s.max_steps}` : statusLabel(s.status);
        const tip = [s.role, s.prompt_preview, s.last_activity].filter(Boolean).join(' — ');
        return `
          <button type="button" class="sa-rail-pill tone-${tone}${watching ? ' watching' : ''}" data-sa-action="watch" data-sa-id="${esc(s.id)}" title="${esc(tip)}">
            <span class="sa-led tone-${tone}" aria-hidden="true"></span>
            <span class="sa-rail-role">${esc(s.role)}</span>
            <span class="sa-rail-meta">${esc(stepTxt)}</span>
            <span class="sa-rail-time" data-sa-elapsed="${esc(s.id)}">${fmtElapsed(s.elapsed_ms)}</span>
          </button>
        `;
      }).join('');

      dock.innerHTML = `
        <div class="sa-rail-inner">
          <span class="sa-rail-label" title="Subagents spawned in this session">
            <span class="sa-led ${activeCount > 0 ? 'tone-running' : 'tone-done'}" aria-hidden="true"></span>
            <span>${activeCount > 0 ? `${activeCount} active` : `${items.length} agent${items.length === 1 ? '' : 's'}`}</span>
          </span>
          <div class="sa-rail-pills">${pillsHtml}</div>
          <div class="sa-rail-tools">
            <button type="button" class="sa-rail-icon-btn" data-sa-action="open-spawn" title="Delegate a subtask to a subagent">${ICO.plus}</button>
            <button type="button" class="sa-rail-icon-btn" data-sa-action="open-fleet" title="Open Subagent Fleet (Ctrl+Shift+U)">${ICO.expand}</button>
          </div>
        </div>
      `;
    }

    /* ── Shared Live Background Watcher Body (Side Inspector & Fleet Modal) ── */
    function buildDetailHtml(info, events, messages, opts) {
      const compact = Boolean(opts?.compact);
      const tone = statusTone(info.status);
      const active = isActiveStatus(info.status);
      const pct = info.max_steps > 0 ? Math.min(100, Math.round(((info.step || 0) / info.max_steps) * 100)) : (active ? 15 : 100);

      let tabBody = '';
      if (state.tab === 'trace') {
        const liveBlocks = [];
        if (active && state.liveReasoning) {
          liveBlocks.push(`
            <div class="sa-stream-box reasoning">
              <div class="sa-stream-head"><span class="sa-led tone-running"></span><span>Thinking</span></div>
              <pre data-sa-live-box="reasoning">${esc(state.liveReasoning.slice(-2400))}</pre>
            </div>
          `);
        }
        if (active && state.liveContent) {
          liveBlocks.push(`
            <div class="sa-stream-box content">
              <div class="sa-stream-head"><span class="sa-led tone-done"></span><span>Drafting</span></div>
              <pre data-sa-live-box="content">${esc(state.liveContent.slice(-2400))}</pre>
            </div>
          `);
        }
        const rows = events.map((ev) => {
          const kindCls = ev.ok === false ? 'err' : (ev.kind === 'steer' ? 'steer' : (ev.kind === 'tir_hop' ? 'tir' : ''));
          return `
            <div class="sa-timeline-item ${kindCls}">
              <div class="sa-timeline-gutter">
                <span class="sa-timeline-dot"></span>
              </div>
              <div class="sa-timeline-content">
                <div class="sa-timeline-head">
                  <span class="sa-timeline-kind">${esc(ev.kind)}</span>
                  <span class="sa-timeline-lbl">${esc(ev.label)}</span>
                  <span class="sa-timeline-ts">+${fmtElapsed(ev.elapsed_ms)}</span>
                </div>
                ${ev.detail ? `<div class="sa-timeline-det">${esc(ev.detail)}</div>` : ''}
              </div>
            </div>
          `;
        }).join('');
        tabBody = `
          ${liveBlocks.join('')}
          <div class="sa-timeline">${rows || '<div class="sa-empty-sub">Waiting for background activity…</div>'}</div>
        `;
      } else if (state.tab === 'summary') {
        const md = info.summary && info.summary.trim()
          ? (host.renderMarkdown ? host.renderMarkdown(info.summary, false) : `<pre>${esc(info.summary)}</pre>`)
          : '<div class="sa-empty-sub">No final summary yet — watch Live Work to follow progress in real time.</div>';
        tabBody = `<div class="sa-summary-md md">${md}</div>`;
      } else {
        const visibleMsgs = messages.filter((m) => m.role !== 'system');
        if (!visibleMsgs.length) {
          tabBody = `<div class="sa-empty-sub"><strong>Assigned task</strong><pre class="sa-msg-text">${esc(info.prompt || info.prompt_preview || '')}</pre></div>`;
        } else {
          tabBody = `<div class="sa-transcript">${visibleMsgs.map((m) => `
            <div class="sa-msg role-${esc(m.role)}">
              <div class="sa-msg-role">${esc(m.role)}${m.name ? ` · ${esc(m.name)}` : ''}</div>
              <pre class="sa-msg-text">${esc(String(m.content || '').slice(0, 4000))}</pre>
            </div>
          `).join('')}</div>`;
        }
      }

      const sid = currentSessionId();
      const switcherItems = sid
        ? state.sessionSubagents.filter((s) => s.parent_session_id === sid).slice(0, 8)
        : [];
      const switcherHtml = compact && switcherItems.length > 0 ? `
        <div class="sa-switcher-bar" role="tablist" aria-label="Session subagents">
          ${switcherItems.map((s) => {
            const st = statusTone(s.status);
            const isSel = s.id === info.id;
            return `
              <button type="button" class="sa-switcher-pill ${isSel ? 'active' : ''}" data-sa-switch="${esc(s.id)}" title="${esc(s.prompt_preview || s.role)}">
                <span class="sa-led tone-${st}"></span>
                <span>${esc(s.role)}</span>
                <span class="sa-switcher-step">${s.step || 0}/${s.max_steps || 8}</span>
              </button>
            `;
          }).join('')}
          <button type="button" class="sa-switcher-pill add" data-sa-open-fleet="1" title="Open full Subagent Fleet">${ICO.expand}</button>
        </div>
      ` : '';

      return `
        <div class="sa-detail-wrap${compact ? ' compact' : ''}">
          ${switcherHtml}
          <div class="sa-detail-head">
            <div class="sa-detail-title-row">
              <span class="sa-led tone-${tone}"></span>
              <h4>${esc(info.role)}</h4>
              <span class="sa-mode-tag ${info.read_only ? 'ro' : 'rw'}">${info.read_only ? 'RO' : 'RW'}</span>
              <span class="sa-status-pill tone-${tone}">${esc(statusLabel(info.status))}</span>
              ${active ? `
                <div class="sa-inline-ctrls">
                  <button type="button" class="sa-icon-ctrl" data-sa-ctrl="${info.status === 'paused' ? 'resume' : 'pause'}" title="${info.status === 'paused' ? 'Resume' : 'Pause'}">${info.status === 'paused' ? ICO.play : ICO.pause}</button>
                  <button type="button" class="sa-icon-ctrl" data-sa-ctrl="stop" title="Stop gracefully &amp; summarize">${ICO.stop}</button>
                  <button type="button" class="sa-icon-ctrl danger" data-sa-ctrl="kill" title="Kill immediately">${ICO.kill}</button>
                </div>
              ` : ''}
            </div>
            <div class="sa-detail-metrics">
              <span>Step ${info.step || 0}/${info.max_steps || 8}</span>
              <span>·</span>
              <span>${info.tir_hops || 0} TIR</span>
              <span>·</span>
              <span>${info.tool_calls || 0} tools</span>
              <span>·</span>
              <span data-sa-elapsed="${esc(info.id)}">${fmtElapsed(info.elapsed_ms)}</span>
              ${info.model ? `<span>·</span><span>${esc(info.model)}</span>` : ''}
            </div>
            <div class="sa-detail-track"><div class="sa-progress-fill tone-${tone}" style="width:${pct}%"></div></div>
            ${(info.prompt_preview || info.prompt) ? `<div class="sa-detail-prompt" title="${esc(info.prompt || info.prompt_preview || '')}">${esc(info.prompt_preview || info.prompt || '')}</div>` : ''}
          </div>

          <div class="sa-detail-tabs">
            <button type="button" class="sa-tab-btn ${state.tab === 'trace' ? 'active' : ''}" data-sa-tab="trace">Live Work <span class="sa-tab-n">${events.length}</span></button>
            <button type="button" class="sa-tab-btn ${state.tab === 'summary' ? 'active' : ''}" data-sa-tab="summary">Summary</button>
            <button type="button" class="sa-tab-btn ${state.tab === 'transcript' ? 'active' : ''}" data-sa-tab="transcript">Transcript <span class="sa-tab-n">${messages.filter((m) => m.role !== 'system').length}</span></button>
          </div>

          <div class="sa-detail-scroll">${tabBody}</div>

          <form class="sa-steer-bar" data-sa-steer-form="1">
            <input class="sa-steer-input" type="text" placeholder="${active ? 'Steer this subagent live…' : 'Send follow-up to continue…'}" autocomplete="off" />
            ${active ? `<label class="sa-int-toggle" title="Interrupt the in-flight step immediately"><input class="sa-steer-interrupt" type="checkbox" checked /><span>Now</span></label>` : ''}
            <button type="submit" class="sa-steer-send" title="${active ? 'Send steering' : 'Continue subagent'}">${ICO.send}</button>
          </form>
        </div>
      `;
    }

    function wireDetailContainer(container) {
      if (!container || container.dataset.saWired === '1') return;
      container.dataset.saWired = '1';
      container.addEventListener('click', (e) => {
        const switchBtn = e.target.closest('[data-sa-switch]');
        if (switchBtn) {
          watch(switchBtn.dataset.saSwitch);
          return;
        }
        if (e.target.closest('[data-sa-open-fleet]')) {
          open(state.selectedId, false);
          return;
        }
        const tabBtn = e.target.closest('[data-sa-tab]');
        if (tabBtn) {
          state.tab = tabBtn.dataset.saTab;
          renderActiveViewers();
          return;
        }
        const ctrlBtn = e.target.closest('[data-sa-ctrl]');
        if (ctrlBtn && state.selectedId) {
          sendControl(state.selectedId, ctrlBtn.dataset.saCtrl);
          return;
        }
        const presetBtn = e.target.closest('[data-sa-role-preset]');
        if (presetBtn) {
          const roleInput = container.querySelector('#sa-spawn-role');
          const roCheck = container.querySelector('#sa-spawn-ro');
          const preset = presetBtn.dataset.saRolePreset;
          if (roleInput) roleInput.value = preset;
          if (roCheck) roCheck.checked = (preset === 'researcher' || preset === 'security-reviewer');
        }
      });
      container.addEventListener('submit', async (e) => {
        e.preventDefault();
        if (e.target.matches('[data-sa-steer-form]') && state.selectedId) {
          const input = e.target.querySelector('.sa-steer-input');
          const intCb = e.target.querySelector('.sa-steer-interrupt');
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
    }

    function preserveSteerAndRender(container, html) {
      if (!container) return;
      const prevInput = container.querySelector('.sa-steer-input');
      const prevVal = prevInput ? prevInput.value : '';
      const wasFocused = prevInput && document.activeElement === prevInput;
      const prevScroll = container.querySelector('.sa-detail-scroll');
      const wasNearBottom = !prevScroll || (prevScroll.scrollHeight - prevScroll.scrollTop - prevScroll.clientHeight < 64);

      container.innerHTML = html;

      const nextInput = container.querySelector('.sa-steer-input');
      if (nextInput && prevVal) nextInput.value = prevVal;
      if (nextInput && wasFocused) nextInput.focus();

      const nextScroll = container.querySelector('.sa-detail-scroll');
      if (nextScroll && wasNearBottom && state.tab === 'trace') {
        nextScroll.scrollTop = nextScroll.scrollHeight;
      }
    }

    /* ── Side-by-Side Live Subagent Watcher (inside #split-inspector) ── */
    function renderSideWatcher(container) {
      const target = container || state.sideContainer || document.getElementById('split-inspector-body');
      if (!target) return;
      state.sideContainer = target;
      wireDetailContainer(target);

      const d = state.detail;
      const info = d?.subagent || state.allSubagents.find((s) => s.id === state.selectedId);
      if (!info) {
        target.innerHTML = `<div class="sa-empty-detail">Select any subagent to watch its background work live beside chat.</div>`;
        return;
      }
      preserveSteerAndRender(target, buildDetailHtml(info, d?.events || [], d?.messages || [], { compact: true }));
    }

    function watch(id) {
      if (!id) return;
      state.selectedId = id;
      state.sideOpen = true;
      state.liveReasoning = '';
      state.liveContent = '';
      const info = state.sessionSubagents.find((s) => s.id === id)
        || state.allSubagents.find((s) => s.id === id);
      host.openSplitCanvas?.({
        kind: 'subagent',
        title: `Subagent · ${info?.role || 'specialist'}`,
        subtitle: info?.prompt_preview || id,
        tab: 'screen',
      });
      renderDock();
      refreshAllInlineCards();
      loadDetail(id);
      startDetailStream(id);
    }

    /* ── Full Fleet Modal (Ctrl+Shift+U) ── */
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
              <button type="button" class="btn-secondary small" id="sa-modal-spawn-btn">+ Spawn</button>
              <button type="button" class="btn-secondary small" id="sa-modal-refresh-btn">Refresh</button>
              <button type="button" class="icon-btn" id="sa-modal-close-btn" aria-label="Close" title="Close (Esc)">×</button>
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
        if (state.spawnOpen) backdrop.querySelector('#sa-spawn-prompt')?.focus();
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
        state.spawnOpen = false;
        selectSubagent(row.dataset.saSelect);
      });
      wireDetailContainer(backdrop.querySelector('#sa-modal-detail'));
      return backdrop;
    }

    function filteredModalItems() {
      const sid = currentSessionId();
      if (state.filter === 'session') {
        return sid ? state.sessionSubagents.filter((s) => s.parent_session_id === sid) : [];
      }
      if (state.filter === 'active') return state.allSubagents.filter((s) => isActiveStatus(s.status));
      return state.allSubagents;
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
            <p class="sa-detail-sub">Runs concurrently on its own GPU slot while you watch live background work and steer anytime.</p>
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
            <button type="submit" class="btn-primary">Launch Subagent</button>
          </div>
        </form>
      `;
    }

    function renderModal() {
      const backdrop = document.getElementById('subagents-modal');
      if (!backdrop || !state.open) return;

      const slotsEl = backdrop.querySelector('#sa-modal-slots');
      if (slotsEl) {
        const act = (state.summary.running || 0) + (state.summary.paused || 0);
        slotsEl.textContent = `${act}/${state.summary.max_concurrent || 4} active · ${state.allSubagents.length} total`;
      }

      backdrop.querySelectorAll('.sa-filter-btn').forEach((b) => {
        b.classList.toggle('active', b.dataset.saFilter === state.filter);
      });

      const items = filteredModalItems();
      const listEl = backdrop.querySelector('#sa-modal-list-items');
      if (listEl) {
        if (!items.length) {
          listEl.innerHTML = `<div class="sa-empty-list">No subagents in this view.<br/><span class="muted">Click "+ Spawn" to delegate directly.</span></div>`;
        } else {
          listEl.innerHTML = items.map((s) => {
            const tone = statusTone(s.status);
            const active = isActiveStatus(s.status);
            const pct = s.max_steps > 0 ? Math.min(100, Math.round(((s.step || 0) / s.max_steps) * 100)) : (active ? 15 : 100);
            const sel = s.id === state.selectedId;
            return `
              <button type="button" class="sa-list-row ${sel ? 'selected' : ''}" data-sa-select="${esc(s.id)}">
                <div class="sa-list-row-top">
                  <span class="sa-led tone-${tone}"></span>
                  <span class="sa-list-role">${esc(s.role)}</span>
                  <span class="sa-mode-tag ${s.read_only ? 'ro' : 'rw'}">${s.read_only ? 'RO' : 'RW'}</span>
                  <span class="sa-list-time" data-sa-elapsed="${esc(s.id)}">${fmtElapsed(s.elapsed_ms)}</span>
                </div>
                <div class="sa-list-track"><div class="sa-progress-fill tone-${tone}" style="width:${pct}%"></div></div>
                <div class="sa-list-sub">${esc(s.last_activity || s.prompt_preview || statusLabel(s.status))}</div>
              </button>
            `;
          }).join('');
        }
      }

      const pane = backdrop.querySelector('#sa-modal-detail');
      if (!pane) return;
      if (state.spawnOpen) {
        // Never wipe the user's in-progress Spawn Subagent form during 2.5s–9s background polls.
        if (!pane.querySelector('#sa-spawn-form')) {
          pane.innerHTML = renderSpawnForm();
        }
        return;
      }
      const d = state.detail;
      const info = d?.subagent || state.allSubagents.find((s) => s.id === state.selectedId);
      if (!info) {
        pane.innerHTML = `<div class="sa-empty-detail">Select a subagent to watch its live background work, inspect its summary, or steer it.</div>`;
        return;
      }
      preserveSteerAndRender(pane, buildDetailHtml(info, d?.events || [], d?.messages || [], { compact: false }));
    }

    function renderActiveViewers() {
      if (state.open) renderModal();
      if (state.sideOpen && host.getSplitState?.()?.kind === 'subagent') {
        renderSideWatcher();
      }
    }

    /* ── Live SSE Stream for Selected Subagent ── */
    function stopDetailStream() {
      if (state.streamAbort) {
        try { state.streamAbort.abort(); } catch {}
        state.streamAbort = null;
      }
      state.streamForId = null;
      state.liveReasoning = '';
      state.liveContent = '';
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

        const processFrame = async (frame) => {
          const dataLines = frame
            .split('\n')
            .filter((l) => l.startsWith('data:'))
            .map((l) => l.slice(5).trimStart());
          if (!dataLines.length) return;
          const raw = dataLines.join('\n').trim();
          if (!raw) return;
          let ev;
          try { ev = JSON.parse(raw); } catch { return; }
          if (ev.event === 'snapshot') {
            state.detail = {
              subagent: ev.subagent,
              events: ev.events || [],
              messages: ev.messages || [],
            };
            state.liveReasoning = ev.live_reasoning || '';
            state.liveContent = ev.live_content || '';
            upsertLocalInfo(ev.subagent);
            renderActiveViewers();
          } else if (ev.event === 'trace') {
            if (state.detail && state.detail.subagent?.id === id) {
              state.detail.subagent = ev.info;
              state.detail.events = [...(state.detail.events || []), ev.trace].slice(-200);
            }
            if (ev.trace?.kind === 'step') {
              state.liveReasoning = '';
              state.liveContent = '';
            }
            upsertLocalInfo(ev.info);
            renderActiveViewers();
          } else if (ev.event === 'status') {
            if (state.detail && state.detail.subagent?.id === id) {
              state.detail.subagent = ev.info;
            }
            upsertLocalInfo(ev.info);
            renderActiveViewers();
          } else if (ev.event === 'delta') {
            const isReason = ev.kind === 'reasoning';
            if (isReason) {
              state.liveReasoning = (state.liveReasoning + (ev.text || '')).slice(-6000);
            } else {
              state.liveContent = (state.liveContent + (ev.text || '')).slice(-6000);
            }
            const boxKey = isReason ? 'reasoning' : 'content';
            const boxes = document.querySelectorAll(`[data-sa-live-box="${boxKey}"]`);
            if (boxes.length) {
              const textNow = isReason ? state.liveReasoning.slice(-2400) : state.liveContent.slice(-2400);
              boxes.forEach((pre) => {
                pre.textContent = textNow;
                pre.scrollTop = pre.scrollHeight;
              });
            } else if (state.tab === 'trace') {
              renderActiveViewers();
            }
          } else if (ev.event === 'done') {
            state.liveReasoning = '';
            state.liveContent = '';
            upsertLocalInfo(ev.info);
            await loadDetail(id);
            refresh(true);
          }
        };

        while (true) {
          const { value, done } = await reader.read();
          if (done) {
            buf += decoder.decode();
            buf = buf.replace(/\r\n/g, '\n');
            break;
          }
          buf += decoder.decode(value, { stream: true });
          buf = buf.replace(/\r\n/g, '\n');
          const frames = buf.split('\n\n');
          buf = frames.pop() || '';
          for (const frame of frames) {
            await processFrame(frame);
          }
        }
        if (buf.trim()) {
          for (const tailFrame of buf.split('\n\n')) {
            if (tailFrame.trim()) await processFrame(tailFrame);
          }
        }
      } catch (err) {
        if (err?.name !== 'AbortError') {
          // Stream closed or unavailable; fallback to REST polling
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
          if (typeof data.live_reasoning === 'string') state.liveReasoning = data.live_reasoning;
          if (typeof data.live_content === 'string') state.liveContent = data.live_content;
          upsertLocalInfo(data.subagent);
          renderActiveViewers();
        }
      } catch {}
    }

    function selectSubagent(id) {
      state.selectedId = id;
      state.liveReasoning = '';
      state.liveContent = '';
      renderActiveViewers();
      loadDetail(id);
      startDetailStream(id);
    }

    function upsertLocalInfo(info, msgRow) {
      if (!info || !info.id) return;
      let merged = info;
      const upsert = (arr) => {
        const idx = arr.findIndex((x) => x.id === info.id);
        if (idx >= 0) {
          merged = { ...arr[idx], ...info };
          if (!merged.prompt_preview && arr[idx].prompt_preview) {
            merged.prompt_preview = arr[idx].prompt_preview;
          }
          arr[idx] = merged;
        } else {
          arr.unshift(merged);
        }
      };
      upsert(state.allSubagents);
      const sid = currentSessionId();
      // STRICT session membership: only add to sessionSubagents if it actually belongs to this session
      if (sid && merged.parent_session_id && merged.parent_session_id === sid) {
        upsert(state.sessionSubagents);
      }
      recomputeSummary();
      updateFooterPill();
      renderDock();
      if (msgRow || state.inlineCards.has(merged.id)) {
        upsertInlineCard(merged, msgRow);
      }
      ensureTickTimer();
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
      if (!force && document.hidden) {
        schedulePoll();
        return;
      }
      const seq = ++state.pollSeq;
      const sid = currentSessionId();
      try {
        const [allRes, sessRes] = await Promise.all([
          host.apiFetch('/api/subagents'),
          sid ? host.apiFetch(`/api/subagents?session_id=${encodeURIComponent(sid)}`) : Promise.resolve(null),
        ]);
        // Drop stale response if user switched sessions while fetch was in flight
        if (seq !== state.pollSeq || currentSessionId() !== sid) return;

        if (allRes?.ok) {
          state.pollErrorCount = 0;
          const d = await allRes.json();
          if (d?.ok) {
            state.allSubagents = Array.isArray(d.subagents) ? d.subagents : [];
            if (d.summary) state.summary = d.summary;
          }
        } else {
          state.pollErrorCount = Math.min(state.pollErrorCount + 1, 6);
        }
        if (sid && sessRes?.ok) {
          const d = await sessRes.json();
          if (d?.ok) {
            state.sessionSubagents = (Array.isArray(d.subagents) ? d.subagents : [])
              .filter((s) => s.parent_session_id === sid);
          }
        } else if (!sid) {
          state.sessionSubagents = [];
        }
        updateFooterPill();
        renderDock();
        refreshAllInlineCards();
        renderActiveViewers();
        ensureTickTimer();
      } catch {
        state.pollErrorCount = Math.min(state.pollErrorCount + 1, 6);
      } finally {
        schedulePoll();
      }
    }

    function schedulePoll() {
      if (state.pollTimer) clearTimeout(state.pollTimer);
      const anyActive = (state.summary.running || 0) + (state.summary.paused || 0) > 0;
      const baseMs = anyActive ? 2500 : 9000;
      const ms = state.pollErrorCount > 0
        ? Math.min(30000, 2500 * Math.pow(2, state.pollErrorCount - 1))
        : baseMs;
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
        host.showToast?.(
          data.resumed
            ? `Resumed ${data.subagent?.role || id} with follow-up`
            : (interrupt ? `Redirected ${data.subagent?.role || id} immediately` : `Queued steering for ${data.subagent?.role || id}`),
          'ok'
        );
        if ((state.open || state.sideOpen) && state.selectedId === id) {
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
        if ((state.open || state.sideOpen) && state.selectedId === id) {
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
        } else {
          watch(data.subagent.id);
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
      window.StudioModules?.ModalManager?.open?.(backdrop, close, { initialFocus: '#sa-modal-close-btn' });
      if (targetId) {
        state.selectedId = targetId;
        const sid = currentSessionId();
        const inSession = sid && state.sessionSubagents.some((s) => s.id === targetId && s.parent_session_id === sid);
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
      if (!state.sideOpen) stopDetailStream();
      const backdrop = document.getElementById('subagents-modal');
      if (backdrop) {
        backdrop.classList.add('hidden');
        window.StudioModules?.ModalManager?.close?.(backdrop);
      }
    }

    function handleSubagentStart(ev, msgRow) {
      if (!ev || !ev.id) return;
      upsertLocalInfo({
        id: ev.id,
        parent_session_id: ev.parent_session_id || currentSessionId(),
        role: ev.role || 'specialist',
        persona: ev.persona || ev.role || 'specialist',
        read_only: ev.read_only ?? (/research|review|audit/i.test(String(ev.role || ''))),
        status: 'running',
        step: 0,
        max_steps: ev.max_steps || 8,
        tir_hops: 0,
        tool_calls: 0,
        elapsed_ms: 0,
        last_activity: 'starting…',
        prompt_preview: ev.prompt_preview || '',
        summary: '',
        steering_count: 0,
      }, msgRow);
      host.scrollChat?.();
      schedulePoll();
    }

    function handleSubagentProgress(ev, msgRow) {
      if (!ev || !ev.id) return;
      upsertLocalInfo({
        id: ev.id,
        parent_session_id: ev.parent_session_id || currentSessionId(),
        role: ev.role || 'specialist',
        status: ev.status || 'running',
        step: ev.step ?? 0,
        max_steps: ev.max_steps ?? 8,
        tir_hops: ev.tir_hops ?? 0,
        tool_calls: ev.tool_calls ?? 0,
        elapsed_ms: ev.elapsed_ms ?? 0,
        last_activity: ev.activity || 'running…',
      }, msgRow);
    }

    function handleSubagentDone(ev, msgRow) {
      if (!ev || !ev.id) return;
      upsertLocalInfo({
        id: ev.id,
        parent_session_id: ev.parent_session_id || currentSessionId(),
        role: ev.role || 'specialist',
        status: ev.status || 'done',
        tir_hops: ev.tir_hops ?? 0,
        elapsed_ms: ev.elapsed_ms ?? 0,
        last_activity: statusLabel(ev.status || 'done'),
        summary: ev.summary || '',
      }, msgRow);
      refresh(true);
    }

    // Wire dock & footer interactions
    const dockEl = document.getElementById('subagents-dock');
    if (dockEl) {
      dockEl.addEventListener('click', (e) => {
        const el = e.target.closest('[data-sa-action]');
        if (!el) return;
        const act = el.dataset.saAction;
        const id = el.dataset.saId;
        if (act === 'open-fleet') {
          open(null, false);
        } else if (act === 'open-spawn') {
          open(null, true);
        } else if (act === 'watch' && id) {
          watch(id);
        }
      });
    }

    const pillBtn = document.getElementById('subagents-pill-btn');
    if (pillBtn) {
      pillBtn.onclick = () => open(null, false);
    }

    document.addEventListener('keydown', (e) => {
      if ((e.ctrlKey || e.metaKey) && e.shiftKey && e.key.toLowerCase() === 'u') {
        e.preventDefault();
        e.stopImmediatePropagation();
        if (state.open) close();
        else open(null, false);
      }
    });

    document.addEventListener('visibilitychange', () => {
      if (!document.hidden) {
        refresh(false);
      }
    });

    host.on?.('split:closed', () => {
      state.sideOpen = false;
      if (!state.open) stopDetailStream();
      renderDock();
      refreshAllInlineCards();
    });
    host.on?.('split:opened', (st) => {
      if (st && st.kind !== 'subagent') {
        state.sideOpen = false;
        if (!state.open) stopDetailStream();
        renderDock();
        refreshAllInlineCards();
      }
    });
    host.on?.('session:changed', () => {
      // Immediately wipe session-scoped UI so new chats NEVER flash prior session's subagents
      state.pollSeq += 1;
      state.sessionSubagents = [];
      state.inlineCards.clear();
      if (state.sideOpen && host.getSplitState?.()?.kind === 'subagent') {
        state.sideOpen = false;
        stopDetailStream();
        host.closeSplitCanvas?.();
      }
      renderDock();
      refresh(true);
    });
    host.on?.('turn:completed', () => {
      refresh(true);
    });

    refresh(true);

    return {
      open,
      close,
      watch,
      renderSideWatcher,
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
    watch: (id) => instance?.watch(id),
    renderSideWatcher: (container) => instance?.renderSideWatcher(container),
    isOpen: () => Boolean(instance?.isOpen()),
    refresh: (force) => instance?.refresh(force),
    handleSubagentStart: (ev, msgRow) => instance?.handleSubagentStart(ev, msgRow),
    handleSubagentProgress: (ev, msgRow) => instance?.handleSubagentProgress(ev, msgRow),
    handleSubagentDone: (ev, msgRow) => instance?.handleSubagentDone(ev, msgRow),
  };
})();
