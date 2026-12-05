'use strict';
/* ── Glassen elastic-glass chrome (2026-12-05) ───────────────────────────
   Real glassen lenses (npm glassen@0.1.0, bundled into
   renderer/glassen-bundle.js with its WASM core inlined as bytes — the
   renderer is sandboxed under file://, so no .wasm fetch and no preload
   bridge) mounted on:
     · the composer dock            (#composer-card)
     · composer buttons             (#attach-btn, #send, #composer-effort-pill)
     · header pills                 (.topbar: #scope-pill, #condition-pill,
                                     #audit-seal-pill, #auto-exec-btn)
     · hero chat bubbles            (the last 3 visible .bubble in the open thread)

   Pixels: a glassen lens never captures the page behind it, so each
   surface is fed a painted canvas that reproduces the app's own backdrop
   (pure theme --bg with zero window haze, plus clipped per-lens optical
   depth cues so the curved rims genuinely refract and disperse light).
   glassen/dom was evaluated and rejected for this app: its adapter
   re-captures on every DOM mutation in the target subtree (a built-in
   MutationObserver), which storms during token streaming, and it cannot
   exclude the lens elements themselves from the snapshot.

   Off switch: Settings → "Elastic glass (Glassen)" (desktop pref
   `glassenUi`, via main/preload) or MODESTY_GLASS=0 in the environment.
   Default on. Any init failure leaves the stock CSS look untouched.
   ──────────────────────────────────────────────────────────────────────── */
