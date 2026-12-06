'use strict';
/* ── M-01 Physical Hardware Control Strip (Rack & Nocturne) ────────────────
   Event-driven, zero-polling bridge wiring the right-hand M-01 hardware
   fascia (#m01-rail) directly to Modesty Desktop's real controls:
     · PRIV GATEWAY slotted slide switch  <-> #auto-exec-btn
     · Knurled Rotary Encoder dial        <-> #composer-think-seg .think-opt
     · Twin Cyan-Mint LEDs                <-> #conn-dot.online & #send.streaming
     · Deep-Dish Crimson EXECUTE actuator <-> #send
   ──────────────────────────────────────────────────────────────────────── */
(() => {
  const LEVELS = ['off', 'low', 'medium', 'high', 'max'];
  const LABELS = { off: 'OFF', low: 'LOW', medium: 'MED', high: 'HIGH', max: 'MAX' };
  const ANGLES = { off: -120, low: -60, medium: 0, high: 60, max: 120 };

  const $ = (sel) => document.querySelector(sel);

  function init() {
    const rail = $('#m01-rail');
    if (!rail) return;

    const privBtn = $('#m01-priv-toggle');
    const dialBtn = $('#m01-effort-dial');
    const knobEl = $('#m01-effort-knob');
    const readoutEl = $('#m01-effort-readout');
    const eyeOnline = $('#m01-eye-online');
    const eyeStream = $('#m01-eye-stream');
    const execBtn = $('#m01-execute-btn');
    const execLed = $('#m01-exec-led');

    const autoBtn = $('#auto-exec-btn');
    const sendBtn = $('#send');
    const connDot = $('#conn-dot');
    const thinkSeg = $('#composer-think-seg');

    function currentEffort() {
      const active = thinkSeg?.querySelector('.think-opt.active');
      const v = active?.dataset?.think || 'high';
      return LEVELS.includes(v) ? v : 'high';
    }

    function syncAuto() {
      const isOn = Boolean(autoBtn?.classList.contains('on'));
      privBtn?.classList.toggle('is-on', isOn);
      privBtn?.setAttribute('aria-checked', isOn ? 'true' : 'false');
    }

    function syncEffort() {
      const lvl = currentEffort();
      const deg = ANGLES[lvl] ?? 60;
      if (knobEl) knobEl.style.setProperty('--m01-dial-angle', `${deg}deg`);
      if (readoutEl) readoutEl.textContent = LABELS[lvl] || 'HIGH';
    }

    function syncStatus() {
      const online = Boolean(connDot?.classList.contains('online'));
      const streaming = Boolean(sendBtn?.classList.contains('streaming'));
      eyeOnline?.classList.toggle('lit', online);
      eyeStream?.classList.toggle('lit', streaming);
      execBtn?.classList.toggle('is-streaming', streaming);
      execLed?.classList.toggle('lit', online || streaming);
      execLed?.classList.toggle('hot', streaming);
    }

    function stepEffort(delta) {
      const cur = currentEffort();
      const idx = LEVELS.indexOf(cur);
      const nextIdx = (idx + delta + LEVELS.length) % LEVELS.length;
      const next = LEVELS[nextIdx];
      const target = thinkSeg?.querySelector(`.think-opt[data-think="${next}"]`);
      if (target) target.click();
      syncEffort();
    }

    privBtn?.addEventListener('click', () => {
      autoBtn?.click();
      setTimeout(syncAuto, 40);
    });

    dialBtn?.addEventListener('click', (e) => {
      stepEffort(e.shiftKey ? -1 : 1);
    });
    let dialWheelTs = 0;
    dialBtn?.addEventListener('wheel', (e) => {
      e.preventDefault();
      e.stopPropagation();
      const now = performance.now();
      if (now - dialWheelTs < 120) return;
      dialWheelTs = now;
      stepEffort(e.deltaY > 0 ? -1 : 1);
    }, { passive: false });

    execBtn?.addEventListener('click', () => {
      const focusedPane = document.activeElement?.closest?.('.split-chat-pane');
      const splitBtn = focusedPane?.querySelector?.('.split-send-btn');
      if (splitBtn) {
        splitBtn.click();
      } else {
        sendBtn?.click();
      }
    });

    if (autoBtn) {
      new MutationObserver(syncAuto).observe(autoBtn, { attributes: true, attributeFilter: ['class'] });
    }
    if (connDot) {
      new MutationObserver(syncStatus).observe(connDot, { attributes: true, attributeFilter: ['class'] });
    }
    if (sendBtn) {
      new MutationObserver(syncStatus).observe(sendBtn, { attributes: true, attributeFilter: ['class'] });
    }
    if (thinkSeg) {
      new MutationObserver(syncEffort).observe(thinkSeg, { attributes: true, subtree: true, attributeFilter: ['class'] });
    }

    syncAuto();
    syncEffort();
    syncStatus();
  }

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', init, { once: true });
  } else {
    init();
  }
})();
