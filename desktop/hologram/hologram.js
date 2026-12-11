'use strict';
(() => {
  const H = window.ObsidianMouseHologram;
  const bridge = window.modestyHologram;
  const stage = document.getElementById('stage');
  const canvas = document.getElementById('desktop-hologram-canvas');
  const chipLabel = document.getElementById('chip-label');

  let apiBase = 'http://127.0.0.1:8790';
  let apiToken = '';
  let prefs = { demoMode: 'auto', quirks: true };
  let lastLiveMode = 'idle';
  let lastLabel = 'READY';
  let chipTimer = null;
  let pollTimer = null;
  let pollFailures = 0;
  let pollTick = 0;

  const mount = H ? H.mount(canvas, { compact: false, size: 196, interactive: true }) : null;
  if (H && mount && H.attachPetInteraction) {
    H.attachPetInteraction(stage, mount);
  }

  function flashChip(ms = 2600) {
    document.body.classList.add('show-chip');
    if (chipTimer) clearTimeout(chipTimer);
    chipTimer = setTimeout(() => document.body.classList.remove('show-chip'), ms);
  }

  function applyActivity(mode, label, celebrateOnDone = false) {
    const resolved = (prefs.demoMode && prefs.demoMode !== 'auto') ? prefs.demoMode : mode;
    const prevWasBusy = (lastLiveMode !== 'idle' && lastLiveMode !== 'alert' && lastLiveMode !== 'error');
    const isNowActive = (resolved !== 'idle');

    document.body.dataset.workMode = resolved;
    document.body.dataset.sysState = resolved === 'idle' ? 'idle' : (resolved === 'alert' || resolved === 'error' ? 'alert' : 'busy');
    document.body.classList.toggle('active-work', isNowActive);

    const brainLbl = mount?.getActivityLabel?.() || '';
    const text = (prefs.demoMode && prefs.demoMode !== 'auto')
      ? `${resolved.toUpperCase()} · DEMO`
      : (brainLbl || label || resolved.toUpperCase());

    if (chipLabel) chipLabel.textContent = text;

    if (celebrateOnDone && prevWasBusy && resolved === 'idle' && mount) {
      mount.triggerEmote?.('celebrate');
      mount.triggerPulse(1.15);
      flashChip(2800);
    }

    if (resolved !== lastLiveMode || text !== lastLabel) {
      lastLiveMode = resolved;
      lastLabel = text;
      if (isNowActive || brainLbl) flashChip(3200);
      bridge?.reportActivity?.(resolved, text).catch(() => {});
    }
  }

  function apiHeaders() {
    const h = {};
    if (apiToken) h.Authorization = `Bearer ${apiToken}`;
    return h;
  }

  // Periodically sync active toy/quirk/pet status into the chip even while idle
  setInterval(() => {
    if (!mount || !chipLabel) return;
    const lbl = mount.getActivityLabel?.() || '';
    if (lbl && lbl !== lastLabel) {
      lastLabel = lbl;
      chipLabel.textContent = lbl;
      flashChip(2400);
      bridge?.reportActivity?.(lastLiveMode, lbl).catch(() => {});
    }
  }, 450);

  async function pollGateway() {
    if (prefs.demoMode && prefs.demoMode !== 'auto') {
      applyActivity(prefs.demoMode, `${prefs.demoMode.toUpperCase()} · DEMO`, false);
      schedulePoll(2400);
      return;
    }

    try {
      const headers = apiHeaders();
      const reqs = [
        fetch(`${apiBase}/api/status`, { headers }).catch(() => null),
        fetch(`${apiBase}/api/jobs`, { headers }).catch(() => null),
        fetch(`${apiBase}/api/sessions`, { headers }).catch(() => null),
      ];
      // Poll live hardware proprioception (/api/senses) every ~3rd cycle
      if (pollTick % 3 === 0) {
        reqs.push(fetch(`${apiBase}/api/senses`, { headers }).catch(() => null));
      }
      pollTick += 1;

      const [statusRes, jobsRes, sessRes, sensesRes] = await Promise.all(reqs);
      if (!statusRes || !statusRes.ok) throw new Error('gateway offline');
      pollFailures = 0;

      const status = await statusRes.json().catch(() => ({}));
      const jobsData = jobsRes && jobsRes.ok ? await jobsRes.json().catch(() => ({})) : {};
      const sessData = sessRes && sessRes.ok ? await sessRes.json().catch(() => ({})) : {};
      const sensesData = sensesRes && sensesRes.ok ? await sensesRes.json().catch(() => null) : null;

      const pendingApprovals = Number(status.pending_approvals || 0);
      const activeSubagents = Number(status.active_subagents || 0);

      if (sensesData && sensesData.snapshot && sensesData.snapshot.hardware) {
        const hw = sensesData.snapshot.hardware;
        const gpu0 = Array.isArray(hw.gpus) && hw.gpus[0] ? hw.gpus[0] : null;
        H?.setEnvironment?.({
          gpuTempC: gpu0 && Number.isFinite(gpu0.temp_c) ? gpu0.temp_c : null,
          gpuUtil: gpu0 && Number.isFinite(gpu0.util_pct) ? gpu0.util_pct : 0,
          cpuLoad: hw.load && Number.isFinite(hw.load.one) ? hw.load.one : 0,
          memPct: hw.memory && Number.isFinite(hw.memory.used_pct) ? hw.memory.used_pct : 0,
          subagents: activeSubagents,
        });
      } else {
        H?.setEnvironment?.({ subagents: activeSubagents });
      }

      let activeJobs = 0;
      if (jobsData && jobsData.summary) {
        activeJobs = Number(jobsData.summary.running || 0) + Number(jobsData.summary.pending || 0);
      } else if (Array.isArray(jobsData.jobs)) {
        activeJobs = jobsData.jobs.filter((j) =>
          ['running', 'pending', 'awaiting_handoff', 'awaiting_verification'].includes(String(j.status || '').toLowerCase())
        ).length;
      }

      const sessions = Array.isArray(sessData.sessions) ? sessData.sessions : (Array.isArray(sessData) ? sessData : []);
      const activeSess = sessions.find((s) =>
        Boolean(s.running || s.is_running || s.active_turn || s.status === 'running' || s.status === 'streaming')
      );
      const activeTool = String(
        status.active_tool || activeSess?.active_tool || activeSess?.current_tool || ''
      ).trim();

      if (pendingApprovals > 0) {
        applyActivity('alert', `APPROVAL (${pendingApprovals})`, false);
      } else if (activeSubagents > 0) {
        applyActivity('swarm', `SWARM · ${activeSubagents} AGENTS`, false);
      } else if (activeTool) {
        const classified = H?.classifyToolMode ? H.classifyToolMode(activeTool) : 'coding';
        H?.setEnvironment?.({ activeTool });
        applyActivity(classified, `${classified.toUpperCase()} · ${activeTool.toUpperCase().slice(0, 14)}`, false);
      } else if (activeJobs > 0) {
        applyActivity('building', `WORKING · ${activeJobs} JOB${activeJobs === 1 ? '' : 'S'}`, false);
      } else if (activeSess || status.busy || status.active_turns > 0) {
        applyActivity('coding', 'CODING & THINKING', false);
      } else {
        applyActivity('idle', 'READY', true);
      }

      schedulePoll(1800);
    } catch {
      pollFailures = Math.min(pollFailures + 1, 6);
      applyActivity('idle', 'STANDALONE', false);
      schedulePoll(Math.min(12000, 2200 * pollFailures));
    }
  }

  function schedulePoll(ms) {
    if (pollTimer) clearTimeout(pollTimer);
    pollTimer = setTimeout(pollGateway, ms);
  }

  // Smooth OS-level drag with dangle velocity physics + click/combo/toy reactions
  let dragging = false;
  let moved = false;
  let lastScreenX = 0;
  let lastScreenY = 0;

  stage.addEventListener('pointerdown', (e) => {
    if (e.button === 2) return;
    if (e.button === 1) {
      // Middle-click: surprise 3D toy!
      mount?.onUserClick?.(true);
      flashChip(2600);
      return;
    }
    dragging = true;
    moved = false;
    lastScreenX = e.screenX;
    lastScreenY = e.screenY;
    bridge?.setDragging?.(true);
    try { stage.setPointerCapture(e.pointerId); } catch {}
  });

  stage.addEventListener('pointermove', (e) => {
    if (!dragging) return;
    const dx = e.screenX - lastScreenX;
    const dy = e.screenY - lastScreenY;
    if (Math.hypot(dx, dy) > 2) moved = true;
    if (!moved) return;
    lastScreenX = e.screenX;
    lastScreenY = e.screenY;
    mount?.setDragState?.(true, dx, dy);
    bridge?.moveBy?.(dx, dy);
  });

  const endDrag = (e) => {
    if (!dragging) return;
    dragging = false;
    mount?.setDragState?.(false, 0, 0);
    bridge?.setDragging?.(false);
    if (!moved && mount) {
      mount.onUserClick?.(Boolean(e && e.shiftKey));
      flashChip(2600);
    }
  };
  stage.addEventListener('pointerup', endDrag);
  stage.addEventListener('pointercancel', endDrag);

  stage.addEventListener('dblclick', () => {
    bridge?.openModesty?.();
  });

  stage.addEventListener('contextmenu', (e) => {
    e.preventDefault();
    bridge?.showMenu?.();
  });

  if (bridge) {
    bridge.onCursorLook(({ lx, ly }) => {
      H?.setExternalLook?.(lx, ly);
    });
    bridge.onPrefsChanged((next) => {
      prefs = next || prefs;
      H?.setEnvironment?.({ quirksEnabled: prefs.quirks !== false });
      if (prefs.demoMode && prefs.demoMode !== 'auto') {
        applyActivity(prefs.demoMode, `${prefs.demoMode.toUpperCase()} · DEMO`, false);
      } else {
        pollGateway();
      }
    });
    bridge.onPulse((s) => {
      mount?.triggerPulse?.(Number(s) || 1.0);
      flashChip(2200);
    });
    bridge.onToy?.((toyId) => {
      mount?.playToy?.(toyId);
      flashChip(3000);
    });
    bridge.onEmote?.((emoteId) => {
      mount?.triggerEmote?.(emoteId);
      flashChip(2800);
    });
    bridge.getConfig().then((cfg) => {
      if (cfg?.apiBase) apiBase = String(cfg.apiBase).replace(/\/+$/, '');
      if (cfg?.apiToken) apiToken = String(cfg.apiToken);
      if (cfg?.prefs) {
        prefs = cfg.prefs;
        H?.setEnvironment?.({ quirksEnabled: prefs.quirks !== false });
      }
      pollGateway();
    }).catch(() => pollGateway());
  } else {
    pollGateway();
  }
})();
