'use strict';
/* ── Glassen elastic-glass composer deck (2026-12-05) ────────────────────
   Real glassen optical lens (npm glassen@0.1.0, bundled into
   renderer/glassen-bundle.js with its WASM core inlined as bytes — the
   renderer is sandboxed under file://, so no .wasm fetch and no preload
   bridge) mounted exclusively on the composer deck (#composer-card inside
   .composer-dock).

   Performance & resource hygiene:
     · Single tightly cropped WebGL2 surface (.composer-dock) with a single
       cached Canvas2D source (zero backdrop copies, zero scene blits,
       single draw call, sampling: 'nearest').
     · Adaptive 256px SDF shape (4x less RAM & WASM build time vs 512px)
       with locked 1.0x scale (BREATH_DAMP = 0.0) inside a machined bezel.
     · Adaptive idle RAF pacer: full 60 FPS during pointer/scroll/keyboard/
       resize/theme interaction, parking cleanly to 0 FPS (0% WebGL CPU)
       once settled so SwiftShader never burns idle CPU cores.
     · Explicit WEBGL_lose_context + canvas zeroing on teardown.

   Off switch: Settings → "Elastic glass (Glassen)" (desktop pref
   `glassenUi`, via main/preload) or MODESTY_GLASS=0 in the environment.
   Default on. Any init failure leaves the stock CSS look untouched.
   ──────────────────────────────────────────────────────────────────────── */
