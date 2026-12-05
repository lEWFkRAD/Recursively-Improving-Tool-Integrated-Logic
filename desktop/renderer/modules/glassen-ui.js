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
     · hero chat bubbles            (the last 3 .bubble in the open thread)

   Pixels: a glassen lens never captures the page behind it, so each
   surface is fed a painted canvas that reproduces the app's own backdrop
   (theme --bg, the composer dock's fade gradient, the topbar hairline),
   repainted on resize; theme changes rebuild the layer. glassen/dom was
   evaluated and rejected for this app: its adapter re-captures on every
   DOM mutation in the target subtree (a built-in MutationObserver), which
   storms during token streaming, and it cannot exclude the lens elements
   themselves from the snapshot.

   Off switch: Settings → "Elastic glass (Glassen)" (desktop pref
   `glassenUi`, via main/preload) or MODESTY_GLASS=0 in the environment.
   Default on. Any init failure leaves the stock CSS look untouched.
   ──────────────────────────────────────────────────────────────────────── */
(() => {
  const LIGHT_THEMES = new Set(['daylight', 'nocturne-paper', 'glassos-light', 'instrument']);
  const HERO_MAX = 3;
  const HERO_MAX_HEIGHT = 420;

  let G = null;
  let enabled = false;
  let live = false;
  let baseOpts = { appearance: 'dark' };
  let chatSurface = null;
  let mounts = [];
  let surfaces = [];
  let chromeEls = [];
  let shapeObjs = [];
  let shapeCache = new Map();
  let observers = [];
  let heroMounted = new Map();
  let heroObserver = null;
  let heroTimer = null;
  let themeTimer = null;

  const $ = (sel, root) => (root || document).querySelector(sel);
  const $$ = (sel, root) => Array.from((root || document).querySelectorAll(sel));
  const isDarkTheme = () => !LIGHT_THEMES.has(document.body.getAttribute('data-theme') || 'rack');
  const cssVar = (name) => getComputedStyle(document.body).getPropertyValue(name).trim();

  /* ── painted backdrop scenes ─────────────────────────────────────── */
  function makeSceneSource(paint) {
    const canvas = document.createElement('canvas');
    const state = { version: 0 };
    return {
      source: { sample: () => ({ image: canvas, version: state.version }) },
      repaint(w, h) { paint(canvas, w, h); state.version++; },
    };
  }

  function paintChatScene(canvas, w, h) {
    if (!w || !h) return;
    const dpr = Math.min(window.devicePixelRatio || 1, 2);
    const W = Math.round(w * dpr), H = Math.round(h * dpr);
    if (canvas.width !== W || canvas.height !== H) { canvas.width = W; canvas.height = H; }
    const c = canvas.getContext('2d');
    c.setTransform(dpr, 0, 0, dpr, 0, 0);
    const scroll = $('#chat-scroll');
    const scrollBg = scroll ? getComputedStyle(scroll).backgroundColor : '';
    const bg = (scrollBg && scrollBg !== 'transparent' && scrollBg !== 'rgba(0, 0, 0, 0)')
      ? scrollBg : (cssVar('--bg') || '#1a1c1e');
    c.fillStyle = bg;
    c.fillRect(0, 0, w, h);
    // The composer dock's fade gradient, at the dock's real position
    // (the dock's own CSS background is neutralised while glass is on).
    const pane = $('#chat-pane');
    const dock = $('.composer-dock');
    if (pane && dock) {
      const pr = pane.getBoundingClientRect();
      const dr = dock.getBoundingClientRect();
      const y = dr.top - pr.top;
      if (dr.height > 0 && y < h) {
        const g = c.createLinearGradient(0, y, 0, y + dr.height);
        g.addColorStop(0, 'rgba(0,0,0,0)');
        g.addColorStop(0.25, bg);
        g.addColorStop(1, bg);
        c.fillStyle = g;
        c.fillRect(0, Math.max(0, y), w, dr.height);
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
    c.fillStyle = cssVar('--bg') || '#1a1c1e';
    c.fillRect(0, 0, w, h);
    c.fillStyle = cssVar('--border') || 'rgba(255,255,255,0.08)';
    c.fillRect(0, h - 1, w, 1);
  }

  /* ── shapes: wide elements need a rounded-rect band in the square
        lens field; the band's height fraction is the element's h/w ── */
  function pillPath(a, rUnits) {
    const half = Math.max(6, Math.min(50, a * 100));
    const y0 = 100 - half, y1 = 100 + half;
    const r = Math.max(2, Math.min(half, rUnits));
    const x0 = 3, x1 = 197;
    return `M${x0 + r} ${y0} H${x1 - r} Q${x1} ${y0} ${x1} ${y0 + r} V${y1 - r} ` +
      `Q${x1} ${y1} ${x1 - r} ${y1} H${x0 + r} Q${x0} ${y1} ${x0} ${y1 - r} V${y0 + r} ` +
      `Q${x0} ${y0} ${x0 + r} ${y0} Z`;
  }

  function shapeFor(el, cssRadiusPx) {
    const r = el.getBoundingClientRect();
    if (!r.width || !r.height) return Promise.resolve(null);
    const a = r.height / r.width;
    if (a >= 0.85) return Promise.resolve(null); // near-square: default orb
    const rUnits = cssRadiusPx ? (cssRadiusPx / r.width) * 200 : 100 * a;
    const key = `${(Math.round(a * 50) / 50).toFixed(2)}:${Math.round(rUnits)}`;
    if (!shapeCache.has(key)) {
      const p = G.createPathShape(pillPath(parseFloat(key), Math.round(rUnits)), { viewBox: [0, 0, 200, 200] })
        .then((s) => { shapeObjs.push(s); return s; })
        .catch(() => null);
      shapeCache.set(key, p);
    }
    return shapeCache.get(key);
  }

  function cssRadius(el, fallback) {
    const v = parseFloat(getComputedStyle(el).borderTopLeftRadius);
    return Number.isFinite(v) && v > 0 ? v : fallback;
  }

  /* ── surface construction ────────────────────────────────────────── */
  async function buildSurface(container, paint) {
    container.classList.add('goop-orb-surface');
    const canvas = document.createElement('canvas');
    container.insertBefore(canvas, container.firstChild);
    const anchor = document.createElement('div');
    anchor.className = 'goop-orb-scene-content glassen-anchor';
    anchor.setAttribute('aria-hidden', 'true');
    container.appendChild(anchor);
    chromeEls.push(canvas, anchor);
    const scene = makeSceneSource(paint);
    const surface = await G.createGlassSurface(canvas, {
      onError: (e) => console.error('[glassen] surface error', e),
    });
    surfaces.push(surface);
    mounts.push(surface.addContent(anchor, { source: scene.source }));
    const repaint = () => scene.repaint(container.clientWidth, container.clientHeight);
    repaint();
    const ro = new ResizeObserver(repaint);
    ro.observe(container);
    observers.push(ro);
    return surface;
  }

  function mountLens(surface, el, opts) {
    if (!el || !surface) return null;
    el.classList.add('goop-orb', 'glassen-lens');
    const m = surface.add(el, opts);
    mounts.push(m);
    return m;
  }

  /* ── hero bubbles: last few completed bubbles in the open thread ── */
  function refreshHeroes() {
    if (!live || !chatSurface) return;
    const chat = $('#chat');
    if (!chat) return;
    const bubbles = $$('.bubble', chat).filter((b) => {
      const r = b.getBoundingClientRect();
      return r.width >= 120 && r.height > 0 && r.height <= HERO_MAX_HEIGHT;
    });
    const want = new Set(bubbles.slice(-HERO_MAX));
    for (const [el, m] of Array.from(heroMounted)) {
      if (!want.has(el) || !document.contains(el)) {
        try { m.destroy(); } catch { /* already gone */ }
        const i = mounts.indexOf(m); if (i >= 0) mounts.splice(i, 1);
        heroMounted.delete(el);
        el.classList.remove('glassen-hero', 'goop-orb', 'glassen-lens');
      }
    }
    for (const b of want) {
      if (heroMounted.has(b)) continue;
      b.classList.add('glassen-hero', 'goop-orb', 'glassen-lens');
      shapeFor(b, cssRadius(b, 16)).then((shape) => {
        if (!live || !chatSurface || !document.contains(b) || heroMounted.has(b)) {
          if (!heroMounted.has(b)) b.classList.remove('glassen-hero', 'goop-orb', 'glassen-lens');
          return;
        }
        const m = chatSurface.add(b, { ...baseOpts, shape: shape || undefined, zIndex: 1 });
        mounts.push(m);
        heroMounted.set(b, m);
      });
    }
  }

  function startHeroWatch() {
    const chat = $('#chat');
    if (!chat) return;
    heroObserver = new MutationObserver(() => {
      clearTimeout(heroTimer);
      heroTimer = setTimeout(refreshHeroes, 600);
    });
    heroObserver.observe(chat, { childList: true, subtree: true });
    refreshHeroes();
  }

  /* ── lifecycle ───────────────────────────────────────────────────── */
  function teardown() {
    live = false;
    if (heroObserver) { heroObserver.disconnect(); heroObserver = null; }
    clearTimeout(heroTimer);
    for (const m of mounts.splice(0)) { try { m.destroy(); } catch { /* already gone */ } }
    heroMounted.clear();
    for (const s of surfaces.splice(0)) { try { s.destroy(); } catch { /* already gone */ } }
    for (const s of shapeObjs.splice(0)) { try { s.destroy(); } catch { /* already gone */ } }
    shapeCache.clear();
    for (const o of observers.splice(0)) { try { o.disconnect(); } catch { /* already gone */ } }
    for (const el of chromeEls.splice(0)) { el.remove(); }
    $$('.glassen-lens').forEach((el) => el.classList.remove('goop-orb', 'glassen-lens', 'glassen-hero'));
    $$('.goop-orb-surface').forEach((el) => el.classList.remove('goop-orb-surface'));
    document.body.classList.remove('glassen-on');
    chatSurface = null;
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
      const dark = isDarkTheme();
      const defs = await G.glassDefaults(dark).catch(() => null);
      baseOpts = { appearance: dark ? 'dark' : 'light' };
      if (defs) {
        Object.assign(baseOpts, {
          refraction: defs.refraction,
          dispersion: defs.dispersion,
          shadow: defs.shadow,
          highlights: defs.highlights,
        });
      }

      /* chat surface: dock + composer buttons + hero bubbles */
      const pane = $('#chat-pane');
      if (!pane) throw new Error('#chat-pane not found');
      chatSurface = await buildSurface(pane, paintChatScene);

      const card = $('#composer-card');
      const dockShape = card ? await shapeFor(card, cssRadius(card, 18)) : null;
      mountLens(chatSurface, card, {
        ...baseOpts,
        shape: dockShape || undefined,
        zIndex: 3,
        refraction: defs ? defs.refraction * 1.25 : undefined,
      });
      mountLens(chatSurface, $('#attach-btn'), { ...baseOpts, zIndex: 3, interactive: false });
      mountLens(chatSurface, $('#send'), { ...baseOpts, zIndex: 3, interactive: false });
      const effort = $('#composer-effort-pill');
      const effortShape = effort ? await shapeFor(effort, effort.getBoundingClientRect().height / 2) : null;
      mountLens(chatSurface, effort, { ...baseOpts, shape: effortShape || undefined, zIndex: 3, interactive: false });

      /* header surface: topbar pills */
      const bar = $('.topbar');
      if (bar) {
        const barSurface = await buildSurface(bar, paintBarScene);
        for (const sel of ['#scope-pill', '#condition-pill', '#audit-seal-pill', '#auto-exec-btn']) {
          const el = $(sel);
          if (!el) continue;
          const s = await shapeFor(el, el.getBoundingClientRect().height / 2);
          mountLens(barSurface, el, { ...baseOpts, shape: s || undefined, zIndex: 2, interactive: false });
        }
      }

      document.body.classList.add('glassen-on');
      live = true;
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
      themeTimer = setTimeout(() => { teardown(); init(); }, 200);
    }).observe(document.body, { attributes: true, attributeFilter: ['data-theme'] });

    window.addEventListener('pagehide', teardown);
  }

  boot();
})();
