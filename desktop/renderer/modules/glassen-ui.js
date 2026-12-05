'use strict';
/* ── Glassen elastic-glass chrome (2026-12-05) ───────────────────────────
   Real glassen lenses (npm glassen@0.1.0, bundled into
   renderer/glassen-bundle.js with its WASM core inlined as bytes — the
   renderer is sandboxed under file://, so no .wasm fetch and no preload
   bridge) mounted on:
     · the composer dock            (#composer-card on .composer-dock)
     · composer buttons             (#attach-btn, #send, #composer-effort-pill)
     · header pills                 (.topbar: #scope-pill, #condition-pill,
                                     #audit-seal-pill, #auto-exec-btn)
     · hero chat bubbles            (the last 3 visible .bubble in the open thread)

   Performance & pixels: each surface is tightly cropped to its host
   (.composer-dock, .topbar, and per-bubble cropped canvases) and each lens
   uses its own cached painted Canvas2D source (zero gl.copyTexSubImage2D
   backdrop copies, zero full-pane scene blits, zero per-frame uploads,
   single instanced draw call per surface). glassen/dom was evaluated and
   rejected (MutationObserver recapture storms during token streaming).

   Off switch: Settings → "Elastic glass (Glassen)" (desktop pref
   `glassenUi`, via main/preload) or MODESTY_GLASS=0 in the environment.
   Default on. Any init failure leaves the stock CSS look untouched.
   ──────────────────────────────────────────────────────────────────────── */