(() => {
  const LIGHT_THEMES = new Set(['daylight', 'nocturne-paper', 'glassos-light', 'instrument']);
  // Lock custom-shape scale to 1.0 (0% idle resize) so the glass sits flush
  // inside its machined metal bezel while keeping live specular glint and
  // interactive drag-stretch intact.
  const BREATH_DAMP = 0.0;
  const GLASS_STRIDE = 56;
  const GLASS_CANVAS = 1086;
  const MAX_SHAPE_CACHE = 8;

  let G = null;
  let enabled = false;
  let live = false;
  let sessionSeq = 0;
  let softwareGL = false;
  let mounts = [];
  let tracked = new Map(); // el -> rec
  let surfaces = [];
  let surfaceCanvases = new Map(); // surface -> canvas
  let chromeEls = [];
  let shapeObjs = new Set();
  let shapeCache = new Map(); // key -> { promise, shape, lastUsed }
  let observers = [];
  let listeners = [];
  let themeTimer = null;
  let paletteCache = { theme: null, value: null };

  /* ── adaptive idle RAF pacer (60 FPS interactive, 0% idle WebGL CPU) ── */
  const glassenDrawFns = new WeakSet();
  let rafPatched = false;
  let origRaf = null;
  let origCancelRaf = null;
  let capturingDrawFn = false;
  let activeUntil = 0;
  let isPointerDown = false;
  let lastMoveBump = 0;
  let syntheticSeq = -1;
  const parkedDraws = new Map(); // syntheticId -> { cb, realId }

  const $ = (sel, root) => (root || document).querySelector(sel);
  const $$ = (sel, root) => Array.from((root || document).querySelectorAll(sel));
  const currentTheme = () => document.body.getAttribute('data-theme') || 'rack';
  const isDarkTheme = () => !LIGHT_THEMES.has(currentTheme());

  function idleSettleMs() {
    return softwareGL ? 900 : 2000;
  }

  function flushParkedDraws() {
    if (!parkedDraws.size || !origRaf) return;
    for (const [sid, entry] of parkedDraws) {
      if (entry.realId) continue;
      const cb = entry.cb;
      entry.realId = origRaf((ts) => {
        parkedDraws.delete(sid);
        cb(ts);
      });
    }
  }

  function bumpActivity(durationMs) {
    const now = performance.now();
    const span = durationMs || idleSettleMs();
    if (now + span > activeUntil) activeUntil = now + span;
    if (parkedDraws.size) flushParkedDraws();
  }

  function installRafPacer() {
    if (rafPatched) return;
    origRaf = window.requestAnimationFrame.bind(window);
    origCancelRaf = window.cancelAnimationFrame.bind(window);
    window.requestAnimationFrame = function pacedRaf(cb) {
      if (capturingDrawFn) glassenDrawFns.add(cb);
      if (glassenDrawFns.has(cb)) {
        const now = performance.now();
        if (!isPointerDown && now > activeUntil) {
          const sid = syntheticSeq--;
          parkedDraws.set(sid, { cb, realId: 0 });
          return sid;
        }
      }
      return origRaf(cb);
    };
    window.cancelAnimationFrame = function pacedCancelRaf(id) {
      if (id < 0 && parkedDraws.has(id)) {
        const entry = parkedDraws.get(id);
        parkedDraws.delete(id);
        if (entry.realId) origCancelRaf(entry.realId);
        return;
      }
      return origCancelRaf(id);
    };
    rafPatched = true;
    activeUntil = performance.now() + idleSettleMs() + 500;

    const onDown = () => { isPointerDown = true; bumpActivity(); };
    const onUp = () => { isPointerDown = false; bumpActivity(); };
    const onMove = () => {
      const now = performance.now();
      if (now - lastMoveBump < 80) return;
      lastMoveBump = now;
      bumpActivity();
    };
    const onAct = () => bumpActivity();
    const onVis = () => { if (!document.hidden) bumpActivity(); };

    window.addEventListener('pointerdown', onDown, { passive: true, capture: true });
    window.addEventListener('pointerup', onUp, { passive: true, capture: true });
    window.addEventListener('pointercancel', onUp, { passive: true, capture: true });
    window.addEventListener('pointermove', onMove, { passive: true, capture: true });
    window.addEventListener('wheel', onAct, { passive: true, capture: true });
    window.addEventListener('keydown', onAct, { passive: true, capture: true });
    window.addEventListener('resize', onAct, { passive: true });
    window.addEventListener('focus', onAct, { passive: true });
    document.addEventListener('visibilitychange', onVis);

    listeners.push(() => {
      window.removeEventListener('pointerdown', onDown, { capture: true });
      window.removeEventListener('pointerup', onUp, { capture: true });
      window.removeEventListener('pointercancel', onUp, { capture: true });
      window.removeEventListener('pointermove', onMove, { capture: true });
      window.removeEventListener('wheel', onAct, { capture: true });
      window.removeEventListener('keydown', onAct, { capture: true });
      window.removeEventListener('resize', onAct);
      window.removeEventListener('focus', onAct);
      document.removeEventListener('visibilitychange', onVis);
    });
  }

  function uninstallRafPacer() {
    if (!rafPatched) return;
    for (const entry of parkedDraws.values()) {
      if (entry.realId && origCancelRaf) origCancelRaf(entry.realId);
    }
    parkedDraws.clear();
    if (origRaf) window.requestAnimationFrame = origRaf;
    if (origCancelRaf) window.cancelAnimationFrame = origCancelRaf;
    origRaf = null;
    origCancelRaf = null;
    rafPatched = false;
    isPointerDown = false;
    capturingDrawFn = false;
  }

  function disposeCanvasGL(canvas) {
    if (!canvas) return;
    try {
      const gl = canvas.getContext('webgl2');
      gl?.getExtension('WEBGL_lose_context')?.loseContext();
    } catch { /* ignore */ }
    canvas.width = 0;
    canvas.height = 0;
  }

  /* ── color & canvas helpers ──────────────────────────────────────── */
  function parseColor(str) {
    if (!str) return null;
    const s = str.trim();
    if (s.startsWith('#')) {
      const hex = s.slice(1);
      if (hex.length === 3) {
        return [
          parseInt(hex[0] + hex[0], 16),
          parseInt(hex[1] + hex[1], 16),
          parseInt(hex[2] + hex[2], 16),
        ];
      }
      if (hex.length >= 6) {
        return [
          parseInt(hex.slice(0, 2), 16),
          parseInt(hex.slice(2, 4), 16),
          parseInt(hex.slice(4, 6), 16),
        ];
      }
    }
    const m = s.match(/rgba?\(\s*([\d.]+)\s*,\s*([\d.]+)\s*,\s*([\d.]+)/);
    if (m) return [Number(m[1]), Number(m[2]), Number(m[3])];
    return null;
  }

  function rgba(rgb, alpha, fallback) {
    if (!rgb) return fallback;
    return `rgba(${Math.round(rgb[0])}, ${Math.round(rgb[1])}, ${Math.round(rgb[2])}, ${alpha})`;
  }

  function shiftRgb(rgb, delta) {
    if (!rgb) return null;
    return [
      Math.max(0, Math.min(255, rgb[0] + delta)),
      Math.max(0, Math.min(255, rgb[1] + delta)),
      Math.max(0, Math.min(255, rgb[2] + delta)),
    ];
  }

  function traceRoundRect(c, x, y, w, h, r) {
    const rad = Math.max(0, Math.min(r, w / 2, h / 2));
    c.beginPath();
    c.moveTo(x + rad, y);
    c.lineTo(x + w - rad, y);
    c.arcTo(x + w, y, x + w, y + rad, rad);
    c.lineTo(x + w, y + h - rad);
    c.arcTo(x + w, y + h, x + w - rad, y + h, rad);
    c.lineTo(x + rad, y + h);
    c.arcTo(x, y + h, x, y + h - rad, rad);
    c.lineTo(x, y + rad);
    c.arcTo(x, y, x + rad, y, rad);
    c.closePath();
  }

  function cssRadius(el, fallback) {
    const v = parseFloat(getComputedStyle(el).borderTopLeftRadius);
    return Number.isFinite(v) && v >= 0 ? v : fallback;
  }

  function readPalette() {
    const theme = currentTheme();
    if (paletteCache.theme === theme && paletteCache.value) return paletteCache.value;
    const style = getComputedStyle(document.body);
    const bgStr = style.getPropertyValue('--bg').trim() || '#1a1c1e';
    const elevStr = style.getPropertyValue('--bg-elevated').trim() || style.getPropertyValue('--bg-input').trim() || bgStr;
    const accentStr = style.getPropertyValue('--accent').trim() || '#f05428';
    const value = {
      bgStr,
      bg: parseColor(bgStr),
      elevated: parseColor(elevStr),
      accent: parseColor(accentStr),
    };
    paletteCache = { theme, value };
    return value;
  }

  /* ── cached optical source for the composer deck ─────────────────── */
  function createLensSource() {
    const dim = 256;
    const canvas = document.createElement('canvas');
    canvas.width = dim;
    canvas.height = dim;
    const state = { version: 0 };

    function paint(spec) {
      const c = canvas.getContext('2d');
      c.clearRect(0, 0, dim, dim);
      if (!spec) {
        state.version++;
        return;
      }

      const palette = readPalette();
      const useDark = isDarkTheme();
      const elevated = palette.elevated;
      const bg = palette.bg;

      const inset = 0.988;
      const w = (spec.halfW / 100) * dim * inset;
      const h = (spec.halfH / 100) * dim * inset;
      const x = (dim - w) / 2;
      const y = (dim - h) / 2;
      const rad = Math.min((spec.rUnits / 200) * dim * inset, w / 2, h / 2);

      c.save();
      traceRoundRect(c, x, y, w, h, rad);
      c.clip();

      if (useDark) {
        const topTone = shiftRgb(elevated || bg, 18);
        const midTone = elevated || shiftRgb(bg, 8);
        const botTone = shiftRgb(bg, -6);
        const g = c.createLinearGradient(x, y, x, y + h);
        g.addColorStop(0, rgba(topTone, 0.96, 'rgba(50,52,58,0.96)'));
        g.addColorStop(0.45, rgba(midTone, 0.94, 'rgba(34,36,42,0.94)'));
        g.addColorStop(1, rgba(botTone, 0.98, 'rgba(20,22,26,0.98)'));
        c.fillStyle = g;
        c.fillRect(x, y, w, h);
      } else {
        const isInstrument = currentTheme() === 'instrument';
        const topTone = shiftRgb(elevated || bg, isInstrument ? 10 : 6);
        const midTone = shiftRgb(elevated || bg, isInstrument ? 3 : 1);
        const botTone = shiftRgb(bg, isInstrument ? -16 : -12);
        const g = c.createLinearGradient(x, y, x, y + h);
        g.addColorStop(0, rgba(topTone, 1, 'rgb(248,248,244)'));
        g.addColorStop(0.52, rgba(midTone, 1, 'rgb(239,238,233)'));
        g.addColorStop(1, rgba(botTone, 1, 'rgb(207,206,200)'));
        c.fillStyle = g;
        c.fillRect(x, y, w, h);
      }

      // Internal perimeter contrast for curved-rim refraction & dispersion.
      const rimGrad = c.createLinearGradient(x, y, x + w * 0.25, y + h);
      if (useDark) {
        rimGrad.addColorStop(0, 'rgba(255, 255, 255, 0.22)');
        rimGrad.addColorStop(0.5, 'rgba(255, 255, 255, 0.04)');
        rimGrad.addColorStop(1, 'rgba(0, 0, 0, 0.26)');
      } else {
        const isInstrument = currentTheme() === 'instrument';
        rimGrad.addColorStop(0, isInstrument ? 'rgba(255, 255, 255, 0.78)' : 'rgba(255, 255, 255, 0.65)');
        rimGrad.addColorStop(0.5, 'rgba(20, 20, 18, 0.04)');
        rimGrad.addColorStop(1, isInstrument ? 'rgba(20, 20, 18, 0.20)' : 'rgba(24, 24, 22, 0.16)');
      }
      c.lineWidth = Math.max(1.5, Math.min(3.5, Math.min(w, h) * 0.08));
      c.strokeStyle = rimGrad;
      traceRoundRect(c, x + 1, y + 1, Math.max(1, w - 2), Math.max(1, h - 2), Math.max(0, rad - 1));
      c.stroke();

      c.restore();
      state.version++;
    }

    return {
      source: { sample: () => ({ image: canvas, version: state.version, sampling: 'nearest' }) },
      paint,
    };
  }

  /* ── exact runtime shape matching the composer slot rect ─────────── */
  function roundedRectPath(halfW, halfH, rUnits) {
    const x0 = 100 - halfW, x1 = 100 + halfW;
    const y0 = 100 - halfH, y1 = 100 + halfH;
    const r = Math.max(0.5, Math.min(halfW - 0.05, halfH - 0.05, rUnits));
    return (
      `M${(x0 + r).toFixed(2)} ${y0.toFixed(2)} ` +
      `H${(x1 - r).toFixed(2)} ` +
      `A${r.toFixed(2)} ${r.toFixed(2)} 0 0 1 ${x1.toFixed(2)} ${(y0 + r).toFixed(2)} ` +
      `V${(y1 - r).toFixed(2)} ` +
      `A${r.toFixed(2)} ${r.toFixed(2)} 0 0 1 ${(x1 - r).toFixed(2)} ${y1.toFixed(2)} ` +
      `H${(x0 + r).toFixed(2)} ` +
      `A${r.toFixed(2)} ${r.toFixed(2)} 0 0 1 ${x0.toFixed(2)} ${(y1 - r).toFixed(2)} ` +
      `V${(y0 + r).toFixed(2)} ` +
      `A${r.toFixed(2)} ${r.toFixed(2)} 0 0 1 ${(x0 + r).toFixed(2)} ${y0.toFixed(2)} Z`
    );
  }

  function measureShapeSpec(hostEl, slotEl, fallbackRadius) {
    const r = slotEl.getBoundingClientRect();
    if (r.width < 2 || r.height < 2) return null;
    const size = Math.max(r.width, r.height);
    const halfW = Math.max(2, Math.min(100, (r.width / size) * 100));
    const halfH = Math.max(2, Math.min(100, (r.height / size) * 100));
    const radPx = Math.min(cssRadius(hostEl, fallbackRadius), Math.min(r.width, r.height) / 2);
    const rUnits = Math.max(0.5, Math.min(halfW - 0.05, halfH - 0.05, (radPx / size) * 200));
    const res = 256;
    const q = (v) => (Math.round(v * 2) / 2).toFixed(1);
    const key = `${res}:${q(halfW)}:${q(halfH)}:${q(rUnits)}`;
    return { key, res, halfW: parseFloat(q(halfW)), halfH: parseFloat(q(halfH)), rUnits: parseFloat(q(rUnits)) };
  }

  function pruneShapeCache() {
    if (shapeCache.size <= MAX_SHAPE_CACHE) return;
    const activeKeys = new Set();
    for (const rec of tracked.values()) {
      if (rec.shapeKey) activeKeys.add(rec.shapeKey);
    }
    const candidates = [];
    for (const [key, entry] of shapeCache.entries()) {
      if (!activeKeys.has(key)) candidates.push([key, entry]);
    }
    candidates.sort((a, b) => a[1].lastUsed - b[1].lastUsed);
    for (const [key, entry] of candidates) {
      if (shapeCache.size <= MAX_SHAPE_CACHE) break;
      shapeCache.delete(key);
      if (entry.shape) {
        try { entry.shape.destroy(); } catch { /* already gone */ }
        shapeObjs.delete(entry.shape);
      }
    }
  }

  function shapeFromSpec(spec) {
    if (!spec) return Promise.resolve(null);
    const hit = shapeCache.get(spec.key);
    if (hit) {
      hit.lastUsed = performance.now();
      return hit.promise;
    }
    const gen = sessionSeq;
    const path = roundedRectPath(spec.halfW, spec.halfH, spec.rUnits);
    const entry = { promise: null, shape: null, lastUsed: performance.now() };
    entry.promise = G.createPathShape(path, {
      viewBox: [0, 0, 200, 200],
      padding: spec.res <= 256 ? 0.01 : 0.004,
      resolution: spec.res,
    })
      .then((s) => {
        if (gen !== sessionSeq || !shapeCache.has(spec.key)) {
          try { s.destroy(); } catch { /* ignore */ }
          return null;
        }
        entry.shape = s;
        shapeObjs.add(s);
        return s;
      })
      .catch((err) => {
        console.warn('[glassen] shape build failed', err);
        return null;
      });
    shapeCache.set(spec.key, entry);
    pruneShapeCache();
    return entry.promise;
  }

  /* ── theme- & aspect-calibrated composer optics ──────────────────── */
  function opticsFor(slotEl) {
    const r = slotEl.getBoundingClientRect();
    const w = Math.max(1, r.width || 1);
    const h = Math.max(1, r.height || 1);
    const aspect = Math.min(w, h) / Math.max(w, h);
    const dark = isDarkTheme();

    if (dark) {
      return {
        appearance: 'dark',
        refraction: Math.round(Math.max(36, Math.min(120, 230 * aspect))),
        dispersion: 3.6,
        shadow: 0.0,
        highlights: 0.58,
      };
    }
    return {
      appearance: 'light',
      refraction: Math.round(Math.max(26, Math.min(84, 170 * aspect))),
      dispersion: 2.8,
      shadow: 0.0,
      highlights: 0.28,
    };
  }

  function opticsKey(o) {
    return `${o.appearance}:${o.refraction}:${o.dispersion}:${o.shadow}:${o.highlights}`;
  }

  /* ── surface construction & lens tracking ────────────────────────── */
  function installBreathDampener(canvas) {
    const gl = canvas.getContext('webgl2', { alpha: true, premultipliedAlpha: true, antialias: false });
    if (!gl || gl.__glassenBreathDamped) return;
    const orig = gl.bufferSubData.bind(gl);
    gl.bufferSubData = function (target, offset, srcData, srcOffset, length) {
      if (
        srcData instanceof Float32Array &&
        srcData.length >= GLASS_STRIDE &&
        srcData.length % GLASS_STRIDE === 0 &&
        srcData[1] === GLASS_CANVAS
      ) {
        for (let i = 0; i < srcData.length; i += GLASS_STRIDE) {
          const s = srcData[i + 15];
          if (s > 0) srcData[i + 15] = 1 + (s - 1) * BREATH_DAMP;
        }
      }
      if (arguments.length <= 3) return orig(target, offset, srcData);
      if (arguments.length === 4) return orig(target, offset, srcData, srcOffset);
      return orig(target, offset, srcData, srcOffset, length);
    };
    gl.__glassenBreathDamped = true;
  }

  async function buildCompactSurface(container) {
    container.classList.add('goop-orb-surface');
    const canvas = document.createElement('canvas');
    container.insertBefore(canvas, container.firstChild);
    chromeEls.push(canvas);
    installBreathDampener(canvas);
    const surface = await G.createGlassSurface(canvas, {
      onError: (e) => console.error('[glassen] surface error', e),
    });
    surfaces.push(surface);
    surfaceCanvases.set(surface, canvas);
    return { surface, canvas };
  }

  async function syncTrackedLens(rec, forceRepaint = false) {
    if (!live || !document.contains(rec.el) || !document.contains(rec.slot)) return;
    const spec = measureShapeSpec(rec.el, rec.slot, rec.fallbackRadius);
    if (!spec) return;
    const opt = opticsFor(rec.slot);
    const oKey = opticsKey(opt);
    const shapeChanged = spec.key !== rec.shapeKey;
    const opticsChanged = oKey !== rec.opticsKey;
    if (!shapeChanged && !opticsChanged && !forceRepaint) return;

    const shape = shapeChanged ? await shapeFromSpec(spec) : undefined;
    if (!live || !tracked.has(rec.el)) return;

    const patch = {};
    if (shapeChanged || forceRepaint) {
      rec.spec = spec;
      rec.sourceObj.paint(spec);
      if (shape) {
        patch.shape = shape;
        rec.shapeKey = spec.key;
      }
    }
    if (opticsChanged) {
      Object.assign(patch, opt);
      rec.opticsKey = oKey;
    }
    if (Object.keys(patch).length > 0 || forceRepaint) {
      bumpActivity();
      capturingDrawFn = true;
      try { rec.mount.update(patch); } finally { capturingDrawFn = false; }
    }
  }

  async function mountLens(surface, el, { zIndex, interactive = true, fallbackRadius = 9 }) {
    if (!el || !surface) return null;
    el.classList.add('glassen-host');
    const slot = document.createElement('span');
    slot.className = interactive
      ? 'goop-orb glassen-lens glassen-slot glassen-interactive'
      : 'goop-orb glassen-lens glassen-slot';
    slot.setAttribute('aria-hidden', 'true');
    el.insertBefore(slot, el.firstChild);

    const spec = measureShapeSpec(el, slot, fallbackRadius);
    const shape = spec ? await shapeFromSpec(spec) : null;
    if (!live && !surfaces.includes(surface)) {
      slot.remove();
      el.classList.remove('glassen-host');
      return null;
    }

    const sourceObj = createLensSource();
    sourceObj.paint(spec);

    const opt = opticsFor(slot);
    bumpActivity();
    let m;
    capturingDrawFn = true;
    try {
      m = surface.add(slot, {
        ...opt,
        source: sourceObj.source,
        shape: shape || undefined,
        zIndex,
        interactive,
      });
    } finally {
      capturingDrawFn = false;
    }
    mounts.push(m);

    const rec = {
      el,
      slot,
      surface,
      mount: m,
      sourceObj,
      spec,
      zIndex,
      interactive,
      fallbackRadius,
      shapeKey: spec ? spec.key : null,
      opticsKey: opticsKey(opt),
      resizeTimer: 0,
    };
    tracked.set(el, rec);

    const ro = new ResizeObserver(() => {
      if (!live || !tracked.has(el)) return;
      clearTimeout(rec.resizeTimer);
      rec.resizeTimer = setTimeout(() => syncTrackedLens(rec), 90);
    });
    ro.observe(el);
    observers.push(ro);
    rec.ro = ro;

    return rec;
  }

  /* ── lifecycle ───────────────────────────────────────────────────── */
  function teardown() {
    live = false;
    sessionSeq++;
    clearTimeout(themeTimer);
    for (const off of listeners.splice(0)) { try { off(); } catch { /* ignore */ } }
    uninstallRafPacer();
    for (const rec of tracked.values()) { clearTimeout(rec.resizeTimer); }
    tracked.clear();
    for (const m of mounts.splice(0)) { try { m.destroy(); } catch { /* already gone */ } }
    for (const s of surfaces.splice(0)) {
      try { s.destroy(); } catch { /* already gone */ }
      const cv = surfaceCanvases.get(s);
      if (cv) disposeCanvasGL(cv);
    }
    surfaceCanvases.clear();
    for (const s of shapeObjs) { try { s.destroy(); } catch { /* already gone */ } }
    shapeObjs.clear();
    shapeCache.clear();
    paletteCache = { theme: null, value: null };
    for (const o of observers.splice(0)) { try { o.disconnect(); } catch { /* already gone */ } }
    for (const el of chromeEls.splice(0)) {
      if (el.tagName === 'CANVAS') disposeCanvasGL(el);
      el.remove();
    }
    $$('.glassen-slot').forEach((el) => el.remove());
    $$('.glassen-host, .glassen-lens, .glassen-hero').forEach((el) => el.classList.remove('glassen-host', 'goop-orb', 'glassen-lens', 'glassen-hero'));
    $$('.goop-orb-surface').forEach((el) => el.classList.remove('goop-orb-surface'));
    document.body.classList.remove('glassen-on');
  }

  function refreshThemeInPlace() {
    if (!live) return;
    paletteCache = { theme: null, value: null };
    bumpActivity();
    for (const rec of tracked.values()) {
      syncTrackedLens(rec, true);
    }
  }

  async function init() {
    if (live || !enabled) return;
    sessionSeq++;
    try {
      G = window.__glassen;
      if (!G) throw new Error('glassen bundle not loaded');
      const probeGl = document.createElement('canvas').getContext('webgl2');
      if (!probeGl) {
        throw new Error('WebGL 2 unavailable in this renderer');
      }
      try {
        const dbg = probeGl.getExtension('WEBGL_debug_renderer_info');
        const renderer = String(dbg ? probeGl.getParameter(dbg.UNMASKED_RENDERER_WEBGL) : probeGl.getParameter(probeGl.RENDERER) || '');
        softwareGL = /swiftshader|llvmpipe|software|mesa offscreen/i.test(renderer);
      } catch { softwareGL = false; }
      try { probeGl.getExtension('WEBGL_lose_context')?.loseContext(); } catch { /* ignore */ }
      await G.initGlass(G.wasmBytes);

      document.body.classList.add('glassen-on');
      installRafPacer();

      /* Single compact WebGL2 surface strictly for the composer deck */
      const dock = $('.composer-dock');
      if (!dock) throw new Error('.composer-dock not found');
      const { surface: dockSurface } = await buildCompactSurface(dock);

      await mountLens(dockSurface, $('#composer-card'), {
        zIndex: 2,
        interactive: true,
        fallbackRadius: 9,
      });

      const chatView = $('#view-chat');
      if (chatView) {
        const viewObs = new MutationObserver(() => {
          if (chatView.classList.contains('active')) bumpActivity();
        });
        viewObs.observe(chatView, { attributes: true, attributeFilter: ['class'] });
        observers.push(viewObs);
      }

      live = true;
      console.log(`[glassen] init ok — composer-only lens on 1 compact surface (softwareGL=${softwareGL})`);
    } catch (err) {
      console.error('[glassen] init failed', err);
      teardown();
    }
  }

  /* ── boot + settings toggle + in-place theme repaint ─────────────── */
  async function boot() {
    let cfg = {};
    try {
      if (window.modestyDesktop && window.modestyDesktop.getConfig) {
        cfg = (await window.modestyDesktop.getConfig()) || {};
      }
    } catch { /* preload unavailable: default on */ }
    enabled = cfg.glassenUi !== false;

    const box = $('#set-glassen-ui');
    if (box) {
      box.checked = enabled;
      box.addEventListener('change', async () => {
        const want = box.checked;
        try {
          if (window.modestyDesktop && window.modestyDesktop.setGlassenUi) {
            await window.modestyDesktop.setGlassenUi(want);
          }
        } catch { /* pref save failed: still apply for this session */ }
        enabled = want;
        if (want) { init(); } else { teardown(); }
      });
    }

    if (enabled) init();

    new MutationObserver(() => {
      if (!enabled || !live) return;
      clearTimeout(themeTimer);
      themeTimer = setTimeout(refreshThemeInPlace, 80);
    }).observe(document.body, { attributes: true, attributeFilter: ['data-theme'] });

    window.addEventListener('pagehide', teardown);
  }

  boot();
})();
