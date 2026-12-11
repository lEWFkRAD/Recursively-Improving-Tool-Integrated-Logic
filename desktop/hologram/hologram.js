'use strict';
(() => {
  const H = window.ObsidianMouseHologram;
  const bridge = window.modestyHologram;
  const stage = document.getElementById('stage');
  const canvas = document.getElementById('desktop-hologram-canvas');
  const chipLabel = document.getElementById('chip-label');

  let apiBase = 'http://127.0.0.1:8790';
  let apiToken = '';
  let prefs = { demoMode: 'auto' };
  let lastLiveMode = 'idle';
  let lastLabel = 'READY';
  let chipTimer = null;
  let pollTimer = null;
  let pollFailures = 0;

  const mount = H ? H.mount(canvas, { compact: false, size: 196, interactive: true }) : null;

  function flashChip(ms = 2400) {
    document.body.classList.add('show-chip');
    if (chipTimer) clearTimeout(chipTimer);
    chipTimer = setTimeout(() => document.body.classList.remove('show-chip'), ms);
  }

  function applyActivity(mode, label, celebrateOnDone = false) {
    const resolved = (prefs.demoMode && prefs.demoMode !== 'auto') ? prefs.demoMode : mode;
    const prevWasBusy = (lastLiveMode === 'coding' || lastLiveMode === 'working' || lastLiveMode === 'thinking' || lastLiveMode === 'writing');
    const isNowActive = (resolved === 'coding' || resolved === 'working' || resolved === 'thinking' || resolved === 'writing' || resolved === 'alert');

    document.body.dataset.workMode = resolved;
    document.body.dataset.sysState = resolved === 'idle' ? 'idle' : (resolved === 'alert' ? 'alert' : 'busy');
    document.body.classList.toggle('active-work', isNowActive);

    const text = (prefs.demoMode && prefs.demoMode !== 'auto')
      ? `${resolved.toUpperCase()} · DEMO`
      : (label || resolved.toUpperCase());

    if (chipLabel) chipLabel.textContent = text;

    if (celebrateOnDone && prevWasBusy && resolved === 'idle' && mount) {
      mount.triggerPulse(1.15);
      flashChip(2200);
    }

    if (resolved !== lastLiveMode || text !== lastLabel) {
      lastLiveMode = resolved;
      lastLabel = text;
      if (isNowActive) flashChip(3200);
      bridge?.reportActivity?.(resolved, text).catch(() => {});
    }
  }

  function apiHeaders() {
    const h = {};
    if (apiToken) h.Authorization = `Bearer ${apiToken}`;
    return h;
  }

  async function pollGateway() {
    if (prefs.demoMode && prefs.demoMode !== 'auto') {
      applyActivity(prefs.demoMode, `${prefs.demoMode.toUpperCase()} · DEMO`, false);
      schedulePoll(2400);
      return;
    }

    try {
      const headers = apiHeaders();
      const [statusRes, jobsRes, sessRes] = await Promise.all([
        fetch(`${apiBase}/api/status`, { headers }).catch(() => null),
        fetch(`${apiBase}/api/jobs`, { headers }).catch(() => null),
        fetch(`${apiBase}/api/sessions`, { headers }).catch(() => null),
      ]);

      if (!statusRes || !statusRes.ok) throw new Error('gateway offline');
      pollFailures = 0;

      const status = await statusRes.json().catch(() => ({}));
      const jobsData = jobsRes && jobsRes.ok ? await jobsRes.json().catch(() => ({})) : {};
      const sessData = sessRes && sessRes.ok ? await sessRes.json().catch(() => ({})) : {};

      const pendingApprovals = Number(status.pending_approvals || 0);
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
      } else if (activeTool) {
        applyActivity('coding', `CODING · ${activeTool.toUpperCase().slice(0, 14)}`, false);
      } else if (activeJobs > 0) {
        applyActivity('coding', `WORKING · ${activeJobs} JOB${activeJobs === 1 ? '' : 'S'}`, false);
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

  // Smooth OS-level drag to move the transparent window anywhere on desktop
  let dragging = false;
  let moved = false;
  let lastScreenX = 0;
  let lastScreenY = 0;

  stage.addEventListener('pointerdown', (e) => {
    if (e.button === 2) return;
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
    bridge?.moveBy?.(dx, dy);
  });

  const endDrag = () => {
    if (!dragging) return;
    dragging = false;
    bridge?.setDragging?.(false);
    if (!moved && mount) {
      mount.triggerPulse(1.0);
      flashChip(2400);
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
    bridge.getConfig().then((cfg) => {
      if (cfg?.apiBase) apiBase = String(cfg.apiBase).replace(/\/+$/, '');
      if (cfg?.apiToken) apiToken = String(cfg.apiToken);
      if (cfg?.prefs) prefs = cfg.prefs;
      pollGateway();
    }).catch(() => pollGateway());
  } else {
    pollGateway();
  }
})();