(() => {
  const LIGHT_THEMES = new Set(['daylight', 'nocturne-paper', 'glassos-light', 'instrument']);
  const HERO_MAX_ASST = 2;
  const HERO_MAX_USER = 4;
  const HERO_MAX_HEIGHT = 420;
  const HERO_MAX_USER_HEIGHT = 600;
  // Lock custom-shape scale to 1.0 (0% idle resize) so lenses sit rock-solid
  // inside their machined metal bezels while keeping live specular glint and
  // interactive drag-stretch intact.
  const BREATH_DAMP = 0.0;
  const GLASS_STRIDE = 56;
  const GLASS_CANVAS = 1086;
  // Minimal transparent margin on the 512px SDF mask (~2px border) so custom
  // shapes fill ~99.2% of each lens slot instead of glassen's 0.12 default.
  const SHAPE_PADDING = 0.004;

  let G = null;
  let enabled = false;
  let live = false;
  let softwareGL = false;
  let mounts = [];
  let tracked = new Map(); // el -> rec
  let surfaces = [];
  let chromeEls = [];
  let shapeObjs = [];
  let shapeCache = new Map();
  let observers = [];
  let listeners = [];
  let heroMounted = new Map(); // bubbleEl -> { surface, canvas, rec }
  let heroObserver = null;
  let heroTimer = null;
  let themeTimer = null;

  const $ = (sel, root) => (root || document).querySelector(sel);
  const $$ = (sel, root) => Array.from((root || document).querySelectorAll(sel));
  const currentTheme = () => document.body.getAttribute('data-theme') || 'rack';
  const isDarkTheme = () => !LIGHT_THEMES.has(currentTheme());
  const cssVar = (name) => getComputedStyle(document.body).getPropertyValue(name).trim();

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
    const bgStr = cssVar('--bg') || '#1a1c1e';
    const elevStr = cssVar('--bg-elevated') || cssVar('--bg-input') || bgStr;
    const accentStr = cssVar('--accent') || '#f05428';
    return {
      bgStr,
      bg: parseColor(bgStr),
      elevated: parseColor(elevStr),
      accent: parseColor(accentStr),
    };
  }

  /* ── per-lens cached optical source (transparent outside the lens) ─ */
  function createLensSource(el, role) {
    const isWide = role === 'dock' || role === 'hero-assistant' || role === 'hero-user';
    const dim = isWide ? 256 : 128;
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
      const accent = palette.accent;
      const elevated = palette.elevated;
      const bg = palette.bg;

      // With locked 1.0x scale, the backing can fill ~99% of the lens so the
      // top and side rims refract rich tonal glass instead of empty white/black.
      const inset = isWide ? 0.988 : 0.96;
      const w = (spec.halfW / 100) * dim * inset;
      const h = (spec.halfH / 100) * dim * inset;
      const x = (dim - w) / 2;
      const y = (dim - h) / 2;
      const rad = Math.min((spec.rUnits / 200) * dim * inset, w / 2, h / 2);

      c.save();
      traceRoundRect(c, x, y, w, h, rad);
      c.clip();

      if (role === 'send' && !el.classList.contains('streaming')) {
        const g = c.createLinearGradient(x, y, x, y + h);
        if (useDark) {
          g.addColorStop(0, rgba(accent, 0.42, 'rgba(240,84,40,0.42)'));
          g.addColorStop(0.55, rgba(accent, 0.24, 'rgba(240,84,40,0.24)'));
          g.addColorStop(1, rgba(accent, 0.34, 'rgba(240,84,40,0.34)'));
        } else {
          c.fillStyle = rgba(elevated || bg, 1, '#f6f5f0');
          c.fillRect(x, y, w, h);
          g.addColorStop(0, rgba(accent, 0.30, 'rgba(240,84,40,0.30)'));
          g.addColorStop(0.5, rgba(accent, 0.16, 'rgba(240,84,40,0.16)'));
          g.addColorStop(1, rgba(accent, 0.24, 'rgba(240,84,40,0.24)'));
        }
        c.fillStyle = g;
        c.fillRect(x, y, w, h);
      } else if (role === 'hero-user') {
        // User messages: luminous accent-tinted liquid glass (distinct from
        // neutral assistant glass while staying crisp and high-contrast).
        if (!useDark) {
          c.fillStyle = rgba(elevated || bg, 1, '#f6f5f0');
          c.fillRect(x, y, w, h);
          const g = c.createLinearGradient(x, y, x, y + h);
          g.addColorStop(0, rgba(accent, 0.20, 'rgba(240,84,40,0.20)'));
          g.addColorStop(0.5, rgba(accent, 0.08, 'rgba(240,84,40,0.08)'));
          g.addColorStop(1, rgba(accent, 0.18, 'rgba(240,84,40,0.18)'));
          c.fillStyle = g;
          c.fillRect(x, y, w, h);
        } else {
          c.fillStyle = rgba(shiftRgb(elevated || bg, 10), 1, '#26282e');
          c.fillRect(x, y, w, h);
          const g = c.createLinearGradient(x, y, x, y + h);
          g.addColorStop(0, rgba(accent, 0.30, 'rgba(240,84,40,0.30)'));
          g.addColorStop(0.5, rgba(accent, 0.14, 'rgba(240,84,40,0.14)'));
          g.addColorStop(1, rgba(accent, 0.24, 'rgba(240,84,40,0.24)'));
          c.fillStyle = g;
          c.fillRect(x, y, w, h);
        }
      } else if (role === 'pill' && (el.id === 'scope-pill' || (el.id === 'auto-exec-btn' && el.classList.contains('on')))) {
        if (!useDark) {
          c.fillStyle = rgba(elevated || bg, 1, '#f6f5f0');
          c.fillRect(x, y, w, h);
        }
        const g = c.createLinearGradient(x, y, x, y + h);
        if (useDark) {
          g.addColorStop(0, rgba(accent, 0.28, 'rgba(240,84,40,0.28)'));
          g.addColorStop(0.5, rgba(elevated || bg, 0.92, 'rgba(34,36,40,0.92)'));
          g.addColorStop(1, rgba(accent, 0.18, 'rgba(240,84,40,0.18)'));
        } else {
          g.addColorStop(0, rgba(accent, 0.22, 'rgba(240,84,40,0.22)'));
          g.addColorStop(0.55, rgba(accent, 0.08, 'rgba(240,84,40,0.08)'));
          g.addColorStop(1, rgba(accent, 0.16, 'rgba(240,84,40,0.16)'));
        }
        c.fillStyle = g;
        c.fillRect(x, y, w, h);
      } else if (useDark) {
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
        // Light theme optical glass — mineral sapphire sheen tuned to complement
        // bead-blasted warm silver aluminum on Instrument and clean paper themes.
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

      // Crisp internal perimeter contrast for curved-rim refraction & dispersion.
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

  /* ── exact runtime shapes matching each slot's measured rect ─────── */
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
    const q = (v) => (Math.round(v * 2) / 2).toFixed(1);
    const key = `${q(halfW)}:${q(halfH)}:${q(rUnits)}`;
    return { key, halfW: parseFloat(q(halfW)), halfH: parseFloat(q(halfH)), rUnits: parseFloat(q(rUnits)) };
  }

  function shapeFromSpec(spec) {
    if (!spec) return Promise.resolve(null);
    if (!shapeCache.has(spec.key)) {
      const path = roundedRectPath(spec.halfW, spec.halfH, spec.rUnits);
      const p = G.createPathShape(path, {
        viewBox: [0, 0, 200, 200],
        padding: SHAPE_PADDING,
        resolution: 512,
      })
        .then((s) => { shapeObjs.push(s); return s; })
        .catch(() => null);
      shapeCache.set(spec.key, p);
    }
    return shapeCache.get(spec.key);
  }

  /* ── theme- & aspect-calibrated optics ───────────────────────────── */
  function opticsFor(el, slotEl, role) {
    const r = slotEl.getBoundingClientRect();
    const w = Math.max(1, r.width || 1);
    const h = Math.max(1, r.height || 1);
    const aspect = Math.min(w, h) / Math.max(w, h);
    const dark = isDarkTheme();
    const isWide = role === 'dock' || role === 'hero-assistant' || (role === 'hero-user' && w > 380) || aspect < 0.35;

    let refraction, dispersion, shadow, highlights;
    if (dark) {
      if (isWide) {
        refraction = Math.round(Math.max(36, Math.min(120, 230 * aspect)));
        dispersion = role === 'hero-user' ? 4.8 : 3.6;
        shadow = 0.0;
        highlights = role === 'hero-user' ? 0.72 : 0.58;
      } else {
        refraction = 128;
        dispersion = 4.8;
        shadow = 0.0;
        highlights = 0.78;
      }
    } else {
      // Light themes: shadow=0 eliminates canvas-edge fog; restrained corner
      // dispersion & highlights keep the top edge crisp inside its metal bezel.
      if (isWide) {
        refraction = Math.round(Math.max(26, Math.min(84, 170 * aspect)));
        dispersion = role === 'hero-user' ? 3.8 : 2.8;
        shadow = 0.0;
        highlights = role === 'hero-user' ? 0.40 : 0.28;
      } else {
        refraction = 92;
        dispersion = 4.2;
        shadow = 0.0;
        highlights = 0.44;
      }
    }

    return {
      appearance: dark ? 'dark' : 'light',
      refraction,
      dispersion,
      shadow,
      highlights,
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
    return { surface, canvas };
  }

  async function syncTrackedLens(rec) {
    if (!live || !document.contains(rec.el) || !document.contains(rec.slot)) return;
    const spec = measureShapeSpec(rec.el, rec.slot, rec.fallbackRadius);
    if (!spec) return;
    const opt = opticsFor(rec.el, rec.slot, rec.role);
    const oKey = opticsKey(opt);
    const shapeChanged = spec.key !== rec.shapeKey;
    const opticsChanged = oKey !== rec.opticsKey;
    if (!shapeChanged && !opticsChanged) return;

    const shape = shapeChanged ? await shapeFromSpec(spec) : undefined;
    if (!live || !tracked.has(rec.el)) return;

    const patch = {};
    if (shapeChanged) {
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
    if (Object.keys(patch).length > 0) {
      rec.mount.update(patch);
    }
  }

  async function mountLens(surface, el, { role, zIndex, interactive = false, fallbackRadius = 12 }) {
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

    const sourceObj = createLensSource(el, role);
    sourceObj.paint(spec);

    const opt = opticsFor(el, slot, role);
    const m = surface.add(slot, {
      ...opt,
      source: sourceObj.source,
      shape: shape || undefined,
      zIndex,
      interactive,
    });
    mounts.push(m);

    const rec = {
      el,
      slot,
      surface,
      mount: m,
      sourceObj,
      spec,
      role,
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

  function unmountLens(el) {
    const rec = tracked.get(el);
    if (!rec) return;
    clearTimeout(rec.resizeTimer);
    if (rec.ro) {
      try { rec.ro.disconnect(); } catch { /* already gone */ }
      const oi = observers.indexOf(rec.ro);
      if (oi >= 0) observers.splice(oi, 1);
    }
    try { rec.mount.destroy(); } catch { /* already gone */ }
    const mi = mounts.indexOf(rec.mount);
    if (mi >= 0) mounts.splice(mi, 1);
    if (rec.slot) rec.slot.remove();
    tracked.delete(el);
    el.classList.remove('glassen-hero', 'glassen-host', 'goop-orb', 'glassen-lens');
  }

  /* ── hero bubbles: tightly cropped per-bubble surfaces ───────────── */
  function unmountHeroBubble(el) {
    const entry = heroMounted.get(el);
    heroMounted.delete(el);
    unmountLens(el);
    if (entry && entry.surface) {
      try { entry.surface.destroy(); } catch { /* already gone */ }
      const si = surfaces.indexOf(entry.surface);
      if (si >= 0) surfaces.splice(si, 1);
    }
    if (entry && entry.canvas) {
      entry.canvas.remove();
      const ci = chromeEls.indexOf(entry.canvas);
      if (ci >= 0) chromeEls.splice(ci, 1);
    }
    el.classList.remove('goop-orb-surface', 'glassen-hero', 'glassen-host');
  }

  function refreshHeroes() {
    if (!live) return;
    const chat = $('#chat');
    const scroll = $('#chat-scroll');
    if (!chat || !scroll) return;
    const sr = scroll.getBoundingClientRect();

    const userBubbles = [];
    const asstBubbles = [];
    for (const b of $$('.bubble', chat)) {
      const isUser = Boolean(b.closest('.msg-row.user'));
      const r = b.getBoundingClientRect();
      const minW = isUser ? 36 : 120;
      const maxH = isUser ? HERO_MAX_USER_HEIGHT : HERO_MAX_HEIGHT;
      if (r.width < minW || r.height <= 0 || r.height > maxH) continue;
      const visTop = Math.max(r.top, sr.top);
      const visBot = Math.min(r.bottom, sr.bottom);
      const visH = visBot - visTop;
      if (visH < 24 || (visH / r.height) < 0.35) continue;
      if (isUser) userBubbles.push(b);
      else asstBubbles.push(b);
    }

    // Prioritize visible user messages (compact & fast) alongside recent
    // assistant responses, staying within a fast pixel budget on SwiftShader.
    let pickedUsers = userBubbles.slice(-HERO_MAX_USER);
    let pickedAsst = asstBubbles.slice(-HERO_MAX_ASST);
    if (softwareGL) {
      const MAX_SW_PIXELS = 360000;
      const keptUsers = [];
      let area = 0;
      for (let i = pickedUsers.length - 1; i >= 0; i--) {
        const r = pickedUsers[i].getBoundingClientRect();
        const px = (r.width + 44) * (r.height + 20);
        if (keptUsers.length === 0 || area + px <= MAX_SW_PIXELS) {
          keptUsers.unshift(pickedUsers[i]);
          area += px;
        }
      }
      const keptAsst = [];
      for (let i = pickedAsst.length - 1; i >= 0; i--) {
        const r = pickedAsst[i].getBoundingClientRect();
        const px = (r.width + 44) * (r.height + 20);
        if (keptAsst.length === 0 || area + px <= MAX_SW_PIXELS) {
          keptAsst.unshift(pickedAsst[i]);
          area += px;
        }
      }
      pickedUsers = keptUsers;
      pickedAsst = keptAsst;
    }

    const want = new Set([...pickedUsers, ...pickedAsst]);

    for (const el of Array.from(heroMounted.keys())) {
      if (!want.has(el) || !document.contains(el)) {
        unmountHeroBubble(el);
      }
    }

    for (const b of want) {
      if (heroMounted.has(b)) continue;
      b.classList.add('glassen-hero');
      const role = b.closest('.msg-row.user') ? 'hero-user' : 'hero-assistant';
      const pending = { surface: null, canvas: null, rec: null };
      heroMounted.set(b, pending);
      buildCompactSurface(b)
        .then(({ surface, canvas }) => {
          if (!live || !heroMounted.has(b) || !document.contains(b)) {
            try { surface.destroy(); } catch { /* ignore */ }
            const si = surfaces.indexOf(surface);
            if (si >= 0) surfaces.splice(si, 1);
            canvas.remove();
            const ci = chromeEls.indexOf(canvas);
            if (ci >= 0) chromeEls.splice(ci, 1);
            b.classList.remove('goop-orb-surface', 'glassen-hero', 'glassen-host');
            heroMounted.delete(b);
            return null;
          }
          pending.surface = surface;
          pending.canvas = canvas;
          return mountLens(surface, b, {
            role,
            zIndex: 1,
            interactive: false,
            fallbackRadius: 14,
          });
        })
        .then((rec) => {
          if (!rec) return;
          if (!live || !heroMounted.has(b)) {
            unmountHeroBubble(b);
            return;
          }
          pending.rec = rec;
        })
        .catch(() => {
          unmountHeroBubble(b);
        });
    }
  }

  function startHeroWatch() {
    const chat = $('#chat');
    const scroll = $('#chat-scroll');
    const pane = $('#chat-pane');
    if (chat) {
      heroObserver = new MutationObserver(() => {
        clearTimeout(heroTimer);
        heroTimer = setTimeout(refreshHeroes, 450);
      });
      heroObserver.observe(chat, { childList: true, subtree: true });
    }
    if (scroll) {
      const onScroll = () => {
        clearTimeout(heroTimer);
        heroTimer = setTimeout(refreshHeroes, 220);
      };
      scroll.addEventListener('scroll', onScroll, { passive: true });
      listeners.push(() => scroll.removeEventListener('scroll', onScroll));
    }
    if (pane) {
      const paneObs = new MutationObserver(() => {
        clearTimeout(heroTimer);
        heroTimer = setTimeout(refreshHeroes, 140);
      });
      paneObs.observe(pane, { attributes: true, attributeFilter: ['class'] });
      observers.push(paneObs);
    }
    refreshHeroes();
  }

  /* ── lifecycle ───────────────────────────────────────────────────── */
  function teardown() {
    live = false;
    if (heroObserver) { heroObserver.disconnect(); heroObserver = null; }
    clearTimeout(heroTimer);
    for (const off of listeners.splice(0)) { try { off(); } catch { /* ignore */ } }
    for (const rec of tracked.values()) { clearTimeout(rec.resizeTimer); }
    tracked.clear();
    heroMounted.clear();
    for (const m of mounts.splice(0)) { try { m.destroy(); } catch { /* already gone */ } }
    for (const s of surfaces.splice(0)) { try { s.destroy(); } catch { /* already gone */ } }
    for (const s of shapeObjs.splice(0)) { try { s.destroy(); } catch { /* already gone */ } }
    shapeCache.clear();
    for (const o of observers.splice(0)) { try { o.disconnect(); } catch { /* already gone */ } }
    for (const el of chromeEls.splice(0)) { el.remove(); }
    $$('.glassen-slot').forEach((el) => el.remove());
    $$('.glassen-host, .glassen-lens, .glassen-hero').forEach((el) => el.classList.remove('glassen-host', 'goop-orb', 'glassen-lens', 'glassen-hero'));
    $$('.goop-orb-surface').forEach((el) => el.classList.remove('goop-orb-surface'));
    document.body.classList.remove('glassen-on');
  }

  function watchStateRepaint(el) {
    if (!el) return;
    const obs = new MutationObserver(() => {
      const rec = tracked.get(el);
      if (live && rec && rec.spec) {
        rec.sourceObj.paint(rec.spec);
        rec.mount.update({});
      }
    });
    obs.observe(el, { attributes: true, attributeFilter: ['class', 'data-scope'] });
    observers.push(obs);
  }

  async function init() {
    if (live || !enabled) return;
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

      // Add glassen-on before measuring so expanded breathing-safe padding is
      // reflected immediately in the initial shape measurements.
      document.body.classList.add('glassen-on');

      /* composer dock surface: tightly cropped to .composer-dock */
      const dock = $('.composer-dock');
      if (!dock) throw new Error('.composer-dock not found');
      const { surface: dockSurface } = await buildCompactSurface(dock);

      await mountLens(dockSurface, $('#composer-card'), {
        role: 'dock',
        zIndex: 2,
        interactive: true,
        fallbackRadius: 16,
      });
      await mountLens(dockSurface, $('#attach-btn'), {
        role: 'button',
        zIndex: 3,
        interactive: false,
        fallbackRadius: 14,
      });
      const sendEl = $('#send');
      await mountLens(dockSurface, sendEl, {
        role: 'send',
        zIndex: 3,
        interactive: false,
        fallbackRadius: 17,
      });
      watchStateRepaint(sendEl);
      await mountLens(dockSurface, $('#composer-effort-pill'), {
        role: 'pill',
        zIndex: 3,
        interactive: false,
        fallbackRadius: 12,
      });

      /* header surface: tightly cropped to .topbar */
      const bar = $('.topbar');
      if (bar) {
        const { surface: barSurface } = await buildCompactSurface(bar);
        for (const sel of ['#scope-pill', '#condition-pill', '#audit-seal-pill', '#auto-exec-btn']) {
          const el = $(sel);
          if (!el) continue;
          await mountLens(barSurface, el, {
            role: 'pill',
            zIndex: 2,
            interactive: false,
            fallbackRadius: 14,
          });
          watchStateRepaint(el);
        }
      }

      live = true;
      startHeroWatch();
      console.log(`[glassen] init ok — ${mounts.length} mounts on ${surfaces.length} compact surfaces (dock, composer buttons, header pills, hero bubbles)`);
    } catch (err) {
      console.error('[glassen] init failed', err);
      teardown();
    }
  }

  /* ── boot + settings toggle + theme rebuild ──────────────────────── */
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
      themeTimer = setTimeout(() => { teardown(); init(); }, 180);
    }).observe(document.body, { attributes: true, attributeFilter: ['data-theme'] });

    window.addEventListener('pagehide', teardown);
  }

  boot();
})();