(() => {
  const LIGHT_THEMES = new Set(['daylight', 'nocturne-paper', 'glassos-light', 'instrument']);
  const HERO_MAX = 3;
  const HERO_MAX_HEIGHT = 420;
  // Minimal transparent margin on the 512px SDF mask (~2px border on 512px) so
  // custom shapes fill ~99.2% of each element's measured CSS rect instead of
  // glassen's default 0.12 padding (76% width).
  const SHAPE_PADDING = 0.004;

  let G = null;
  let enabled = false;
  let live = false;
  let chatSurface = null;
  let chatScene = null;
  let barScene = null;
  let chatContainer = null;
  let barContainer = null;
  let mounts = [];
  let tracked = new Map(); // el -> { surface, mount, role, zIndex, interactive, shapeKey, opticsKey }
  let surfaces = [];
  let chromeEls = [];
  let shapeObjs = [];
  let shapeCache = new Map();
  let observers = [];
  let listeners = [];
  let heroMounted = new Map();
  let heroObserver = null;
  let heroTimer = null;
  let themeTimer = null;
  let chatRepaintRaf = 0;
  let barRepaintRaf = 0;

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

  function isDarkBubble(el, role) {
    return role === 'hero-user' && currentTheme() === 'instrument';
  }

  /* ── per-lens optical backdrop (clipped strictly inside each lens) ─ */
  function paintLensBacking(c, containerRect, el, role, darkTheme, palette) {
    if (!el || !document.contains(el)) return;
    const r = el.getBoundingClientRect();
    if (r.width < 2 || r.height < 2) return;
    // Slightly inset wide backings (~2% on the major axis) so they always sit
    // strictly inside glassen's breathing rim and never peek outside the lens.
    const isWide = role === 'dock' || role === 'hero-assistant' || role === 'hero-user';
    const padX = role === 'dock' ? Math.min(8, r.width * 0.008) : (isWide ? Math.min(14, r.width * 0.018) : 0.5);
    const padY = isWide ? Math.min(2, r.height * 0.02) : 0.5;
    const x = r.left - containerRect.left + padX;
    const y = r.top - containerRect.top + padY;
    const w = Math.max(2, r.width - padX * 2);
    const h = Math.max(2, r.height - padY * 2);
    if (x + w < 0 || y + h < 0 || x > containerRect.width || y > containerRect.height) return;

    const rad = Math.min(cssRadius(el, 12), Math.min(w, h) / 2);
    const useDark = darkTheme || isDarkBubble(el, role);
    const accent = palette.accent;
    const elevated = palette.elevated;
    const bg = palette.bg;

    c.save();
    traceRoundRect(c, x, y, w, h, rad);
    c.clip();

    if (role === 'send' && !el.classList.contains('streaming')) {
      // Translucent tinted glass button carrying the theme accent
      const g = c.createLinearGradient(x, y, x, y + h);
      if (useDark) {
        g.addColorStop(0, rgba(accent, 0.36, 'rgba(240,84,40,0.36)'));
        g.addColorStop(0.55, rgba(accent, 0.18, 'rgba(240,84,40,0.18)'));
        g.addColorStop(1, rgba(accent, 0.30, 'rgba(240,84,40,0.30)'));
      } else {
        g.addColorStop(0, rgba(accent, 0.28, 'rgba(240,84,40,0.28)'));
        g.addColorStop(0.5, rgba(accent, 0.14, 'rgba(240,84,40,0.14)'));
        g.addColorStop(1, rgba(accent, 0.24, 'rgba(240,84,40,0.24)'));
      }
      c.fillStyle = g;
      c.fillRect(x, y, w, h);
    } else if (role === 'pill' && (el.id === 'scope-pill' || (el.id === 'auto-exec-btn' && el.classList.contains('on')))) {
      // Subtle accent-tinted glass pill matching stock active cue
      const g = c.createLinearGradient(x, y, x, y + h);
      if (useDark) {
        g.addColorStop(0, rgba(accent, 0.22, 'rgba(240,84,40,0.22)'));
        g.addColorStop(0.5, rgba(elevated, 0.65, 'rgba(34,36,40,0.65)'));
        g.addColorStop(1, rgba(accent, 0.14, 'rgba(240,84,40,0.14)'));
      } else {
        g.addColorStop(0, rgba(accent, 0.18, 'rgba(240,84,40,0.18)'));
        g.addColorStop(0.55, rgba(elevated, 0.92, 'rgba(246,245,240,0.92)'));
        g.addColorStop(1, rgba(accent, 0.12, 'rgba(240,84,40,0.12)'));
      }
      c.fillStyle = g;
      c.fillRect(x, y, w, h);
    } else if (isDarkBubble(el, role)) {
      // Instrument theme user keycap: smoked charcoal glass
      const g = c.createLinearGradient(x, y, x, y + h);
      g.addColorStop(0, '#2a2927');
      g.addColorStop(0.45, '#1d1c1a');
      g.addColorStop(1, '#141413');
      c.fillStyle = g;
      c.fillRect(x, y, w, h);
    } else if (useDark) {
      // Dark theme optical glass depth
      const topTone = shiftRgb(elevated || bg, 16);
      const midTone = elevated || shiftRgb(bg, 6);
      const botTone = shiftRgb(bg, -6);
      const g = c.createLinearGradient(x, y, x, y + h);
      g.addColorStop(0, rgba(topTone, 0.92, 'rgba(48,50,56,0.92)'));
      g.addColorStop(0.45, rgba(midTone, 0.88, 'rgba(34,36,42,0.88)'));
      g.addColorStop(1, rgba(botTone, 0.94, 'rgba(20,22,26,0.94)'));
      c.fillStyle = g;
      c.fillRect(x, y, w, h);
    } else {
      // Light theme optical glass depth — crisp elevated glass without milky blow-out
      const topTone = shiftRgb(elevated || bg, 8);
      const midTone = elevated || shiftRgb(bg, 4);
      const botTone = shiftRgb(bg, -12);
      const g = c.createLinearGradient(x, y, x, y + h);
      g.addColorStop(0, rgba(topTone, 0.96, 'rgba(252,251,247,0.96)'));
      g.addColorStop(0.55, rgba(midTone, 0.94, 'rgba(244,242,236,0.94)'));
      g.addColorStop(1, rgba(botTone, 0.96, 'rgba(224,220,211,0.96)'));
      c.fillStyle = g;
      c.fillRect(x, y, w, h);
    }

    // Subtle internal optical rim contrast so glassen's curved-edge refraction
    // bends genuine luminance transitions cleanly around the perimeter.
    const rimGrad = c.createLinearGradient(x, y, x + w * 0.25, y + h);
    if (useDark) {
      rimGrad.addColorStop(0, 'rgba(255, 255, 255, 0.16)');
      rimGrad.addColorStop(0.5, 'rgba(255, 255, 255, 0.03)');
      rimGrad.addColorStop(1, 'rgba(0, 0, 0, 0.22)');
    } else {
      rimGrad.addColorStop(0, 'rgba(255, 255, 255, 0.55)');
      rimGrad.addColorStop(0.5, 'rgba(24, 24, 22, 0.02)');
      rimGrad.addColorStop(1, 'rgba(24, 24, 22, 0.14)');
    }
    c.lineWidth = Math.max(1.5, Math.min(3, Math.min(w, h) * 0.06));
    c.strokeStyle = rimGrad;
    traceRoundRect(c, x + 1, y + 1, Math.max(1, w - 2), Math.max(1, h - 2), Math.max(0, rad - 1));
    c.stroke();

    c.restore();
  }

  function readPalette() {
    const bgStr = cssVar('--bg') || '#1a1c1e';
    const elevStr = cssVar('--bg-elevated') || cssVar('--bg-input') || bgStr;
    const accentStr = cssVar('--accent') || '#f05428';
    const borderStr = cssVar('--border') || 'rgba(255,255,255,0.08)';
    return {
      bgStr,
      borderStr,
      bg: parseColor(bgStr),
      elevated: parseColor(elevStr),
      accent: parseColor(accentStr),
    };
  }

  /* ── painted backdrop scenes ─────────────────────────────────────── */
  function makeSceneSource(paint) {
    const canvas = document.createElement('canvas');
    const state = { version: 0 };
    return {
      source: { sample: () => ({ image: canvas, version: state.version }) },
      repaint(w, h) {
        paint(canvas, w, h);
        state.version++;
      },
    };
  }

  function paintChatScene(canvas, w, h) {
    if (!w || !h) return;
    const dpr = Math.min(window.devicePixelRatio || 1, 2);
    const W = Math.round(w * dpr), H = Math.round(h * dpr);
    if (canvas.width !== W || canvas.height !== H) { canvas.width = W; canvas.height = H; }
    const c = canvas.getContext('2d');
    c.setTransform(dpr, 0, 0, dpr, 0, 0);

    const palette = readPalette();
    const dark = isDarkTheme();
    const scroll = $('#chat-scroll');
    const scrollBg = scroll ? getComputedStyle(scroll).backgroundColor : '';
    const bg = (scrollBg && scrollBg !== 'transparent' && scrollBg !== 'rgba(0, 0, 0, 0)')
      ? scrollBg : palette.bgStr;

    // Pure theme --bg fill everywhere: zero veil, zero grey stripe, zero haze.
    c.fillStyle = bg;
    c.fillRect(0, 0, w, h);

    const pane = chatContainer || $('#chat-pane');
    if (!pane) return;
    const pr = pane.getBoundingClientRect();

    // Paint hero bubble backings clipped strictly to #chat-scroll so scrolled
    // bubbles never bleed into the composer dock region.
    if (heroMounted.size > 0 && scroll) {
      const sr = scroll.getBoundingClientRect();
      c.save();
      c.beginPath();
      c.rect(
        Math.max(0, sr.left - pr.left),
        Math.max(0, sr.top - pr.top),
        Math.max(0, sr.width),
        Math.max(0, sr.height)
      );
      c.clip();
      for (const el of heroMounted.keys()) {
        const role = el.closest('.msg-row.user') ? 'hero-user' : 'hero-assistant';
        paintLensBacking(c, pr, el, role, dark, palette);
      }
      c.restore();
    }

    // Paint composer dock backing, then its child button backings on top.
    const card = $('#composer-card');
    if (card && tracked.has(card)) {
      paintLensBacking(c, pr, card, 'dock', dark, palette);
    }
    for (const [sel, role] of [['#attach-btn', 'button'], ['#send', 'send'], ['#composer-effort-pill', 'pill']]) {
      const el = $(sel);
      if (el && tracked.has(el)) {
        paintLensBacking(c, pr, el, role, dark, palette);
      }
    }
  }

  function paintBarScene(canvas, w, h) {
    if (!w || !h) return;
    const dpr = Math.min(window.devicePixelRatio || 1, 2);
    const W = Math.round(w * dpr), H = Math.round(h * dpr);
    if (canvas.width !== W || canvas.height !== H) { canvas.width = W; canvas.height = H; }
    const c = canvas.getContext('2d');
    c.setTransform(dpr, 0, 0, dpr, 0, 0);

    const palette = readPalette();
    const dark = isDarkTheme();
    c.fillStyle = palette.bgStr;
    c.fillRect(0, 0, w, h);
    c.fillStyle = palette.borderStr;
    c.fillRect(0, h - 1, w, 1);

    const bar = barContainer || $('.topbar');
    if (!bar) return;
    const br = bar.getBoundingClientRect();
    for (const sel of ['#scope-pill', '#condition-pill', '#audit-seal-pill', '#auto-exec-btn']) {
      const el = $(sel);
      if (el && tracked.has(el)) {
        paintLensBacking(c, br, el, 'pill', dark, palette);
      }
    }
  }

  function scheduleChatRepaint() {
    if (!live || !chatScene || !chatContainer || chatRepaintRaf) return;
    chatRepaintRaf = requestAnimationFrame(() => {
      chatRepaintRaf = 0;
      if (!live || !chatScene || !chatContainer) return;
      chatScene.repaint(chatContainer.clientWidth, chatContainer.clientHeight);
    });
  }

  function scheduleBarRepaint() {
    if (!live || !barScene || !barContainer || barRepaintRaf) return;
    barRepaintRaf = requestAnimationFrame(() => {
      barRepaintRaf = 0;
      if (!live || !barScene || !barContainer) return;
      barScene.repaint(barContainer.clientWidth, barContainer.clientHeight);
    });
  }

  /* ── exact runtime shapes matching each element's measured rect ──── */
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
  function opticsFor(el, role) {
    const r = el.getBoundingClientRect();
    const w = Math.max(1, r.width || 1);
    const h = Math.max(1, r.height || 1);
    const aspect = Math.min(w, h) / Math.max(w, h);
    const dark = isDarkTheme() || isDarkBubble(el, role);
    const isWide = role === 'dock' || role === 'hero-assistant' || role === 'hero-user' || aspect < 0.35;

    let refraction, dispersion, shadow, highlights;
    if (dark) {
      if (isWide) {
        refraction = Math.round(Math.max(46, Math.min(145, 280 * aspect)));
        dispersion = 6.0;
        shadow = 0.40;
        highlights = 0.78;
      } else {
        refraction = 148;
        dispersion = 6.5;
        shadow = 0.68;
        highlights = 0.95;
      }
    } else {
      // Light themes: restrained refraction & highlights prevent milky blow-out
      // and avoid medial-axis corner creases on wide bars.
      if (isWide) {
        refraction = Math.round(Math.max(32, Math.min(96, 195 * aspect)));
        dispersion = 4.6;
        shadow = 0.18;
        highlights = 0.36;
      } else {
        refraction = 104;
        dispersion = 5.2;
        shadow = 0.34;
        highlights = 0.58;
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
  async function buildSurface(container, paint, isBar) {
    container.classList.add('goop-orb-surface');
    const canvas = document.createElement('canvas');
    container.insertBefore(canvas, container.firstChild);
    const anchor = document.createElement('div');
    anchor.className = 'goop-orb-scene-content glassen-anchor';
    anchor.setAttribute('aria-hidden', 'true');
    container.appendChild(anchor);
    chromeEls.push(canvas, anchor);
    const scene = makeSceneSource(paint);
    if (isBar) { barScene = scene; barContainer = container; }
    else { chatScene = scene; chatContainer = container; }

    const surface = await G.createGlassSurface(canvas, {
      onError: (e) => console.error('[glassen] surface error', e),
    });
    surfaces.push(surface);
    mounts.push(surface.addContent(anchor, { source: scene.source }));

    const repaint = () => {
      if (isBar) scheduleBarRepaint();
      else scheduleChatRepaint();
    };
    scene.repaint(container.clientWidth, container.clientHeight);
    const ro = new ResizeObserver(repaint);
    ro.observe(container);
    observers.push(ro);
    return surface;
  }

  async function syncTrackedLens(rec) {
    if (!live || !document.contains(rec.el) || !document.contains(rec.slot)) return;
    const spec = measureShapeSpec(rec.el, rec.slot, rec.fallbackRadius);
    if (!spec) return;
    const opt = opticsFor(rec.el, rec.role);
    const oKey = opticsKey(opt);
    const shapeChanged = spec.key !== rec.shapeKey;
    const opticsChanged = oKey !== rec.opticsKey;
    if (!shapeChanged && !opticsChanged) return;

    const shape = shapeChanged ? await shapeFromSpec(spec) : undefined;
    if (!live || !tracked.has(rec.el)) return;

    const patch = {};
    if (shapeChanged && shape) {
      patch.shape = shape;
      rec.shapeKey = spec.key;
    }
    if (opticsChanged) {
      Object.assign(patch, opt);
      rec.opticsKey = oKey;
    }
    if (Object.keys(patch).length > 0) {
      rec.mount.update(patch);
    }
    if (rec.isBar) scheduleBarRepaint();
    else scheduleChatRepaint();
  }

  async function mountLens(surface, el, { role, zIndex, interactive = false, fallbackRadius = 12, isBar = false }) {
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
    const opt = opticsFor(el, role);
    const m = surface.add(slot, {
      ...opt,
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
      role,
      zIndex,
      interactive,
      fallbackRadius,
      isBar,
      shapeKey: spec ? spec.key : null,
      opticsKey: opticsKey(opt),
      resizeTimer: 0,
    };
    tracked.set(el, rec);

    const ro = new ResizeObserver(() => {
      if (!live || !tracked.has(el)) return;
      if (isBar) scheduleBarRepaint();
      else scheduleChatRepaint();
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

  /* ── hero bubbles: last few visible bubbles in the open thread ───── */
  function refreshHeroes() {
    if (!live || !chatSurface) return;
    const chat = $('#chat');
    const scroll = $('#chat-scroll');
    if (!chat || !scroll) return;
    const sr = scroll.getBoundingClientRect();

    const bubbles = $$('.bubble', chat).filter((b) => {
      const r = b.getBoundingClientRect();
      if (r.width < 120 || r.height <= 0 || r.height > HERO_MAX_HEIGHT) return false;
      // Only mount bubbles that intersect the visible scroll viewport so
      // off-screen bubbles never draw behind the composer dock.
      return r.bottom > sr.top + 4 && r.top < sr.bottom - 4;
    });

    const want = new Set(bubbles.slice(-HERO_MAX));
    let changed = false;

    for (const el of Array.from(heroMounted.keys())) {
      if (!want.has(el) || !document.contains(el)) {
        unmountLens(el);
        heroMounted.delete(el);
        changed = true;
      }
    }

    for (const b of want) {
      if (heroMounted.has(b)) continue;
      // Add hero class before measuring so assistant bubble padding/radius is
      // included in the measured rect and SDF shape.
      b.classList.add('glassen-hero');
      const role = b.closest('.msg-row.user') ? 'hero-user' : 'hero-assistant';
      heroMounted.set(b, null);
      mountLens(chatSurface, b, {
        role,
        zIndex: 1,
        interactive: false,
        fallbackRadius: 14,
        isBar: false,
      }).then((rec) => {
        if (!live || !heroMounted.has(b) || !rec) {
          if (rec) unmountLens(b);
          else b.classList.remove('glassen-hero', 'glassen-host', 'goop-orb', 'glassen-lens');
          heroMounted.delete(b);
          return;
        }
        heroMounted.set(b, rec);
        scheduleChatRepaint();
      });
      changed = true;
    }

    if (changed) scheduleChatRepaint();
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
        if (heroMounted.size > 0) scheduleChatRepaint();
        clearTimeout(heroTimer);
        heroTimer = setTimeout(refreshHeroes, 180);
      };
      scroll.addEventListener('scroll', onScroll, { passive: true });
      listeners.push(() => scroll.removeEventListener('scroll', onScroll));
    }
    if (pane) {
      const paneObs = new MutationObserver(() => {
        scheduleChatRepaint();
        clearTimeout(heroTimer);
        heroTimer = setTimeout(refreshHeroes, 120);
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
    if (chatRepaintRaf) { cancelAnimationFrame(chatRepaintRaf); chatRepaintRaf = 0; }
    if (barRepaintRaf) { cancelAnimationFrame(barRepaintRaf); barRepaintRaf = 0; }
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
    chatSurface = null;
    chatScene = null;
    barScene = null;
    chatContainer = null;
    barContainer = null;
  }

  async function init() {
    if (live || !enabled) return;
    try {
      G = window.__glassen;
      if (!G) throw new Error('glassen bundle not loaded');
      if (!document.createElement('canvas').getContext('webgl2')) {
        throw new Error('WebGL 2 unavailable in this renderer');
      }
      await G.initGlass(G.wasmBytes);

      /* chat surface: dock + composer buttons + hero bubbles */
      const pane = $('#chat-pane');
      if (!pane) throw new Error('#chat-pane not found');
      chatSurface = await buildSurface(pane, paintChatScene, false);

      const card = $('#composer-card');
      await mountLens(chatSurface, card, {
        role: 'dock',
        zIndex: 2,
        interactive: true,
        fallbackRadius: 16,
        isBar: false,
      });
      await mountLens(chatSurface, $('#attach-btn'), {
        role: 'button',
        zIndex: 3,
        interactive: false,
        fallbackRadius: 14,
        isBar: false,
      });
      await mountLens(chatSurface, $('#send'), {
        role: 'send',
        zIndex: 3,
        interactive: false,
        fallbackRadius: 17,
        isBar: false,
      });
      await mountLens(chatSurface, $('#composer-effort-pill'), {
        role: 'pill',
        zIndex: 3,
        interactive: false,
        fallbackRadius: 12,
        isBar: false,
      });

      /* header surface: topbar pills */
      const bar = $('.topbar');
      if (bar) {
        const barSurface = await buildSurface(bar, paintBarScene, true);
        for (const sel of ['#scope-pill', '#condition-pill', '#audit-seal-pill', '#auto-exec-btn']) {
          const el = $(sel);
          if (!el) continue;
          await mountLens(barSurface, el, {
            role: 'pill',
            zIndex: 2,
            interactive: false,
            fallbackRadius: 14,
            isBar: true,
          });
          // Repaint topbar backing when active/scope/state classes change.
          const attrObs = new MutationObserver(scheduleBarRepaint);
          attrObs.observe(el, { attributes: true, attributeFilter: ['class', 'data-scope'] });
          observers.push(attrObs);
        }
      }

      // Repaint chat scene if send button enters/exits streaming state.
      const sendEl = $('#send');
      if (sendEl) {
        const sendObs = new MutationObserver(scheduleChatRepaint);
        sendObs.observe(sendEl, { attributes: true, attributeFilter: ['class'] });
        observers.push(sendObs);
      }

      document.body.classList.add('glassen-on');
      live = true;
      // Repaint scenes now that all lenses are registered & glassen-on styles apply.
      scheduleChatRepaint();
      scheduleBarRepaint();
      startHeroWatch();
      console.log(`[glassen] init ok — ${mounts.length} mounts on 2 surfaces (dock, composer buttons, header pills, hero bubbles)`);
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
