/* ==========================================================================
   Sovereign Studio — Harness Ergonomics Widgets
   1. Live Task Checklist Strip (#todo-strip above .composer-card)
   2. Inline ask_user Clarification Card (inside #chat)
   3. Background Tasks Indicator & Popover (#bg-tasks-btn + Split-Canvas Tail)
   4. Subagent Specialist Chips & 1-Click Undo Turn Checkpoint
   Zero-build classic script module (file:// & http:// compatible)
   ========================================================================== */
(function () {
  'use strict';

  window.StudioModules = window.StudioModules || {};

  function createHarnessErgonomics() {
    let host = null;

    // 1. Live Task Checklist Strip state
    let todoItems = [];
    let todoExpanded = false;
    let todoVisible = false;

    // 3. Background Tasks state
    let bgTasks = [];
    let bgPopoverOpen = false;
    let bgPollTimer = null;
    let bgPollInFlight = false;
    let bgPollErrorCount = 0;
    let tailTimer = null;
    let tailInFlight = false;
    let activeTailTaskId = null;
    let activeTailLabel = '';

    // 4. Subagent tracking per reasoning panel element
    const panelSubagents = new WeakMap();

    const $ = (sel) => document.querySelector(sel);

    function esc(s) {
      if (host?.escHtml) return host.escHtml(s);
      return String(s ?? '')
        .replace(/&/g, '&amp;')
        .replace(/</g, '&lt;')
        .replace(/>/g, '&gt;');
    }

    function escA(s) {
      if (host?.escAttr) return host.escAttr(s);
      return esc(s).replace(/"/g, '&quot;').replace(/'/g, '&#39;');
    }

    function formatElapsed(sec) {
      if (sec == null || !Number.isFinite(Number(sec))) return '—';
      const total = Math.max(0, Math.round(Number(sec)));
      if (total < 60) return `${total}s`;
      const mins = Math.floor(total / 60);
      const rem = total % 60;
      if (mins < 60) return `${mins}m ${rem}s`;
      const hrs = Math.floor(mins / 60);
      return `${hrs}h ${mins % 60}m`;
    }

    /* ── 1. Live Task Checklist Strip (#todo-strip) ──────────────────────── */

    function normalizeTodoStatus(raw) {
      const s = String(raw || 'pending').toLowerCase().replace(/[\s-]+/g, '_');
      if (s === 'done' || s === 'completed' || s === 'complete' || s === 'finished' || s === 'ok') {
        return 'done';
      }
      if (s === 'in_progress' || s === 'running' || s === 'active' || s === 'working') {
        return 'in_progress';
      }
      if (s === 'blocked' || s === 'failed' || s === 'error' || s === 'stuck') {
        return 'blocked';
      }
      if (s === 'skipped' || s === 'skip' || s === 'cancelled' || s === 'canceled') {
        return 'skipped';
      }
      return 'pending';
    }

    function normalizeTodoItems(raw) {
      const arr = Array.isArray(raw)
        ? raw
        : (Array.isArray(raw?.items)
          ? raw.items
          : (Array.isArray(raw?.todos)
            ? raw.todos
            : (Array.isArray(raw?.list) ? raw.list : [])));

      return arr
        .map((item, idx) => {
          if (typeof item === 'string') {
            return {
              id: String(idx + 1),
              content: item,
              activeForm: '',
              status: 'pending',
              note: '',
            };
          }
          if (!item || typeof item !== 'object') return null;
          const content = String(
            item.content || item.title || item.label || item.text || item.task || item.id || ''
          ).trim();
          if (!content) return null;
          return {
            id: String(item.id ?? idx + 1),
            content,
            activeForm: String(item.active_form || item.activeForm || '').trim(),
            status: normalizeTodoStatus(item.status || item.state),
            note: String(item.note || item.reason || item.blocker || '').trim(),
          };
        })
        .filter(Boolean);
    }

    function renderTodoStrip() {
      const strip = $('#todo-strip');
      if (!strip) return;

      if (!todoItems.length) {
        todoVisible = false;
        strip.classList.add('hidden');
        strip.classList.remove('expanded', 'entering');
        strip.innerHTML = '';
        return;
      }

      const wasHidden = !todoVisible || strip.classList.contains('hidden');
      todoVisible = true;

      const total = todoItems.length;
      const doneCount = todoItems.filter((t) => t.status === 'done').length;
      const resolvedCount = todoItems.filter((t) => t.status === 'done' || t.status === 'skipped').length;
      const activeItem = todoItems.find((t) => t.status === 'in_progress');
      const blockedItem = todoItems.find((t) => t.status === 'blocked');
      const pendingItem = todoItems.find((t) => t.status === 'pending');

      let headerState = 'pending';
      let headerIconHtml = '<span class="todo-dot pending" aria-hidden="true"></span>';
      let summaryText = '';

      if (resolvedCount === total) {
        headerState = 'done';
        headerIconHtml = '<span class="todo-dot done" aria-hidden="true">✓</span>';
        summaryText = doneCount === total ? 'All tasks complete' : 'All tasks resolved';
      } else if (activeItem) {
        headerState = 'in_progress';
        headerIconHtml = '<span class="todo-dot in_progress" aria-hidden="true"></span>';
        summaryText = activeItem.activeForm || activeItem.content;
      } else if (blockedItem) {
        headerState = 'blocked';
        headerIconHtml = '<span class="todo-dot blocked" aria-hidden="true"></span>';
        summaryText = blockedItem.content;
      } else if (pendingItem) {
        headerState = 'pending';
        headerIconHtml = '<span class="todo-dot pending" aria-hidden="true"></span>';
        summaryText = pendingItem.content;
      }

      const noun = total === 1 ? 'task' : 'tasks';
      const rowsHtml = todoItems.map((item) => {
        const dotInner = item.status === 'done' ? '✓' : (item.status === 'skipped' ? '–' : '');
        const statusTag = item.status === 'blocked'
          ? '<span class="todo-item-tag blocked">Blocked</span>'
          : (item.status === 'in_progress'
            ? '<span class="todo-item-tag active">Active</span>'
            : (item.status === 'skipped'
              ? '<span class="todo-item-tag skipped">Skipped</span>'
              : ''));
        const noteHtml = item.note
          ? `<div class="todo-item-note">${esc(item.note)}</div>`
          : '';
        return `
          <div class="todo-item status-${escA(item.status)}">
            <span class="todo-dot ${escA(item.status)}" aria-hidden="true">${dotInner}</span>
            <div class="todo-item-copy">
              <div class="todo-item-text">${esc(item.content)}</div>
              ${noteHtml}
            </div>
            ${statusTag}
          </div>
        `;
      }).join('');

      strip.innerHTML = `
        <button type="button" class="todo-strip-head state-${escA(headerState)}" id="todo-strip-toggle" aria-expanded="${todoExpanded ? 'true' : 'false'}">
          ${headerIconHtml}
          <span class="todo-progress-count">${doneCount}/${total} ${noun}</span>
          ${summaryText ? `<span class="todo-head-sep" aria-hidden="true">·</span><span class="todo-head-summary">${esc(summaryText)}</span>` : ''}
          <span class="todo-head-chev" aria-hidden="true">▸</span>
        </button>
        <div class="todo-list-wrap" aria-hidden="${todoExpanded ? 'false' : 'true'}">
          <div class="todo-list">${rowsHtml}</div>
        </div>
      `;

      strip.classList.remove('hidden');
      strip.classList.toggle('expanded', todoExpanded);
      if (wasHidden) {
        strip.classList.add('entering');
        setTimeout(() => strip.classList.remove('entering'), 240);
      }

      const toggleBtn = strip.querySelector('#todo-strip-toggle');
      if (toggleBtn) {
        toggleBtn.onclick = () => {
          todoExpanded = !todoExpanded;
          strip.classList.toggle('expanded', todoExpanded);
          toggleBtn.setAttribute('aria-expanded', todoExpanded ? 'true' : 'false');
          const wrap = strip.querySelector('.todo-list-wrap');
          if (wrap) wrap.setAttribute('aria-hidden', todoExpanded ? 'false' : 'true');
        };
      }
    }

    function handleTodoUpdated(ev) {
      todoItems = normalizeTodoItems(ev);
      renderTodoStrip();
    }

    function clearTodos() {
      todoItems = [];
      todoExpanded = false;
      renderTodoStrip();
    }

    async function loadTodos(sessionId) {
      const sid = sessionId || host?.getSessionId?.();
      if (!sid) {
        clearTodos();
        return;
      }
      try {
        const res = await host.apiFetch(`/api/todos/${encodeURIComponent(sid)}`);
        if (!res.ok) {
          clearTodos();
          return;
        }
        const data = await res.json().catch(() => null);
        // Ignore stale response if session changed while fetching
        if (host?.getSessionId?.() && host.getSessionId() !== sid) return;
        todoItems = normalizeTodoItems(data);
        renderTodoStrip();
      } catch {
        // Silent if offline or endpoint unavailable
      }
    }

    /* ── 2. Inline ask_user Clarification Card (inside #chat) ────────────── */

    function normalizeAskOption(opt, idx) {
      if (typeof opt === 'string') {
        return { value: opt, label: opt, description: '', index: idx + 1 };
      }
      if (!opt || typeof opt !== 'object') {
        return { value: String(opt ?? idx + 1), label: String(opt ?? idx + 1), description: '', index: idx + 1 };
      }
      const label = String(opt.label || opt.text || opt.title || opt.value || opt.id || `Option ${idx + 1}`);
      const value = String(opt.value ?? opt.id ?? label);
      const description = String(opt.description || opt.detail || opt.hint || '').trim();
      return { value, label, description, index: idx + 1 };
    }

    function handleAskUser(ev, container) {
      const target = container || $('#chat');
      if (!target || !ev) return null;

      const askId = String(ev.id || ev.ask_id || ev.request_id || '').trim();
      const question = String(ev.question || ev.prompt || ev.message || 'Clarification needed').trim();
      const multiSelect = Boolean(ev.multi_select ?? ev.multiSelect ?? false);
      const rawOptions = Array.isArray(ev.options) ? ev.options : [];
      const options = rawOptions.map(normalizeAskOption);

      // Deduplicate if an unresolved card with the same ID already exists
      if (askId) {
        const existing = target.querySelector(`.ask-user-card[data-ask-id="${CSS.escape(askId)}"]`);
        if (existing && !existing.classList.contains('resolved')) {
          existing.scrollIntoView({ behavior: 'smooth', block: 'nearest' });
          return existing;
        }
      }

      const card = document.createElement('div');
      card.className = 'ask-user-card';
      if (askId) card.dataset.askId = askId;

      const selectedIndices = new Set();

      const headerHtml = `
        <div class="ask-card-head">
          <span class="ask-card-badge">
            <span class="ask-card-dot" aria-hidden="true"></span>
            <span>Clarification</span>
          </span>
          ${multiSelect ? '<span class="ask-mode-hint">Select one or more</span>' : (options.length ? '<span class="ask-mode-hint">Choose one</span>' : '')}
        </div>
        <div class="ask-card-question">${esc(question)}</div>
      `;

      const optionsHtml = options.length
        ? `<div class="ask-options ${multiSelect ? 'multi' : 'single'}" role="${multiSelect ? 'group' : 'radiogroup'}" aria-label="Options">
            ${options.map((opt) => `
              <button type="button" class="ask-opt-btn ${multiSelect ? 'pill' : 'radio'}" data-opt-idx="${opt.index - 1}" aria-pressed="false">
                <span class="ask-opt-num">${opt.index}</span>
                <span class="ask-opt-indicator" aria-hidden="true"></span>
                <span class="ask-opt-copy">
                  <span class="ask-opt-label">${esc(opt.label)}</span>
                  ${opt.description ? `<span class="ask-opt-desc">${esc(opt.description)}</span>` : ''}
                </span>
              </button>
            `).join('')}
          </div>`
        : '';

      const footerHtml = `
        <div class="ask-other-row">
          <input type="text" class="ask-other-input" placeholder="${options.length ? 'Other…' : 'Type your answer…'}" autocomplete="off" />
          <button type="button" class="btn-primary btn-xs ask-submit-btn" disabled>Submit</button>
        </div>
        <div class="ask-error-msg hidden" role="alert"></div>
      `;

      card.innerHTML = headerHtml + optionsHtml + footerHtml;

      const optBtns = Array.from(card.querySelectorAll('.ask-opt-btn'));
      const otherInput = card.querySelector('.ask-other-input');
      const submitBtn = card.querySelector('.ask-submit-btn');
      const errEl = card.querySelector('.ask-error-msg');

      function syncOptionStates() {
        optBtns.forEach((btn) => {
          const idx = Number(btn.dataset.optIdx);
          const isSel = selectedIndices.has(idx);
          btn.classList.toggle('selected', isSel);
          btn.setAttribute('aria-pressed', isSel ? 'true' : 'false');
        });
        const hasOther = Boolean(otherInput && otherInput.value.trim().length > 0);
        if (submitBtn) {
          submitBtn.disabled = selectedIndices.size === 0 && !hasOther;
        }
      }

      optBtns.forEach((btn) => {
        btn.onclick = () => {
          if (card.classList.contains('resolved') || card.classList.contains('submitting')) return;
          const idx = Number(btn.dataset.optIdx);
          if (multiSelect) {
            if (selectedIndices.has(idx)) selectedIndices.delete(idx);
            else selectedIndices.add(idx);
          } else {
            if (selectedIndices.has(idx)) {
              selectedIndices.clear();
            } else {
              selectedIndices.clear();
              selectedIndices.add(idx);
            }
          }
          if (errEl) errEl.classList.add('hidden');
          syncOptionStates();
        };
      });

      if (otherInput) {
        otherInput.addEventListener('input', () => {
          if (errEl) errEl.classList.add('hidden');
          syncOptionStates();
        });
        otherInput.addEventListener('keydown', (e) => {
          if (e.key === 'Enter' && !e.shiftKey) {
            e.preventDefault();
            if (submitBtn && !submitBtn.disabled) submitAnswer();
          }
        });
      }

      async function submitAnswer() {
        if (card.classList.contains('resolved') || card.classList.contains('submitting')) return;
        const pickedOpts = Array.from(selectedIndices)
          .sort((a, b) => a - b)
          .map((idx) => options[idx])
          .filter(Boolean);
        const otherText = (otherInput?.value || '').trim();

        if (!pickedOpts.length && !otherText) return;

        const selected = pickedOpts.map((o) => o.value);
        const displayParts = pickedOpts.map((o) => o.label);
        if (otherText) displayParts.push(otherText);
        const answer = displayParts.join(', ');

        if (!askId) {
          if (errEl) {
            errEl.textContent = 'Missing clarification request ID from backend.';
            errEl.classList.remove('hidden');
          }
          return;
        }

        card.classList.add('submitting');
        optBtns.forEach((b) => { b.disabled = true; });
        if (otherInput) otherInput.disabled = true;
        if (submitBtn) {
          submitBtn.disabled = true;
          submitBtn.textContent = 'Sending…';
        }
        if (errEl) errEl.classList.add('hidden');

        try {
          const res = await host.apiFetch(`/api/ask/${encodeURIComponent(askId)}`, {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ answer, selected }),
          });
          if (!res.ok) {
            const bodyTxt = await res.text().catch(() => '');
            throw new Error(bodyTxt.trim() || `HTTP ${res.status}`);
          }
          card.classList.remove('submitting');
          card.classList.add('resolved');
          card.innerHTML = `
            <div class="ask-resolved-row">
              <span class="ask-resolved-ico" aria-hidden="true">✓</span>
              <div class="ask-resolved-copy">
                <div class="ask-resolved-q">${esc(question)}</div>
                <div class="ask-resolved-a">Answered: <strong>${esc(answer)}</strong></div>
              </div>
            </div>
          `;
          host?.scrollChat?.();
        } catch (err) {
          card.classList.remove('submitting');
          optBtns.forEach((b) => { b.disabled = false; });
          if (otherInput) otherInput.disabled = false;
          if (submitBtn) submitBtn.textContent = 'Submit';
          syncOptionStates();
          if (errEl) {
            errEl.textContent = `Could not submit answer: ${err?.message || 'request failed'}`;
            errEl.classList.remove('hidden');
          }
          host?.showToast?.(`Clarification failed: ${err?.message || 'request failed'}`, 'err');
        }
      }

      if (submitBtn) {
        submitBtn.onclick = submitAnswer;
      }

      target.appendChild(card);
      host?.scrollChat?.(true);
      if (!options.length && otherInput) {
        otherInput.focus();
      }
      return card;
    }

    /* ── 3. Background Tasks Indicator & Popover ─────────────────────────── */

    function normalizeTask(t) {
      if (!t || typeof t !== 'object') return null;
      const id = String(t.id ?? t.task_id ?? '').trim();
      if (!id) return null;
      const rawStatus = String(t.status || (t.running ? 'running' : 'done')).toLowerCase();
      const isActive = rawStatus === 'running'
        || rawStatus === 'pending'
        || rawStatus === 'queued'
        || rawStatus === 'active'
        || t.running === true;
      const isError = rawStatus === 'failed'
        || rawStatus === 'error'
        || rawStatus === 'killed'
        || rawStatus === 'cancelled'
        || rawStatus === 'canceled'
        || (t.exit_code != null && Number(t.exit_code) !== 0);
      const stateKind = isActive ? 'running' : (isError ? 'err' : 'done');
      const elapsedS = t.elapsed_s != null
        ? Number(t.elapsed_s)
        : (t.elapsed_secs != null
          ? Number(t.elapsed_secs)
          : (t.elapsed_ms != null ? Number(t.elapsed_ms) / 1000 : null));
      return {
        id,
        label: String(t.label || t.name || t.command || t.cmd || id).trim(),
        status: rawStatus,
        stateKind,
        isActive,
        elapsed_s: elapsedS,
        exit_code: t.exit_code ?? null,
      };
    }

    function renderBgTasksChip() {
      const btn = $('#bg-tasks-btn');
      if (!btn) return;
      const activeCount = bgTasks.filter((t) => t.isActive).length;

      if (bgTasks.length === 0) {
        btn.classList.add('hidden');
        btn.classList.remove('active');
        btn.textContent = '0 bg';
        btn.setAttribute('aria-expanded', 'false');
        if (bgPopoverOpen) closeTasksPopover();
        return;
      }

      btn.classList.remove('hidden');
      if (activeCount > 0) {
        btn.classList.add('active');
        btn.innerHTML = `<span class="bg-tasks-dot" aria-hidden="true"></span><span>${activeCount} bg running</span>`;
        btn.title = `${activeCount} active background task${activeCount === 1 ? '' : 's'} (${bgTasks.length} total)`;
      } else {
        btn.classList.remove('active');
        btn.textContent = `${bgTasks.length} bg`;
        btn.title = `${bgTasks.length} recent background task${bgTasks.length === 1 ? '' : 's'}`;
      }
      btn.setAttribute('aria-expanded', bgPopoverOpen ? 'true' : 'false');
    }

    function positionTasksPopover() {
      const pop = $('#bg-tasks-popover');
      const btn = $('#bg-tasks-btn');
      if (!pop || !btn) return;
      const rect = btn.getBoundingClientRect();
      const popW = Math.min(340, window.innerWidth - 20);
      const left = Math.max(10, Math.min(rect.left - 8, window.innerWidth - popW - 10));
      const bottom = Math.max(12, window.innerHeight - rect.top + 10);
      pop.style.left = `${Math.round(left)}px`;
      pop.style.bottom = `${Math.round(bottom)}px`;
      pop.style.top = 'auto';
      pop.style.right = 'auto';
    }

    function renderBgTasksPopover() {
      const pop = $('#bg-tasks-popover');
      if (!pop) return;
      if (!bgPopoverOpen) {
        pop.classList.add('hidden');
        return;
      }

      const activeCount = bgTasks.filter((t) => t.isActive).length;
      const listHtml = bgTasks.length
        ? bgTasks.map((task) => {
            const killLocked = !task.isActive;
            return `
              <div class="bg-task-row state-${escA(task.stateKind)}">
                <div class="bg-task-top">
                  <span class="bg-task-status-dot ${escA(task.stateKind)}" aria-hidden="true"></span>
                  <span class="bg-task-label" title="${escA(task.label)}">${esc(task.label)}</span>
                </div>
                <div class="bg-task-meta-row">
                  <span class="bg-task-meta">
                    <span class="bg-task-state">${esc(task.status)}</span>
                    <span aria-hidden="true">·</span>
                    <span class="bg-task-elapsed">${esc(formatElapsed(task.elapsed_s))}</span>
                  </span>
                  <div class="bg-task-actions">
                    <button type="button" class="btn-ghost btn-xs bg-task-tail-btn" data-task-id="${escA(task.id)}">Tail Log</button>
                    <button type="button" class="btn-ghost btn-xs bg-task-kill-btn ${killLocked ? 'btn-locked' : ''}" data-task-id="${escA(task.id)}" ${killLocked ? 'disabled title="Task has already finished."' : 'title="Terminate running background task"'}>Kill</button>
                  </div>
                </div>
              </div>
            `;
          }).join('')
        : '<div class="bg-task-empty">No active or recent background tasks.</div>';

      pop.innerHTML = `
        <div class="popover-head">
          <span>Background Tasks${activeCount > 0 ? ` (${activeCount} active)` : ''}</span>
          <div class="bg-pop-head-btns">
            <button type="button" class="icon-btn-xs" id="bg-tasks-refresh-btn" title="Refresh tasks" aria-label="Refresh tasks">↻</button>
            <button type="button" class="icon-btn-xs" id="bg-tasks-close-btn" title="Close" aria-label="Close">×</button>
          </div>
        </div>
        <div class="bg-tasks-list">${listHtml}</div>
      `;

      pop.classList.remove('hidden');
      positionTasksPopover();

      const refreshBtn = pop.querySelector('#bg-tasks-refresh-btn');
      if (refreshBtn) refreshBtn.onclick = () => pollTasks(true);

      const closeBtn = pop.querySelector('#bg-tasks-close-btn');
      if (closeBtn) closeBtn.onclick = () => closeTasksPopover();

      pop.querySelectorAll('.bg-task-tail-btn').forEach((btn) => {
        btn.onclick = () => {
          const id = btn.dataset.taskId;
          const task = bgTasks.find((t) => t.id === id);
          if (task) tailTaskLog(task.id, task.label, task.isActive);
        };
      });

      pop.querySelectorAll('.bg-task-kill-btn').forEach((btn) => {
        btn.onclick = () => {
          const id = btn.dataset.taskId;
          const task = bgTasks.find((t) => t.id === id);
          if (task && task.isActive) killTask(task.id, task.label, btn);
        };
      });
    }

    function openTasksPopover() {
      bgPopoverOpen = true;
      renderBgTasksChip();
      renderBgTasksPopover();
      pollTasks(true);
    }

    function closeTasksPopover() {
      bgPopoverOpen = false;
      renderBgTasksChip();
      const pop = $('#bg-tasks-popover');
      if (pop) pop.classList.add('hidden');
    }

    function toggleTasksPopover() {
      if (bgPopoverOpen) closeTasksPopover();
      else openTasksPopover();
    }

    function isTasksPopoverOpen() {
      return bgPopoverOpen;
    }

    function stopTailPolling() {
      if (tailTimer) {
        clearInterval(tailTimer);
        tailTimer = null;
      }
      tailInFlight = false;
      activeTailTaskId = null;
      activeTailLabel = '';
    }

    async function fetchTaskOutput(taskId) {
      const res = await host.apiFetch(`/api/tasks/${encodeURIComponent(taskId)}/output?tail=120`);
      if (!res.ok) {
        throw new Error(`HTTP ${res.status}`);
      }
      const ct = (res.headers.get('content-type') || '').toLowerCase();
      if (ct.includes('application/json')) {
        const d = await res.json().catch(() => ({}));
        const out = d.output ?? d.stdout ?? d.log ?? d.logs ?? d.text ?? '';
        const stderr = d.stderr ? `\n--- stderr ---\n${d.stderr}` : '';
        return {
          text: String(out) + (stderr && !String(out).includes(String(d.stderr)) ? stderr : ''),
          status: d.status || null,
          running: typeof d.running === 'boolean' ? d.running : null,
          elapsed_s: d.elapsed_s ?? null,
        };
      }
      const txt = await res.text();
      return { text: txt, status: null, running: null, elapsed_s: null };
    }

    async function tailTaskLog(taskId, label, isActiveHint) {
      stopTailPolling();
      closeTasksPopover();
      activeTailTaskId = taskId;
      activeTailLabel = label || taskId;

      const refreshOnce = async (silent, inPlaceOnly) => {
        if (tailInFlight) return;
        tailInFlight = true;
        try {
          const out = await fetchTaskOutput(taskId);
          if (activeTailTaskId !== taskId) return;
          const taskObj = bgTasks.find((t) => t.id === taskId);
          const running = out.running != null ? out.running : (taskObj ? taskObj.isActive : Boolean(isActiveHint));
          const statusLabel = out.status || (taskObj ? taskObj.status : (running ? 'running' : 'done'));
          const elapsedVal = out.elapsed_s != null ? out.elapsed_s : taskObj?.elapsed_s;
          const subtitle = `${taskId} · ${statusLabel}${elapsedVal != null ? ` · ${formatElapsed(elapsedVal)}` : ''} · tail 120`;
          const text = out.text || '(No output emitted yet)';

          if (inPlaceOnly) {
            const st = host?.getSplitState?.();
            if (!st || !st.open || st.kind !== 'terminal' || st.terminalTaskId !== taskId) {
              stopTailPolling();
              return;
            }
            host?.updateTerminalOutput?.(taskId, text, subtitle, running);
          } else {
            host.openSplitCanvas({
              tab: 'screen',
              kind: 'terminal',
              title: `Task Log · ${activeTailLabel}`,
              subtitle,
              screenText: text,
              terminalTaskId: taskId,
              terminalRunning: running,
              onRefreshTerminal: () => refreshOnce(false, false),
            });
          }

          if (!running && tailTimer) {
            clearInterval(tailTimer);
            tailTimer = null;
          }
        } catch (err) {
          if (!silent) {
            host?.showToast?.(`Could not tail task log: ${err?.message || 'offline'}`, 'err');
          }
        } finally {
          tailInFlight = false;
        }
      };

      await refreshOnce(false, false);

      // Live auto-tail while Split-Canvas remains open on this running terminal task (never hijacks user's active tab)
      const taskNow = bgTasks.find((t) => t.id === taskId);
      if (taskNow ? taskNow.isActive : Boolean(isActiveHint)) {
        tailTimer = setInterval(() => {
          if (document.hidden) return;
          const st = host?.getSplitState?.();
          if (!st || !st.open || st.kind !== 'terminal' || st.terminalTaskId !== taskId) {
            stopTailPolling();
            return;
          }
          refreshOnce(true, true);
        }, 2500);
      }
    }

    async function killTask(taskId, label, btnEl) {
      if (btnEl) {
        btnEl.disabled = true;
        btnEl.textContent = 'Killing…';
      }
      try {
        const res = await host.apiFetch(`/api/tasks/${encodeURIComponent(taskId)}/kill`, {
          method: 'POST',
        });
        if (!res.ok) {
          const txt = await res.text().catch(() => '');
          throw new Error(txt.trim() || `HTTP ${res.status}`);
        }
        host?.showToast?.(`Killed background task "${label || taskId}".`, 'ok');
        await pollTasks(true);
      } catch (err) {
        if (btnEl) {
          btnEl.disabled = false;
          btnEl.textContent = 'Kill';
        }
        host?.showToast?.(`Failed to kill task: ${err?.message || 'request error'}`, 'err');
      }
    }

    function scheduleBgPoll() {
      if (bgPollTimer) clearTimeout(bgPollTimer);
      const ms = bgPollErrorCount > 0
        ? Math.min(120000, 8000 * Math.pow(2, bgPollErrorCount))
        : 8000;
      bgPollTimer = setTimeout(() => pollTasks(false), ms);
    }

    async function pollTasks(force = false) {
      if (!force && document.hidden) {
        scheduleBgPoll();
        return;
      }
      if (bgPollInFlight) return;
      bgPollInFlight = true;
      if (force) bgPollErrorCount = 0;
      try {
        const res = await host.apiFetch('/api/tasks');
        if (!res.ok) {
          // Exponential backoff on 404 / unavailable so we never hammer missing endpoints
          bgPollErrorCount = Math.min(bgPollErrorCount + 1, 5);
          if (bgTasks.length) {
            bgTasks = [];
            renderBgTasksChip();
            if (bgPopoverOpen) renderBgTasksPopover();
          }
          return;
        }
        bgPollErrorCount = 0;
        const data = await res.json().catch(() => null);
        const rawList = Array.isArray(data)
          ? data
          : (Array.isArray(data?.tasks) ? data.tasks : (Array.isArray(data?.items) ? data.items : []));
        bgTasks = rawList.map(normalizeTask).filter(Boolean);
        renderBgTasksChip();
        if (bgPopoverOpen) renderBgTasksPopover();
      } catch {
        bgPollErrorCount = Math.min(bgPollErrorCount + 1, 5);
      } finally {
        bgPollInFlight = false;
        scheduleBgPoll();
      }
    }

    /* ── 4. Subagent Chips & 1-Click Undo Turn Checkpoint ────────────────── */

    function ensureSubagentBar(reasoningPanel) {
      const panelEl = reasoningPanel?.el;
      if (!panelEl) return null;
      let bar = panelEl.querySelector('.subagent-chips-bar');
      if (!bar) {
        bar = document.createElement('div');
        bar.className = 'subagent-chips-bar';
        const body = panelEl.querySelector('.reasoning-body');
        if (body) panelEl.insertBefore(bar, body);
        else panelEl.appendChild(bar);
      }
      return bar;
    }

    function getSubagentKey(ev) {
      return String(
        ev?.id || ev?.subagent_id || ev?.call_id || ev?.role || ev?.agent || ev?.specialist || ev?.name || 'specialist'
      );
    }

    function getSubagentRole(ev) {
      return String(
        ev?.role || ev?.agent || ev?.specialist || ev?.name || ev?.subagent || 'specialist'
      ).trim();
    }

    function handleSubagentStart(reasoningPanel, ev) {
      const bar = ensureSubagentBar(reasoningPanel);
      if (!bar || !ev) return;

      const panelEl = reasoningPanel.el;
      let map = panelSubagents.get(panelEl);
      if (!map) {
        map = new Map();
        panelSubagents.set(panelEl, map);
      }

      const key = getSubagentKey(ev);
      const role = getSubagentRole(ev);
      const goal = String(ev.prompt_preview || ev.task || ev.goal || ev.prompt || ev.summary || '').trim();

      let rec = map.get(key);
      if (!rec) {
        const chip = document.createElement('button');
        chip.type = 'button';
        chip.className = 'subagent-chip running clickable';
        chip.dataset.subagentId = key;
        chip.onclick = () => window.StudioModules?.SubagentsPanel?.watch?.(key);
        bar.appendChild(chip);
        rec = { el: chip, role, startedAt: performance.now() };
        map.set(key, rec);
      } else {
        rec.el.className = 'subagent-chip running clickable';
        rec.role = role;
        rec.startedAt = performance.now();
      }

      rec.el.title = goal ? `${role}: ${goal} (click to inspect & steer)` : `${role} specialist running (click to inspect & steer)`;
      rec.el.innerHTML = `<span class="subagent-dot" aria-hidden="true"></span><span class="subagent-ico">⚡</span><span class="subagent-name">${esc(role)}</span><span class="subagent-meta">· running…</span>`;
      host?.scrollChat?.();
    }

    function handleSubagentProgress(reasoningPanel, ev) {
      const bar = ensureSubagentBar(reasoningPanel);
      if (!bar || !ev) return;

      const panelEl = reasoningPanel.el;
      let map = panelSubagents.get(panelEl);
      if (!map) {
        map = new Map();
        panelSubagents.set(panelEl, map);
      }

      const key = getSubagentKey(ev);
      const role = getSubagentRole(ev);
      let rec = map.get(key);
      if (!rec) {
        const chip = document.createElement('button');
        chip.type = 'button';
        chip.className = 'subagent-chip running clickable';
        chip.dataset.subagentId = key;
        chip.onclick = () => window.StudioModules?.SubagentsPanel?.watch?.(key);
        bar.appendChild(chip);
        rec = { el: chip, role, startedAt: performance.now() };
        map.set(key, rec);
      }

      const paused = String(ev.status || '').toLowerCase() === 'paused';
      const stepPart = ev.max_steps ? `${ev.step || 0}/${ev.max_steps}` : '';
      const act = String(ev.activity || (paused ? 'paused' : 'running…')).slice(0, 42);
      const meta = [stepPart, ev.tir_hops ? `${ev.tir_hops}h` : '', act].filter(Boolean).join(' · ');
      rec.el.className = `subagent-chip ${paused ? 'warn' : 'running'} clickable`;
      rec.el.title = `${role}: ${ev.activity || ev.status || 'running'} (click to inspect & steer)`;
      rec.el.innerHTML = `<span class="subagent-dot" aria-hidden="true"></span><span class="subagent-ico">${paused ? '⏸' : '⚡'}</span><span class="subagent-name">${esc(role)}</span><span class="subagent-meta">· ${esc(meta)}</span>`;
    }

    function handleSubagentDone(reasoningPanel, ev) {
      const bar = ensureSubagentBar(reasoningPanel);
      if (!bar || !ev) return;

      const panelEl = reasoningPanel.el;
      let map = panelSubagents.get(panelEl);
      if (!map) {
        map = new Map();
        panelSubagents.set(panelEl, map);
      }

      const key = getSubagentKey(ev);
      const role = getSubagentRole(ev);
      let rec = map.get(key);
      if (!rec) {
        const chip = document.createElement('button');
        chip.type = 'button';
        chip.dataset.subagentId = key;
        chip.onclick = () => window.StudioModules?.SubagentsPanel?.watch?.(key);
        bar.appendChild(chip);
        rec = { el: chip, role, startedAt: performance.now() };
        map.set(key, rec);
      }

      const rawStatus = String(ev.status || '').toLowerCase();
      const isKilled = rawStatus === 'killed' || rawStatus === 'cancelled' || rawStatus === 'canceled' || rawStatus === 'stopped';
      const isErr = !isKilled && (ev.ok === false || Boolean(ev.error) || rawStatus === 'error' || rawStatus === 'failed');
      const chipState = isKilled ? 'warn' : (isErr ? 'err' : 'done');
      const chipIcon = isKilled ? '■' : (isErr ? '✗' : '✓');
      const hopsRaw = ev.hops ?? ev.tir_hops ?? ev.steps ?? ev.tool_calls;
      const hops = hopsRaw != null && Number.isFinite(Number(hopsRaw)) ? Number(hopsRaw) : null;

      let elapsedStr = '';
      if (ev.elapsed_s != null && Number.isFinite(Number(ev.elapsed_s))) {
        elapsedStr = `${Number(ev.elapsed_s).toFixed(1)}s`;
      } else if (ev.elapsed_ms != null && Number.isFinite(Number(ev.elapsed_ms))) {
        elapsedStr = `${(Number(ev.elapsed_ms) / 1000).toFixed(1)}s`;
      } else if (ev.duration_ms != null && Number.isFinite(Number(ev.duration_ms))) {
        elapsedStr = `${(Number(ev.duration_ms) / 1000).toFixed(1)}s`;
      } else if (ev.latency_ms != null && Number.isFinite(Number(ev.latency_ms))) {
        elapsedStr = `${(Number(ev.latency_ms) / 1000).toFixed(1)}s`;
      } else if (rec.startedAt) {
        elapsedStr = `${((performance.now() - rec.startedAt) / 1000).toFixed(1)}s`;
      }

      const metaParts = [];
      if (isKilled) metaParts.push('stopped');
      else if (isErr) metaParts.push('failed');
      if (hops != null) metaParts.push(`${hops} hop${hops === 1 ? '' : 's'}`);
      if (elapsedStr) metaParts.push(elapsedStr);

      const summary = String(ev.summary || ev.error || '').trim();
      rec.el.className = `subagent-chip ${chipState} clickable`;
      rec.el.title = summary ? `${role}: ${summary} (click to inspect or follow up)` : `${role} (${metaParts.join(' · ')}) — click to inspect`;
      rec.el.innerHTML = `<span class="subagent-ico">${chipIcon}</span><span class="subagent-name">${esc(role)}</span>${metaParts.length ? `<span class="subagent-meta">· ${esc(metaParts.join(' · '))}</span>` : ''}`;
      host?.scrollChat?.();
    }

    function attachUndoCheckpointButton(footerEl, checkpointEv, fallbackSessionId) {
      if (!footerEl || !checkpointEv) return null;
      if (footerEl.querySelector('.undo-turn-btn')) return footerEl.querySelector('.undo-turn-btn');

      const sessionId = String(
        checkpointEv.session_id || fallbackSessionId || host?.getSessionId?.() || ''
      ).trim();
      const turn = checkpointEv.turn ?? checkpointEv.turn_id ?? checkpointEv.turn_index ?? checkpointEv.id;
      if (!sessionId || turn == null || String(turn).trim() === '') return null;

      const btn = document.createElement('button');
      btn.type = 'button';
      btn.className = 'fb-btn undo-turn-btn';
      btn.textContent = '↺ Undo Turn';
      const treeHint = checkpointEv.tree_hash || checkpointEv.hash || '';
      btn.title = treeHint
        ? `Restore workspace snapshot before turn ${turn} (${String(treeHint).slice(0, 10)})`
        : `Restore workspace snapshot before turn ${turn}`;

      let armed = false;
      let armTimer = null;
      let restoring = false;

      const disarm = () => {
        armed = false;
        if (armTimer) {
          clearTimeout(armTimer);
          armTimer = null;
        }
        if (!restoring && !btn.classList.contains('undone')) {
          btn.classList.remove('armed');
          btn.textContent = '↺ Undo Turn';
        }
      };

      btn.onclick = async () => {
        if (restoring || btn.classList.contains('undone')) return;
        if (!armed) {
          armed = true;
          btn.classList.add('armed');
          btn.textContent = '↺ Confirm Undo?';
          armTimer = setTimeout(disarm, 5000);
          return;
        }

        disarm();
        restoring = true;
        btn.disabled = true;
        btn.textContent = 'Restoring…';

        try {
          const res = await host.apiFetch(
            `/api/checkpoints/${encodeURIComponent(sessionId)}/${encodeURIComponent(turn)}/restore`,
            { method: 'POST' }
          );
          if (!res.ok) {
            const errTxt = await res.text().catch(() => '');
            throw new Error(errTxt.trim() || `HTTP ${res.status}`);
          }
          const d = await res.json().catch(() => ({}));
          const backupRef = String(d.backup_ref || d.backup || d.ref || d.backup_branch || '').trim();
          const treeHash = String(d.tree_hash || d.restored_tree || d.tree || d.hash || treeHint || '').trim();

          btn.classList.add('undone');
          btn.textContent = '✓ Undone';
          btn.title = backupRef
            ? `Restored turn ${turn} (backup: ${backupRef})`
            : `Restored turn ${turn}`;

          const details = [];
          if (backupRef) details.push(`backup ${backupRef}`);
          if (treeHash) details.push(`tree ${treeHash.slice(0, 10)}`);
          host?.showToast?.(
            details.length ? `Turn ${turn} undone · ${details.join(' · ')}` : `Turn ${turn} restored from checkpoint.`,
            'ok'
          );
        } catch (err) {
          btn.disabled = false;
          btn.textContent = '↺ Undo Turn';
          host?.showToast?.(`Undo failed: ${err?.message || 'checkpoint restore error'}`, 'err');
        } finally {
          restoring = false;
        }
      };

      footerEl.appendChild(btn);
      return btn;
    }

    /* ── Lifecycle & Events ──────────────────────────────────────────────── */

    function init(studioHost) {
      host = studioHost;

      const bgBtn = $('#bg-tasks-btn');
      if (bgBtn) {
        bgBtn.addEventListener('click', (e) => {
          e.stopPropagation();
          toggleTasksPopover();
        });
      }

      document.addEventListener('click', (e) => {
        if (!bgPopoverOpen) return;
        const pop = $('#bg-tasks-popover');
        const btn = $('#bg-tasks-btn');
        if (pop && !pop.contains(e.target) && (!btn || !btn.contains(e.target))) {
          closeTasksPopover();
        }
      });

      window.addEventListener('resize', () => {
        if (bgPopoverOpen) positionTasksPopover();
      });

      host?.on?.('session:changed', (sessionId) => {
        todoExpanded = false;
        loadTodos(sessionId);
      });

      host?.on?.('split:closed', () => {
        stopTailPolling();
      });

      host?.on?.('split:opened', (st) => {
        if (st && (st.kind !== 'terminal' || st.terminalTaskId !== activeTailTaskId)) {
          stopTailPolling();
        }
      });

      document.addEventListener('visibilitychange', () => {
        if (!document.hidden && bgPollErrorCount === 0) {
          pollTasks(false);
        }
      });

      // Start graceful background tasks poll (exponential backoff on 404/offline, pauses when hidden)
      pollTasks(true);
    }

    return {
      init,
      loadTodos,
      clearTodos,
      handleTodoUpdated,
      handleAskUser,
      handleSubagentStart,
      handleSubagentProgress,
      handleSubagentDone,
      attachUndoCheckpointButton,
      pollTasks,
      openTasksPopover,
      closeTasksPopover,
      toggleTasksPopover,
      isTasksPopoverOpen,
      tailTaskLog,
      killTask,
    };
  }

  window.StudioModules.HarnessErgonomics = createHarnessErgonomics();
})();
