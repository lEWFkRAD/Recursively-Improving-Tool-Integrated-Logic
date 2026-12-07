/* ==========================================================================
   Sovereign Studio — Docked 2-Row Melange Recording Ribbon & Provenance Lens
   Follows melange-ux-design.md Rule Zero & plain office vocabulary
   Zero-build classic script module (file:// & http:// compatible)
   ========================================================================== */
(function () {
  'use strict';

  window.StudioModules = window.StudioModules || {};

  const FIDELITY_LABELS = {
    native: 'Full recording',
    full: 'Full recording',
    structure: 'Outline recording',
    outline: 'Outline recording',
    'screen-only': 'Video-only recording',
    screen_only: 'Video-only recording',
    offline: 'No recording',
  };

  const SPEEDS = [1, 2, 4];

  function createMelangeRibbon() {
    let host = null;
    let isOpen = false;
    let playing = false;
    let speedIdx = 0;
    let playTimer = null;
    let lensActive = false;
    let activePopover = null; // 'try' | 'change' | 'note' | 'rules' | null

    const state = {
      online: false,
      recordingId: null,
      recordingTitle: 'Current session',
      versions: [{ name: 'Original', fidelity: 'offline', steps: 0, fork: null }],
      branch: 'Original',
      fidelity: 'offline', // native | structure | screen-only | offline
      totalSteps: 0,
      currentStep: 0,
      splitStep: 0,
      isLive: false,
      sealValid: true,
      sealChecked: false,
      canClamp: false,
      notes: [], // [{ event_id, at_event, text }]
      steps: [], // [{ index, label, summary, kind }]
      houseRules: [], // [{ id, text, status, broken_at }]
      lastProvenance: null,
      screenText: '',
    };

    const $ = (sel) => document.querySelector(sel);

    function fidelityLabel() {
      return FIDELITY_LABELS[state.fidelity] || 'Offline';
    }

    function changeStepLockReason() {
      if (!state.online || state.fidelity === 'offline') {
        return 'Melange bridge is offline — connect a recording to inspect or change steps.';
      }
      if (!state.sealValid) {
        return 'This recording does not check out. Watching is allowed, but changing steps is locked.';
      }
      if (state.fidelity === 'structure' || state.fidelity === 'outline') {
        return 'Steps cannot be changed in an outline recording: the words themselves were not kept.';
      }
      if (state.fidelity === 'screen-only' || state.fidelity === 'screen_only') {
        return 'Nothing inside can be changed in a video-only recording: only pictures of the screen were kept.';
      }
      return 'In-place step clamping is not active on this gateway yet. Use "Try it differently from here…" to make a What-if copy instead.';
    }

    function tryDiffLockReason() {
      if (!state.online || state.fidelity === 'offline') {
        return 'Melange bridge is offline — start a recorded session to make a What-if copy.';
      }
      if (!state.sealValid) {
        return 'This recording does not check out. Watching is allowed, but making a What-if is locked.';
      }
      if (state.fidelity === 'screen-only' || state.fidelity === 'screen_only') {
        return 'Video-only recordings keep pictures of the screen only and cannot be forked into a What-if.';
      }
      return '';
    }

    function render() {
      const ribbon = $('#melange-ribbon');
      if (!ribbon) return;
      ribbon.classList.toggle('hidden', !isOpen);
      $('#melange-toggle-btn')?.classList.toggle('active', isOpen);
      if (!isOpen) return;

      const esc = host.escHtml;

      // Play / Pause button
      const playBtn = $('#mel-play');
      if (playBtn) {
        playBtn.textContent = playing ? '⏸ Pause' : '▶ Play';
        playBtn.disabled = state.totalSteps === 0;
      }

      const speedBtn = $('#mel-speed');
      if (speedBtn) {
        speedBtn.textContent = `${SPEEDS[speedIdx]}×`;
      }

      // Scrubber & shared prefix shading
      const slider = $('#mel-scrubber');
      const maxStep = Math.max(1, state.totalSteps);
      if (slider) {
        slider.min = state.totalSteps > 0 ? '1' : '0';
        slider.max = String(maxStep);
        slider.value = String(state.totalSteps > 0 ? Math.max(1, state.currentStep) : 0);
        slider.disabled = state.totalSteps === 0;
      }

      const sharedFill = $('#mel-shared-fill');
      const splitMark = $('#mel-split-mark');
      if (sharedFill && splitMark) {
        if (state.splitStep > 0 && state.totalSteps > 1) {
          const pct = Math.min(100, Math.max(0, ((state.splitStep - 1) / (state.totalSteps - 1)) * 100));
          sharedFill.style.width = `${pct.toFixed(2)}%`;
          sharedFill.classList.remove('hidden');
          splitMark.style.left = `${pct.toFixed(2)}%`;
          splitMark.classList.remove('hidden');
          splitMark.title = `What-if splits from Original at step ${state.splitStep}`;
        } else {
          sharedFill.style.width = '0%';
          sharedFill.classList.add('hidden');
          splitMark.classList.add('hidden');
        }
      }

      // Note dots on scrubber
      const noteDots = $('#mel-note-dots');
      if (noteDots) {
        if (state.totalSteps > 0 && state.notes.length) {
          noteDots.innerHTML = state.notes.map((n) => {
            const stepNum = Number(n.at_event || n.step || 1);
            const pct = state.totalSteps > 1
              ? Math.min(100, Math.max(0, ((stepNum - 1) / (state.totalSteps - 1)) * 100))
              : 50;
            return `<span class="mel-note-dot" style="left:${pct.toFixed(2)}%" title="Note at step ${stepNum}: ${host.escAttr(n.text || '')}"></span>`;
          }).join('');
        } else {
          noteDots.innerHTML = '';
        }
      }

      // Live indicator
      const liveDot = $('#mel-live-dot');
      if (liveDot) {
        liveDot.classList.toggle('hidden', !state.isLive);
      }

      // Step readout
      const readout = $('#mel-step-readout');
      if (readout) {
        if (state.totalSteps === 0) {
          readout.textContent = state.online ? 'No steps yet' : 'No recording';
        } else {
          readout.textContent = `Step ${state.currentStep} of ${state.totalSteps}`;
        }
      }

      // Version dropdown
      const verSel = $('#mel-version-select');
      if (verSel) {
        verSel.innerHTML = state.versions.map((v) => {
          const name = v.name || 'Original';
          const label = v.fork ? `What-if: ${name}` : name;
          return `<option value="${host.escAttr(name)}" ${name === state.branch ? 'selected' : ''}>${esc(label)}</option>`;
        }).join('');
      }

      // Seal badge
      const sealBtn = $('#mel-seal-btn');
      if (sealBtn) {
        sealBtn.classList.remove('ok', 'bad', 'offline');
        if (!state.online) {
          sealBtn.classList.add('offline');
          sealBtn.textContent = '○ Offline';
        } else if (state.sealValid) {
          sealBtn.classList.add('ok');
          sealBtn.textContent = '✓ Checked';
        } else {
          sealBtn.classList.add('bad');
          sealBtn.textContent = '⚠ Broken';
        }
      }

      // Fidelity badge (Rule Zero: always visible)
      const fidBadge = $('#mel-fidelity-badge');
      if (fidBadge) {
        fidBadge.textContent = fidelityLabel();
        fidBadge.dataset.fidelity = state.fidelity;
      }

      // Action buttons & Rule Zero locks
      const tryBtn = $('#mel-try-diff');
      if (tryBtn) {
        const lock = tryDiffLockReason();
        tryBtn.classList.toggle('btn-locked', Boolean(lock));
        tryBtn.title = lock || 'This makes a What-if copy. The original stays on the shelf, untouched.';
        tryBtn.textContent = lock ? '🔒 Try it differently from here…' : 'Try it differently from here…';
      }

      const changeBtn = $('#mel-change-step');
      if (changeBtn) {
        const lock = changeStepLockReason();
        changeBtn.classList.toggle('btn-locked', Boolean(lock));
        changeBtn.title = lock || 'Like fixing a cell in a spreadsheet. The steps after it redo themselves. The original never changes.';
        changeBtn.textContent = lock ? '🔒 Change this step…' : 'Change this step…';
      }

      const whereBtn = $('#mel-where-btn');
      if (whereBtn) {
        whereBtn.classList.toggle('active', lensActive);
      }

      const rulesBtn = $('#mel-rules-btn');
      if (rulesBtn) {
        const holding = state.houseRules.filter((r) => r.status === 'holding' || r.ok === true).length;
        const broken = state.houseRules.filter((r) => r.status === 'broken' || r.ok === false).length;
        if (broken > 0) {
          rulesBtn.textContent = `House rules · ${broken} broken`;
          rulesBtn.classList.add('warn');
        } else if (state.houseRules.length > 0) {
          rulesBtn.textContent = `House rules · ${holding}✓`;
          rulesBtn.classList.remove('warn');
        } else {
          rulesBtn.textContent = 'House rules';
          rulesBtn.classList.remove('warn');
        }
      }
    }

    function closePopover() {
      activePopover = null;
      const pop = $('#mel-popover');
      if (pop) {
        pop.classList.add('hidden');
        pop.innerHTML = '';
      }
    }

    function openPopover(kind, html) {
      if (activePopover === kind) {
        closePopover();
        return;
      }
      activePopover = kind;
      const pop = $('#mel-popover');
      if (!pop) return;
      pop.innerHTML = html;
      pop.classList.remove('hidden');
    }

    function showHonestReasonPopover(title, reason) {
      const esc = host.escHtml;
      openPopover('locked-' + title, `
        <div class="popover-head">
          <span>🔒 ${esc(title)}</span>
          <button type="button" class="icon-btn-xs" id="mel-pop-close" aria-label="Close" title="Close (Esc)">×</button>
        </div>
        <div class="popover-body-msg">${esc(reason)}</div>
      `);
      const cl = $('#mel-pop-close');
      if (cl) cl.onclick = closePopover;
    }

    function openTryDifferently() {
      const lock = tryDiffLockReason();
      if (lock) {
        showHonestReasonPopover('Try it differently from here', lock);
        return;
      }
      const esc = host.escHtml;
      openPopover('try', `
        <div class="popover-head">
          <span>Try it differently from step ${state.currentStep}</span>
          <button type="button" class="icon-btn-xs" id="mel-pop-close" aria-label="Close" title="Close (Esc)">×</button>
        </div>
        <div class="popover-body-msg">This makes a What-if copy. The original stays on the shelf, untouched.</div>
        <textarea id="mel-try-input" rows="2" class="mel-pop-input" placeholder="New instruction at this step…"></textarea>
        <div class="popover-actions">
          <span class="inline-msg" id="mel-try-status"></span>
          <button type="button" class="btn-primary btn-xs" id="mel-try-submit">Make the What-if</button>
        </div>
      `);
      $('#mel-pop-close').onclick = closePopover;
      $('#mel-try-input')?.focus();
      $('#mel-try-submit').onclick = async () => {
        const instruction = ($('#mel-try-input')?.value || '').trim();
        const statusEl = $('#mel-try-status');
        if (!instruction) {
          if (statusEl) statusEl.textContent = 'Enter a new instruction first.';
          return;
        }
        if (statusEl) statusEl.textContent = 'Creating What-if…';
        try {
          const res = await host.apiFetch('/api/melange/try-differently', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({
              store: state.recordingId,
              branch: state.branch,
              step: state.currentStep,
              note: instruction,
            }),
          });
          const d = await res.json().catch(() => ({}));
          if (!res.ok || d.ok === false || d.locked) {
            throw new Error(d.locked_reason || d.error || `HTTP ${res.status}`);
          }
          if (statusEl) {
            statusEl.textContent = 'Saved as the first step of the What-if. It runs when this recording is reopened in a live session.';
          }
          await loadRecording(state.recordingId, d.branch || state.branch);
        } catch (err) {
          if (statusEl) statusEl.textContent = `Could not make What-if: ${err.message}`;
        }
      };
    }

    function openChangeStep() {
      const lock = changeStepLockReason();
      showHonestReasonPopover(
        'Change this step',
        lock || 'In-place step clamping is not active on this gateway yet. Use "Try it differently from here…" to make a What-if copy instead.'
      );
    }

    function openNotePopover() {
      if (!state.online || state.totalSteps === 0) {
        showHonestReasonPopover(
          'Note',
          'No active recording step to pin a note to yet. Connect Melange or record a turn first.'
        );
        return;
      }
      openPopover('note', `
        <div class="popover-head">
          <span>Pin a note to step ${state.currentStep}</span>
          <button type="button" class="icon-btn-xs" id="mel-pop-close" aria-label="Close" title="Close (Esc)">×</button>
        </div>
        <div class="popover-body-msg">Saved directly inside the recording so everyone who opens it sees this sticky note.</div>
        <textarea id="mel-note-input" rows="2" class="mel-pop-input" placeholder="Write a sticky note…"></textarea>
        <div class="popover-actions">
          <span class="inline-msg" id="mel-note-status"></span>
          <button type="button" class="btn-primary btn-xs" id="mel-note-submit">Save Note</button>
        </div>
      `);
      $('#mel-pop-close').onclick = closePopover;
      $('#mel-note-input')?.focus();
      $('#mel-note-submit').onclick = async () => {
        const text = ($('#mel-note-input')?.value || '').trim();
        const statusEl = $('#mel-note-status');
        if (!text) return;
        if (statusEl) statusEl.textContent = 'Saving note…';
        try {
          const res = await host.apiFetch('/api/melange/note', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({
              store: state.recordingId,
              branch: state.branch,
              step: state.currentStep,
              text,
            }),
          });
          const d = await res.json().catch(() => ({}));
          if (!res.ok || d.ok === false || d.locked) {
            throw new Error(d.locked_reason || d.error || `HTTP ${res.status}`);
          }
          state.notes.push({ at_event: state.currentStep, step: state.currentStep, text });
          render();
          closePopover();
          host.showToast(`Note pinned to step ${state.currentStep}.`, 'ok');
        } catch (err) {
          if (statusEl) statusEl.textContent = `Could not save note: ${err.message}`;
        }
      };
    }

    function openHouseRulesPopover() {
      const esc = host.escHtml;
      let body = '';
      if (!state.online) {
        body = '<div class="popover-body-msg">Melange bridge is offline — connect a recording to check House rules.</div>';
      } else if (!state.houseRules.length) {
        body = '<div class="popover-body-msg">No House rules pinned on this recording yet.</div>';
      } else {
        body = `<div class="mel-rules-list">${state.houseRules.map((r) => {
          const broken = r.status === 'broken' || r.ok === false;
          const holding = r.status === 'holding' || r.ok === true;
          const badge = broken
            ? `<span class="rule-chip bad">Broken${r.broken_at != null ? ` at step ${esc(r.broken_at)}` : ''}</span>`
            : holding
              ? '<span class="rule-chip ok">Holding ✓</span>'
              : '<span class="rule-chip">Not checked</span>';
          return `<div class="mel-rule-row"><span>${esc(r.text || r.statement || r.rule || 'Rule')}</span>${badge}</div>`;
        }).join('')}</div>`;
      }

      openPopover('rules', `
        <div class="popover-head">
          <span>House rules</span>
          <button type="button" class="icon-btn-xs" id="mel-pop-close" aria-label="Close" title="Close (Esc)">×</button>
        </div>
        ${body}
      `);
      $('#mel-pop-close').onclick = closePopover;
    }

    function setLensActive(next) {
      lensActive = Boolean(next);
      document.body.classList.toggle('provenance-lens-active', lensActive);
      render();
      if (lensActive) {
        host.showToast('Where did this come from? Click any number, word, or code line to trace it (Esc to exit).', 'info');
      }
    }

    async function handleProvenanceClick(ev) {
      if (!lensActive) return;
      const target = ev.target.closest('#chat .bubble, #split-inspector-body');
      if (!target) return;
      if (ev.target.closest('button, a, input, select')) return;

      ev.preventDefault();
      ev.stopPropagation();

      // Highlight clicked element briefly
      document.querySelectorAll('.provenance-picked').forEach((el) => el.classList.remove('provenance-picked'));
      const leaf = ev.target;
      leaf.classList?.add('provenance-picked');

      const snippet = (leaf.textContent || '').trim().slice(0, 120);
      const rect = target.getBoundingClientRect();
      const cs = getComputedStyle(leaf);
      const fontSize = parseFloat(cs.fontSize) || 14;
      const parsedLh = parseFloat(cs.lineHeight);
      const lineHeight = Number.isFinite(parsedLh) && parsedLh > 0 ? parsedLh : fontSize * 1.45;
      let charWidth = fontSize * 0.6;
      try {
        const cv = document.createElement('canvas');
        const ctx = cv.getContext('2d');
        if (ctx) {
          ctx.font = `${cs.fontWeight || '400'} ${fontSize}px ${cs.fontFamily || 'monospace'}`;
          const measured = ctx.measureText('0000000000').width / 10;
          if (Number.isFinite(measured) && measured > 2) charWidth = measured;
        }
      } catch {}
      const row = Math.max(0, Math.floor((ev.clientY - rect.top) / lineHeight));
      const col = Math.max(0, Math.floor((ev.clientX - rect.left) / charWidth));

      let answer = null;
      if (!state.online) {
        answer = {
          sentence: 'Melange bridge is offline — provenance lookup requires an active recording from /api/melange/where-from.',
          snippet,
          offline: true,
        };
      } else {
        try {
          const qs = new URLSearchParams({
            store: state.recordingId || '',
            branch: state.branch || 'Original',
            step: String(state.currentStep || 1),
            row: String(row),
            col: String(col),
          });
          const res = await host.apiFetch(`/api/melange/where-from?${qs.toString()}`);
          const d = await res.json().catch(() => ({}));
          if (!res.ok || d.locked) {
            answer = {
              sentence: d.locked_reason || d.error || d.sentence || `Provenance lookup could not run (HTTP ${res.status}).`,
              snippet,
            };
          } else {
            answer = {
              sentence: d.sentence || d.explanation || 'The backend did not return a provenance link for this spot.',
              step: d.chunk ?? d.step ?? state.currentStep,
              offset: d.offset,
              attributed: d.attributed,
              snippet,
            };
          }
        } catch (err) {
          answer = {
            sentence: `Could not reach /api/melange/where-from (${err.message}).`,
            snippet,
          };
        }
      }

      state.lastProvenance = answer;
      setLensActive(false);

      host.openSplitCanvas({
        tab: 'provenance',
        title: 'Where it came from',
        subtitle: snippet ? `"${snippet.slice(0, 48)}${snippet.length > 48 ? '…' : ''}"` : 'Provenance inspection',
        provenance: answer,
        houseRules: state.houseRules,
      });
    }

    let scrubAbort = null;

    async function scrubTo(stepNum, syncSplit) {
      if (state.totalSteps === 0) return;
      const clamped = Math.max(1, Math.min(state.totalSteps, Number(stepNum) || 1));
      state.currentStep = clamped;
      render();
      host.emit('melange:step', { step: clamped, total: state.totalSteps, branch: state.branch });

      if (!state.online) return;
      if (scrubAbort) {
        try { scrubAbort.abort(); } catch {}
      }
      const ctrl = new AbortController();
      scrubAbort = ctrl;
      try {
        const qs = new URLSearchParams({
          store: state.recordingId || '',
          branch: state.branch || 'Original',
          step: String(clamped),
        });
        const res = await host.apiFetch(`/api/melange/step?${qs.toString()}`, { signal: ctrl.signal });
        if (ctrl.signal.aborted || scrubAbort !== ctrl) return;
        if (res.ok) {
          const d = await res.json().catch(() => ({}));
          if (ctrl.signal.aborted || scrubAbort !== ctrl) return;
          if (d.image_data_url) {
            if (syncSplit || host.isSplitOpen()) {
              host.openSplitCanvas({
                tab: 'screen',
                title: `Step ${clamped} of ${state.totalSteps} · ${state.branch}`,
                subtitle: 'Frame from video-only recording',
                kind: 'image',
                image: d.image_data_url,
                steps: state.steps,
                currentStep: clamped,
                notes: state.notes,
                houseRules: state.houseRules,
              });
            }
            return;
          }
          state.screenText = d.screen || d.text || d.locked_reason || '';
          if (syncSplit || host.isSplitOpen()) {
            host.openSplitCanvas({
              tab: 'screen',
              title: `Step ${clamped} of ${state.totalSteps} · ${state.branch}`,
              subtitle: 'Re-drawn from the recording',
              kind: 'melange-screen',
              screenText: state.screenText || '(Empty screen at this step)',
              steps: state.steps,
              currentStep: clamped,
              notes: state.notes,
              houseRules: state.houseRules,
            });
          }
        }
      } catch (err) {
        if (err?.name === 'AbortError') return;
      } finally {
        if (scrubAbort === ctrl) scrubAbort = null;
      }
    }

    function stopPlayback() {
      playing = false;
      if (playTimer) {
        clearInterval(playTimer);
        playTimer = null;
      }
      render();
    }

    function togglePlay() {
      if (playing) {
        stopPlayback();
        return;
      }
      if (state.totalSteps === 0) return;
      if (state.currentStep >= state.totalSteps) state.currentStep = 1;
      playing = true;
      render();
      const intervalMs = Math.max(160, Math.round(700 / SPEEDS[speedIdx]));
      playTimer = setInterval(() => {
        if (state.currentStep >= state.totalSteps) {
          stopPlayback();
          return;
        }
        scrubTo(state.currentStep + 1, false);
      }, intervalMs);
    }

    async function verifyRecording() {
      if (!state.online) {
        host.showToast('Melange bridge is offline — start Melange to verify a recording.', 'warn');
        return;
      }
      try {
        const qs = new URLSearchParams({
          store: state.recordingId || '',
          branch: state.branch || 'Original',
        });
        const res = await host.apiFetch(`/api/melange/verify?${qs.toString()}`);
        const d = await res.json().catch(() => ({}));
        state.sealChecked = true;
        state.sealValid = res.ok && d.ok !== false && d.valid !== false && d.seal !== false;
        render();
        host.showToast(
          state.sealValid
            ? 'Recording checked ✓ — complete and untampered.'
            : 'This recording does not check out. A step is missing or was changed after the fact.',
          state.sealValid ? 'ok' : 'err'
        );
      } catch {
        host.showToast('Could not reach /api/melange/verify.', 'warn');
      }
    }

    async function loadRecording(recordingId, preferredBranch) {
      try {
        const recParam = recordingId || host.getSessionId() || '';
        const listQs = new URLSearchParams();
        if (recParam) listQs.set('store', recParam);
        if (preferredBranch) listQs.set('branch', preferredBranch);
        const listUrl = listQs.toString()
          ? `/api/melange/recordings?${listQs.toString()}`
          : '/api/melange/recordings';
        const listRes = await host.apiFetch(listUrl);
        if (!listRes.ok) throw new Error(`HTTP ${listRes.status}`);
        const listData = await listRes.json();
        if (listData && listData.online === false) throw new Error('Melange offline');
        const recordings = Array.isArray(listData) ? listData : (listData.recordings || []);
        const detail = listData && typeof listData === 'object' ? listData.detail : null;

        state.online = true;
        const chosen = recordings.find((r) => r.id === recParam || r.session_id === recParam) || recordings[0];
        if (!chosen) {
          state.recordingId = recParam || null;
          state.fidelity = 'native';
          state.totalSteps = 0;
          state.currentStep = 0;
          state.versions = [{ name: 'Original', fidelity: 'native', steps: 0, fork: null }];
          state.steps = [];
          state.notes = [];
          state.houseRules = [];
          render();
          return;
        }

        state.recordingId = chosen.id || chosen.name;
        state.recordingTitle = chosen.title || chosen.name || 'Recording';
        const rawVersions = Array.isArray(chosen.versions) && chosen.versions.length
          ? chosen.versions
          : (Array.isArray(chosen.branches) && chosen.branches.length
            ? chosen.branches
            : [{ name: chosen.branch || 'Original', fidelity: chosen.fidelity || 'native', steps: chosen.steps || 0, fork: null }]);
        state.versions = rawVersions;

        const targetBranch = preferredBranch || state.branch;
        const ver = state.versions.find((v) => v.name === targetBranch) || state.versions[0];
        state.branch = ver.name || 'Original';
        state.fidelity = String(ver.fidelity || detail?.fidelity || chosen.fidelity || 'native').toLowerCase();
        state.totalSteps = Number(ver.steps ?? detail?.steps ?? chosen.steps ?? 0);
        state.splitStep = Number(ver.fork?.checkpoint || detail?.fork?.checkpoint || 0);
        state.currentStep = state.totalSteps > 0
          ? Math.min(state.totalSteps, Math.max(1, state.currentStep || state.totalSteps))
          : 0;
        state.isLive = Boolean(chosen.live || detail?.live);
        state.sealValid = chosen.seal_valid !== false && detail?.seal !== false;
        state.canClamp = false;
        state.notes = Array.isArray(detail?.notes) ? detail.notes : (Array.isArray(chosen.notes) ? chosen.notes : []);
        state.steps = Array.isArray(detail?.steps_list) ? detail.steps_list : (Array.isArray(chosen.steps_list) ? chosen.steps_list : []);

        // Fetch house rules best-effort
        try {
          const hrQs = new URLSearchParams({
            store: state.recordingId || '',
            branch: state.branch || 'Original',
          });
          const hrRes = await host.apiFetch(`/api/melange/house-rules?${hrQs.toString()}`);
          if (hrRes.ok) {
            const hrd = await hrRes.json();
            state.houseRules = Array.isArray(hrd)
              ? hrd
              : (Array.isArray(hrd.house_rules) ? hrd.house_rules : (hrd.rules || []));
          }
        } catch {}
      } catch {
        state.online = false;
        state.fidelity = 'offline';
        state.totalSteps = 0;
        state.currentStep = 0;
        state.versions = [{ name: 'Original', fidelity: 'offline', steps: 0, fork: null }];
        state.isLive = false;
        state.canClamp = false;
      }
      render();
    }

    function open(force) {
      const next = force != null ? Boolean(force) : !isOpen;
      if (isOpen === next) return;
      isOpen = next;
      if (!isOpen) {
        stopPlayback();
        closePopover();
        if (lensActive) setLensActive(false);
      } else {
        loadRecording(host.getSessionId());
      }
      render();
    }

    function getStepsForOmnibox() {
      if (state.steps.length) {
        return state.steps.map((s, idx) => ({
          step: s.index ?? idx + 1,
          label: s.label || s.summary || `Step ${idx + 1}`,
          branch: state.branch,
        }));
      }
      const rows = Array.from(document.querySelectorAll('#chat .msg-row'));
      return rows.map((row, idx) => {
        const who = row.classList.contains('user') ? 'You' : 'Assistant';
        const txt = (row.querySelector('.bubble')?.textContent || '').trim().replace(/\s+/g, ' ').slice(0, 72);
        return {
          step: idx + 1,
          label: `${who}: ${txt || '(empty)'}`,
          branch: 'Chat',
          domRow: row,
        };
      });
    }

    function init(studioHost) {
      host = studioHost;

      $('#melange-toggle-btn')?.addEventListener('click', () => open());
      $('#mel-prev')?.addEventListener('click', () => {
        stopPlayback();
        scrubTo(state.currentStep - 1, true);
      });
      $('#mel-next')?.addEventListener('click', () => {
        stopPlayback();
        scrubTo(state.currentStep + 1, true);
      });
      $('#mel-play')?.addEventListener('click', togglePlay);
      $('#mel-speed')?.addEventListener('click', () => {
        speedIdx = (speedIdx + 1) % SPEEDS.length;
        if (playing) {
          stopPlayback();
          togglePlay();
        } else {
          render();
        }
      });

      $('#mel-scrubber')?.addEventListener('input', (e) => {
        stopPlayback();
        scrubTo(Number(e.target.value), true);
      });

      $('#mel-version-select')?.addEventListener('change', (e) => {
        stopPlayback();
        const nextBranch = e.target.value;
        const ver = state.versions.find((v) => v.name === nextBranch);
        state.branch = nextBranch;
        if (ver) {
          state.totalSteps = Number(ver.steps || state.totalSteps);
          state.splitStep = Number(ver.fork?.checkpoint || 0);
          state.fidelity = String(ver.fidelity || state.fidelity).toLowerCase();
          state.currentStep = Math.min(state.currentStep || 1, Math.max(1, state.totalSteps));
        }
        render();
        scrubTo(state.currentStep, false);
      });

      $('#mel-seal-btn')?.addEventListener('click', verifyRecording);
      $('#mel-try-diff')?.addEventListener('click', openTryDifferently);
      $('#mel-change-step')?.addEventListener('click', openChangeStep);
      $('#mel-note-btn')?.addEventListener('click', openNotePopover);
      $('#mel-where-btn')?.addEventListener('click', () => setLensActive(!lensActive));
      $('#mel-rules-btn')?.addEventListener('click', openHouseRulesPopover);
      $('#mel-close-btn')?.addEventListener('click', () => open(false));

      document.addEventListener('click', handleProvenanceClick, true);

      document.addEventListener('keydown', (e) => {
        if (e.key === 'Escape') {
          const higherModal = Boolean(document.querySelector(
            '.nocturne-modal-backdrop.open, .nocturne-modal-backdrop:not(.hidden), '
            + '#omnibox-backdrop.open, #omnibox-backdrop:not(.hidden), '
            + '#jobs-modal.open, #jobs-modal:not(.hidden), '
            + '#subagents-modal.open, #subagents-modal:not(.hidden), '
            + '#modesty-lightbox.open'
          ));
          if (higherModal) return;
          if (lensActive) {
            e.preventDefault();
            e.stopPropagation();
            e.stopImmediatePropagation();
            setLensActive(false);
            return;
          }
          if (activePopover) {
            e.preventDefault();
            e.stopPropagation();
            e.stopImmediatePropagation();
            closePopover();
            return;
          }
        }
      }, true);

      document.addEventListener('keydown', (e) => {
        if (!isOpen) return;
        const modalOpen = Boolean(document.querySelector(
          '.nocturne-modal-backdrop.open, .nocturne-modal-backdrop:not(.hidden), '
          + '#omnibox-backdrop.open, #omnibox-backdrop:not(.hidden), '
          + '#jobs-modal.open, #jobs-modal:not(.hidden), '
          + '#subagents-modal.open, #subagents-modal:not(.hidden), '
          + '#modesty-lightbox.open'
        ));
        if (modalOpen) return;
        const activeEl = document.activeElement;
        const tag = (activeEl?.tagName || '').toLowerCase();
        if (
          tag === 'input' || tag === 'textarea' || tag === 'select'
          || tag === 'button' || tag === 'a'
          || activeEl?.isContentEditable
        ) {
          return;
        }
        if (e.ctrlKey || e.metaKey || e.altKey) return;

        if (e.code === 'Space') {
          e.preventDefault();
          togglePlay();
        } else if (e.key === 'ArrowLeft') {
          e.preventDefault();
          stopPlayback();
          scrubTo(state.currentStep - (e.shiftKey ? 10 : 1), true);
        } else if (e.key === 'ArrowRight') {
          e.preventDefault();
          stopPlayback();
          scrubTo(state.currentStep + (e.shiftKey ? 10 : 1), true);
        } else if (e.key.toLowerCase() === 'i') {
          e.preventDefault();
          openTryDifferently();
        } else if (e.key.toLowerCase() === 'n') {
          e.preventDefault();
          openNotePopover();
        } else if (e.key.toLowerCase() === 'w') {
          e.preventDefault();
          setLensActive(!lensActive);
        } else if (e.key.toLowerCase() === 'g') {
          e.preventDefault();
          openHouseRulesPopover();
        }
      });

      host.on('session:changed', (sessId) => {
        if (isOpen) loadRecording(sessId);
      });
      host.on('turn:completed', () => {
        if (isOpen) loadRecording(host.getSessionId());
      });
    }

    return {
      init,
      open,
      toggle: () => open(!isOpen),
      isOpen: () => isOpen,
      isPopoverOpen: () => Boolean(activePopover),
      closePopover,
      scrubTo,
      loadRecording,
      getStepsForOmnibox,
    };
  }

  window.StudioModules.MelangeRibbon = createMelangeRibbon();
})();
