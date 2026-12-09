'use strict';
/* ── Luminous Closed-Loop Spiral Particle Icon (Modesty Desktop GUI) ─────────
   Zero-dependency Canvas2D ambient idle & activity icon wired into:
     · #spiral-empty-vessel  — 76px living centerpiece in the empty chat state
     · #spiral-topbar-orb    — 24px always-visible topbar idle/thinking badge
     · .reasoning-panel.thinking .reason-pulse — live 18px thinking spiral
     · Settings → Appearance (#set-spiral-style, #set-spiral-palette)
   Uses a single shared rAF loop with automatic visibility culling, reduced-
   motion static rendering, and live body[data-sys-state] tempo reactivity.
   ──────────────────────────────────────────────────────────────────────── */
(() => {
  const LS_STYLE = 'modesty_spiral_style';
  const LS_PALETTE = 'modesty_spiral_palette';

  const VALID_STYLES = new Set(['silk', 'crystal', 'lumen', 'off']);
  const VALID_PALETTES = new Set(['lagoon', 'moonstone', 'gilded']);

  const PALETTES = {
    lagoon: {
      railBack:  [34, 128, 124],
      railMid:   [64, 208, 178],
      railFront: [164, 248, 224],
      railGlow:  [72, 228, 192],
      dropSpec:  [242, 252, 255],
      dropLight: [148, 228, 255],
      dropMid:   [66, 160, 248],
      dropDeep:  [26, 78, 188],
      dropGlow:  [96, 198, 255],
      riserRim:  [192, 246, 248],
      riserTint: [120, 232, 212],
      coreTint:  [118, 234, 216],
      poolTop:   [72, 178, 250],
      poolDeep:  [20, 56, 138],
      crownGlow: [152, 232, 255]
    },
    moonstone: {
      railBack:  [104, 124, 158],
      railMid:   [176, 196, 226],
      railFront: [240, 246, 255],
      railGlow:  [186, 212, 248],
      dropSpec:  [255, 255, 255],
      dropLight: [226, 240, 255],
      dropMid:   [148, 184, 236],
      dropDeep:  [68, 96, 156],
      dropGlow:  [184, 214, 255],
      riserRim:  [234, 244, 255],
      riserTint: [192, 214, 246],
      coreTint:  [198, 218, 248],
      poolTop:   [164, 198, 246],
      poolDeep:  [42, 62, 108],
      crownGlow: [224, 238, 255]
    },
    gilded: {
      railBack:  [146, 104, 58],
      railMid:   [228, 178, 102],
      railFront: [255, 236, 184],
      railGlow:  [244, 194, 108],
      dropSpec:  [255, 252, 242],
      dropLight: [255, 230, 172],
      dropMid:   [238, 168, 72],
      dropDeep:  [146, 78, 26],
      dropGlow:  [252, 204, 114],
      riserRim:  [255, 242, 206],
      riserTint: [246, 206, 138],
      coreTint:  [244, 202, 128],
      poolTop:   [236, 174, 86],
      poolDeep:  [96, 52, 20],
      crownGlow: [255, 232, 174]
    }
  };

  // Normalized 0..100 geometry (2.5 symmetric amphora turns, C0-continuous poles)
  const CX = 50;
  const Y_TOP = 16.2;
  const Y_BOT = 84.8;
  const R_MAX = 22.0;
  const TURNS = 2.5;
  const THETA_0 = 0;
  const TILT = 0.21;
  const PERSP = 0.0082;
  const CORE_FRAC = 0.27;
  const LOOP_PERIOD = 8.4;

  const rgba = (rgb, a) => `rgba(${rgb[0]}, ${rgb[1]}, ${rgb[2]}, ${a.toFixed(4)})`;
  const mixRgb = (a, b, t) => [
    Math.round(a[0] + (b[0] - a[0]) * t),
    Math.round(a[1] + (b[1] - a[1]) * t),
    Math.round(a[2] + (b[2] - a[2]) * t)
  ];
  const clamp01 = (v) => (v < 0 ? 0 : v > 1 ? 1 : v);
  const smoothstep = (e0, e1, x) => {
    const t = clamp01((x - e0) / (e1 - e0));
    return t * t * (3 - 2 * t);
  };

  function helixRadius(s) {
    const entry = Math.sin(clamp01(s / 0.14) * Math.PI * 0.5);
    const exit = Math.sin(clamp01((1 - s) / 0.14) * Math.PI * 0.5);
    const body = 0.80 + 0.20 * Math.sin(Math.PI * (0.08 + 0.84 * s));
    return R_MAX * entry * exit * body;
  }

  function evalDescent(s) {
    const sc = clamp01(s);
    const theta = THETA_0 + sc * TURNS * Math.PI * 2;
    const r = helixRadius(sc);
    const x3 = Math.cos(theta) * r;
    const z3 = Math.sin(theta) * r;
    const persp = 1 / (1 - z3 * PERSP);
    const crest = -1.2 * Math.sin(clamp01(sc / 0.10) * Math.PI) * (1 - clamp01(sc / 0.10));
    const yBase = Y_TOP + (Y_BOT - Y_TOP) * (sc * 0.96 + 0.04 * (sc * sc)) + crest;
    return {
      x: CX + x3 * persp,
      y: yBase + z3 * TILT * persp,
      z: z3 / R_MAX,
      persp,
      r
    };
  }

  function evalDescentWithTangent(s) {
    const eps = 0.0025;
    const p0 = evalDescent(Math.max(0, s - eps));
    const p1 = evalDescent(Math.min(1, s + eps));
    const p = evalDescent(s);
    const dx = p1.x - p0.x;
    const dy = p1.y - p0.y;
    const len = Math.hypot(dx, dy) || 1;
    p.angle = Math.atan2(dy, dx);
    p.speedFactor = clamp01(len / 0.95);
    return p;
  }

  function evalCore(v, phaseSeed) {
    const vc = clamp01(v);
    const eased = vc - 0.055 * Math.sin(vc * Math.PI * 2);
    const y = Y_BOT - (Y_BOT - Y_TOP) * clamp01(eased);
    const envelope = Math.sin(vc * Math.PI);
    const swirlAngle = vc * Math.PI * 2.4 + phaseSeed;
    const amp = 1.15 * envelope * envelope;
    return {
      x: CX + Math.cos(swirlAngle) * amp,
      y,
      z: Math.sin(swirlAngle) * 0.08 * envelope,
      envelope,
      stretch: 1.04 + 0.18 * envelope
    };
  }

  function buildHalfTurns() {
    const startAngle = THETA_0;
    const endAngle = THETA_0 + TURNS * Math.PI * 2;
    const cuts = [0];
    const kMin = Math.ceil(startAngle / Math.PI);
    const kMax = Math.floor(endAngle / Math.PI);
    for (let k = kMin; k <= kMax; k++) {
      const s = (k * Math.PI - startAngle) / (endAngle - startAngle);
      if (s > 0.001 && s < 0.999) cuts.push(s);
    }
    cuts.push(1);

    const arcs = [];
    for (let i = 0; i < cuts.length - 1; i++) {
      const s0 = cuts[i];
      const s1 = cuts[i + 1];
      const midTheta = startAngle + ((s0 + s1) * 0.5) * (endAngle - startAngle);
      const isFront = Math.sin(midTheta) >= 0;
      const samples = 40;
      const pts = [];
      let minX = 100, maxX = 0, minY = 100, maxY = 0;
      for (let j = 0; j <= samples; j++) {
        const s = s0 + (s1 - s0) * (j / samples);
        const p = evalDescent(s);
        pts.push({ x: p.x, y: p.y, s, z: p.z });
        if (p.x < minX) minX = p.x;
        if (p.x > maxX) maxX = p.x;
        if (p.y < minY) minY = p.y;
        if (p.y > maxY) maxY = p.y;
      }
      arcs.push({ index: i, total: cuts.length - 1, s0, s1, isFront, pts, minX, maxX, minY, maxY });
    }
    return arcs;
  }

  const HELIX_ARCS = buildHalfTurns();

  // Persistent state
  function readPref(key, validSet, fallback) {
    try {
      const v = localStorage.getItem(key);
      if (v && validSet.has(v)) return v;
    } catch {}
    return fallback;
  }

  function writePref(key, value) {
    try {
      localStorage.setItem(key, value);
    } catch {}
  }

  let styleMode = readPref(LS_STYLE, VALID_STYLES, 'silk');
  let paletteKey = readPref(LS_PALETTE, VALID_PALETTES, 'lagoon');
  let reducedMotion = false;

  try {
    const mq = window.matchMedia?.('(prefers-reduced-motion: reduce)');
    if (mq) {
      reducedMotion = mq.matches;
      mq.addEventListener?.('change', (e) => {
        reducedMotion = e.matches;
        syncLoopState();
      });
    }
  } catch {}

  // Shared particle simulation (single update per frame for all mounted canvases)
  const PEARL_COUNT = 11;
  const pearls = [];
  for (let i = 0; i < PEARL_COUNT; i++) {
    pearls.push({
      baseU: i / PEARL_COUNT,
      radiusMul: 0.88 + ((i * 37) % 11) / 11 * 0.24,
      wobbleFreq: 0.42 + (i % 4) * 0.11,
      wobblePhase: i * 1.91,
      swirlSeed: i * 2.39996,
      prevU: i / PEARL_COUNT
    });
  }

  const transients = [];
  const pendingPulse = [];
  const ripples = [];
  const crownPulses = [];
  const motes = [];
  for (let i = 0; i < 14; i++) {
    motes.push({
      x: 24 + Math.random() * 52,
      y: 16 + Math.random() * 68,
      vx: (Math.random() - 0.5) * 0.7,
      vy: -(0.65 + Math.random() * 1.1),
      r: 0.22 + Math.random() * 0.34,
      phase: Math.random() * Math.PI * 2,
      kind: i % 3 === 0 ? 'rail' : 'drop'
    });
  }

  let simTime = 0;
  let currentSpeed = 0.82;
  let activeDroplets = [];
  let activeRisers = [];

  function addRipple(x, strength = 1.0) {
    if (ripples.length > 8) ripples.shift();
    ripples.push({
      x: CX + (x - CX) * 0.45,
      y: Y_BOT + 0.3,
      r: 1.8,
      maxR: (12.5 + Math.random() * 4.0) * strength,
      life: 1,
      strength
    });
  }

  function addCrownPulse(strength = 1.0) {
    if (crownPulses.length > 6) crownPulses.shift();
    crownPulses.push({ life: 1, strength });
  }

  function pulse() {
    if (styleMode === 'off') return;
    for (let k = 0; k < 3; k++) {
      pendingPulse.push({ delay: k * 0.12, seed: Math.random() * Math.PI * 2 });
    }
    addRipple(CX, 1.32);
    if (reducedMotion) {
      update(0.032);
      renderAll();
    }
  }

  function getSysState() {
    return document.body?.dataset?.sysState || 'normal';
  }

  function effectivePaletteFor(target) {
    const sysState = getSysState();
    if (target.kind === 'topbar' && sysState === 'alert') {
      return PALETTES.gilded;
    }
    return PALETTES[paletteKey] || PALETTES.lagoon;
  }

  function effectiveModeFor(target) {
    if (target.kind === 'reasoning') return 'lumen';
    return styleMode === 'off' ? 'silk' : styleMode;
  }

  function targetSpeed() {
    const s = getSysState();
    if (s === 'busy') return 1.62;
    if (s === 'alert') return 1.15;
    return 0.80;
  }

  function computeEffectiveU(pearl, t) {
    const raw = (pearl.baseU + t / LOOP_PERIOD) % 1;
    const drift = 0.012 * Math.sin(t * pearl.wobbleFreq + pearl.wobblePhase);
    return (raw + drift + 1) % 1;
  }

  function update(dt) {
    const goal = targetSpeed();
    // Smooth velocity transition between idle and busy states
    currentSpeed += (goal - currentSpeed) * Math.min(1, dt * 4.0);
    const sdt = dt * currentSpeed;
    simTime += sdt;

    for (let i = pendingPulse.length - 1; i >= 0; i--) {
      pendingPulse[i].delay -= sdt;
      if (pendingPulse[i].delay <= 0) {
        const item = pendingPulse.splice(i, 1)[0];
        transients.push({
          u: 0,
          speedMul: 1.28,
          radiusMul: 1.06,
          swirlSeed: item.seed,
          prevU: 0
        });
        addRipple(CX, 0.95);
      }
    }

    activeDroplets = [];
    activeRisers = [];

    for (const p of pearls) {
      const u = computeEffectiveU(p, simTime);
      if (p.prevU > 0.85 && u < 0.15) addRipple(CX, 0.92);
      if (p.prevU < CORE_FRAC && u >= CORE_FRAC) addCrownPulse(0.85);
      p.prevU = u;

      if (u < CORE_FRAC) {
        const v = u / CORE_FRAC;
        const pos = evalCore(v, p.swirlSeed);
        activeRisers.push({ ...pos, v, radiusMul: p.radiusMul, boost: 1.0 });
      } else {
        const s = (u - CORE_FRAC) / (1 - CORE_FRAC);
        const pos = evalDescentWithTangent(s);
        activeDroplets.push({ ...pos, s, radiusMul: p.radiusMul, boost: 1.0 });
      }
    }

    for (let i = transients.length - 1; i >= 0; i--) {
      const tr = transients[i];
      tr.prevU = tr.u;
      tr.u += (sdt / LOOP_PERIOD) * tr.speedMul;
      if (tr.prevU < CORE_FRAC && tr.u >= CORE_FRAC) addCrownPulse(1.15);
      if (tr.u >= 1) {
        addRipple(CX, 1.15);
        transients.splice(i, 1);
        continue;
      }
      if (tr.u < CORE_FRAC) {
        const v = tr.u / CORE_FRAC;
        const pos = evalCore(v, tr.swirlSeed);
        activeRisers.push({ ...pos, v, radiusMul: tr.radiusMul, boost: 1.25 });
      } else {
        const s = (tr.u - CORE_FRAC) / (1 - CORE_FRAC);
        const pos = evalDescentWithTangent(s);
        activeDroplets.push({ ...pos, s, radiusMul: tr.radiusMul, boost: 1.25 });
      }
    }

    activeDroplets.sort((a, b) => a.z - b.z);

    for (let i = ripples.length - 1; i >= 0; i--) {
      const r = ripples[i];
      r.life -= sdt * 0.72;
      if (r.life <= 0) {
        ripples.splice(i, 1);
      } else {
        const progress = 1 - r.life;
        const eased = 1 - Math.pow(1 - progress, 3);
        r.r = 1.6 + (r.maxR - 1.6) * eased;
      }
    }

    for (let i = crownPulses.length - 1; i >= 0; i--) {
      crownPulses[i].life -= sdt * 1.5;
      if (crownPulses[i].life <= 0) crownPulses.splice(i, 1);
    }

    for (const m of motes) {
      m.x += m.vx * sdt;
      m.y += m.vy * sdt;
      m.phase += 1.45 * sdt;
      if (m.y < 14) { m.y = 85; m.x = 24 + Math.random() * 52; }
      if (m.x < 20) m.x = 80;
      if (m.x > 80) m.x = 20;
    }
  }

  function drawHelixPass(ctx, pal, mode, isFront, opt) {
    const { strokeBoost } = opt;
    const isCrystal = mode === 'crystal';
    const isLumen = mode === 'lumen';

    const coreWidth = (isCrystal ? 1.55 : isLumen ? 1.15 : 0.92) * strokeBoost;
    const glowWidth = (isCrystal ? 3.8 : isLumen ? 4.4 : 3.1) * strokeBoost;

    const midAlpha = isCrystal ? 0.30 : isLumen ? 0.24 : 0.19;
    const poleAlpha = isFront
      ? (isCrystal ? 0.68 : isLumen ? 0.62 : 0.48)
      : (isCrystal ? 0.13 : isLumen ? 0.09 : 0.08);

    const glowMidA = isCrystal ? 0.09 : isLumen ? 0.14 : 0.075;
    const glowPoleA = isFront
      ? (isCrystal ? 0.20 : isLumen ? 0.28 : 0.17)
      : (isCrystal ? 0.04 : isLumen ? 0.05 : 0.03);

    const midColor = pal.railMid;
    const poleColor = isFront ? pal.railFront : pal.railBack;

    ctx.save();
    ctx.lineCap = 'round';
    ctx.lineJoin = 'round';

    for (const arc of HELIX_ARCS) {
      if (arc.isFront !== isFront) continue;

      const isFirst = arc.index === 0;
      const isLast = arc.index === arc.total - 1;
      let gradCore, gradGlow;

      if (isFirst) {
        gradCore = ctx.createLinearGradient(0, arc.minY, 0, arc.maxY);
        gradCore.addColorStop(0.00, rgba(poleColor, 0));
        gradCore.addColorStop(0.18, rgba(poleColor, poleAlpha * 0.42));
        gradCore.addColorStop(0.62, rgba(poleColor, poleAlpha * 0.96));
        gradCore.addColorStop(1.00, rgba(midColor, midAlpha));

        gradGlow = ctx.createLinearGradient(0, arc.minY, 0, arc.maxY);
        gradGlow.addColorStop(0.00, rgba(pal.railGlow, 0));
        gradGlow.addColorStop(0.60, rgba(pal.railGlow, glowPoleA * 0.92));
        gradGlow.addColorStop(1.00, rgba(pal.railGlow, glowMidA));
      } else if (isLast) {
        gradCore = ctx.createLinearGradient(0, arc.minY, 0, arc.maxY);
        gradCore.addColorStop(0.00, rgba(midColor, midAlpha));
        gradCore.addColorStop(0.42, rgba(poleColor, poleAlpha * 0.96));
        gradCore.addColorStop(0.84, rgba(poleColor, poleAlpha * 0.38));
        gradCore.addColorStop(1.00, rgba(poleColor, 0));

        gradGlow = ctx.createLinearGradient(0, arc.minY, 0, arc.maxY);
        gradGlow.addColorStop(0.00, rgba(pal.railGlow, glowMidA));
        gradGlow.addColorStop(0.44, rgba(pal.railGlow, glowPoleA * 0.92));
        gradGlow.addColorStop(1.00, rgba(pal.railGlow, 0));
      } else {
        gradCore = ctx.createLinearGradient(arc.minX, 0, arc.maxX, 0);
        gradCore.addColorStop(0.00, rgba(midColor, midAlpha));
        gradCore.addColorStop(0.24, rgba(mixRgb(midColor, poleColor, 0.65), midAlpha * 0.35 + poleAlpha * 0.65));
        gradCore.addColorStop(0.50, rgba(poleColor, poleAlpha));
        gradCore.addColorStop(0.76, rgba(mixRgb(midColor, poleColor, 0.65), midAlpha * 0.35 + poleAlpha * 0.65));
        gradCore.addColorStop(1.00, rgba(midColor, midAlpha));

        gradGlow = ctx.createLinearGradient(arc.minX, 0, arc.maxX, 0);
        gradGlow.addColorStop(0.00, rgba(pal.railGlow, glowMidA));
        gradGlow.addColorStop(0.50, rgba(pal.railGlow, glowPoleA));
        gradGlow.addColorStop(1.00, rgba(pal.railGlow, glowMidA));
      }

      ctx.beginPath();
      const pts = arc.pts;
      ctx.moveTo(pts[0].x, pts[0].y);
      for (let i = 1; i < pts.length; i++) {
        ctx.lineTo(pts[i].x, pts[i].y);
      }

      ctx.strokeStyle = gradGlow;
      ctx.lineWidth = glowWidth;
      ctx.stroke();

      ctx.strokeStyle = gradCore;
      ctx.lineWidth = coreWidth;
      ctx.stroke();

      if (isFront) {
        const specA = isCrystal ? 0.42 : 0.25;
        const specGrad = (isFirst || isLast)
          ? ctx.createLinearGradient(0, arc.minY, 0, arc.maxY)
          : ctx.createLinearGradient(arc.minX, 0, arc.maxX, 0);
        specGrad.addColorStop(0.0, 'rgba(255,255,255,0)');
        specGrad.addColorStop(0.5, `rgba(255,255,255,${specA})`);
        specGrad.addColorStop(1.0, 'rgba(255,255,255,0)');
        ctx.strokeStyle = specGrad;
        ctx.lineWidth = Math.max(0.32, coreWidth * 0.36);
        ctx.stroke();
      }
    }

    // Local refractive illumination beneath each passing droplet
    ctx.globalCompositeOperation = 'lighter';
    for (const d of activeDroplets) {
      if ((d.z >= 0) !== isFront) continue;
      if (d.s < 0.04 || d.s > 0.96) continue;

      const depthFactor = 0.35 + 0.65 * clamp01((d.z + 1) * 0.5);
      const sStart = Math.max(0.02, d.s - 0.052);
      const sEnd = Math.min(0.98, d.s + 0.022);
      const steps = 12;

      const lightGrad = ctx.createRadialGradient(d.x, d.y, 0.3, d.x, d.y, 10.5);
      lightGrad.addColorStop(0.0, rgba(pal.railFront, 0.48 * depthFactor * d.boost));
      lightGrad.addColorStop(0.45, rgba(pal.railGlow, 0.20 * depthFactor * d.boost));
      lightGrad.addColorStop(1.0, rgba(pal.railGlow, 0));

      ctx.beginPath();
      let started = false;
      for (let i = 0; i <= steps; i++) {
        const s = sStart + (sEnd - sStart) * (i / steps);
        const pt = evalDescent(s);
        if ((pt.z >= 0) !== isFront) {
          started = false;
          continue;
        }
        if (!started) {
          ctx.moveTo(pt.x, pt.y);
          started = true;
        } else {
          ctx.lineTo(pt.x, pt.y);
        }
      }
      ctx.strokeStyle = lightGrad;
      ctx.lineWidth = coreWidth * 1.45;
      ctx.stroke();
    }

    ctx.restore();
  }

  function drawDropletWake(ctx, pal, mode, d, isFront, opt) {
    const busyBoost = getSysState() === 'busy' ? 1.25 : 1.0;
    const tailLen = (mode === 'lumen' ? 0.088 : mode === 'crystal' ? 0.048 : 0.064) * (1 - opt.smallBoost * 0.28) * busyBoost;
    const segs = opt.smallBoost > 0.6 ? 8 : 14;
    const baseR = (1.18 * d.radiusMul * opt.dropBoost) * (0.76 + 0.26 * ((d.z + 1) * 0.5));
    const depthAlpha = (0.34 + 0.66 * clamp01((d.z + 1) * 0.5)) * (mode === 'lumen' ? 0.72 : 0.50) * d.boost;

    ctx.save();
    ctx.globalCompositeOperation = 'lighter';
    ctx.lineCap = 'round';

    for (let i = 0; i < segs; i++) {
      const f0 = i / segs;
      const f1 = (i + 1) / segs;
      const s0 = d.s - f0 * tailLen;
      const s1 = d.s - f1 * tailLen;
      if (s1 < 0.005) break;

      const p0 = evalDescent(s0);
      const p1 = evalDescent(s1);
      if (((p0.z + p1.z) * 0.5 >= 0) !== isFront) continue;

      const fade = Math.pow(1 - f0, 1.9);
      const w = Math.max(0.24, baseR * 0.85 * Math.pow(1 - f0, 1.15));
      const tint = mixRgb(pal.dropGlow, pal.railGlow, f0 * 0.45);

      ctx.strokeStyle = rgba(tint, depthAlpha * fade);
      ctx.lineWidth = w;
      ctx.beginPath();
      ctx.moveTo(p0.x, p0.y);
      ctx.lineTo(p1.x, p1.y);
      ctx.stroke();
    }

    ctx.restore();
  }

  function drawDroplet(ctx, pal, mode, d, opt) {
    const depth = clamp01((d.z + 1) * 0.5);
    const poleFade = smoothstep(0.0, 0.04, d.s) * smoothstep(1.0, 0.94, d.s);
    const scale = (0.72 + 0.34 * depth) * (0.82 + 0.18 * poleFade);
    const r = 1.65 * d.radiusMul * scale * opt.dropBoost;
    const alpha = (0.48 + 0.52 * depth) * (0.35 + 0.65 * poleFade);

    const stretch = 1.0 + 0.24 * d.speedFactor;
    const sx = stretch;
    const sy = 1 / Math.sqrt(stretch);

    ctx.save();
    ctx.translate(d.x, d.y);

    ctx.save();
    ctx.globalCompositeOperation = 'lighter';
    const haloR = r * (mode === 'lumen' ? 3.2 : 2.55);
    const glow = ctx.createRadialGradient(0, 0, r * 0.15, 0, 0, haloR);
    glow.addColorStop(0.0, rgba(pal.dropGlow, (mode === 'lumen' ? 0.52 : 0.36) * alpha * d.boost));
    glow.addColorStop(0.42, rgba(pal.dropMid, 0.14 * alpha * d.boost));
    glow.addColorStop(1.0, rgba(pal.dropDeep, 0));
    ctx.fillStyle = glow;
    ctx.beginPath();
    ctx.arc(0, 0, haloR, 0, Math.PI * 2);
    ctx.fill();
    ctx.restore();

    ctx.rotate(d.angle);
    ctx.scale(sx, sy);

    const body = ctx.createRadialGradient(-r * 0.28, -r * 0.30, r * 0.06, 0, 0, r);
    body.addColorStop(0.0, rgba(pal.dropSpec, 0.98 * alpha));
    body.addColorStop(0.26, rgba(pal.dropLight, 0.95 * alpha));
    body.addColorStop(0.68, rgba(pal.dropMid, 0.92 * alpha));
    body.addColorStop(1.0, rgba(pal.dropDeep, 0.88 * alpha));
    ctx.fillStyle = body;
    ctx.beginPath();
    ctx.arc(0, 0, r, 0, Math.PI * 2);
    ctx.fill();

    ctx.fillStyle = rgba(pal.railFront, 0.42 * alpha);
    ctx.beginPath();
    ctx.arc(r * 0.24, r * 0.24, r * 0.48, 0, Math.PI * 2);
    ctx.fill();

    const innerTint = ctx.createRadialGradient(0, 0, 0, 0, 0, r * 0.82);
    innerTint.addColorStop(0, rgba(pal.dropMid, 0.28 * alpha));
    innerTint.addColorStop(1, rgba(pal.dropMid, 0));
    ctx.fillStyle = innerTint;
    ctx.beginPath();
    ctx.arc(0, 0, r * 0.82, 0, Math.PI * 2);
    ctx.fill();

    ctx.restore();

    ctx.save();
    ctx.translate(d.x, d.y);
    ctx.fillStyle = rgba(pal.dropSpec, 0.94 * alpha);
    ctx.beginPath();
    ctx.ellipse(-r * 0.32, -r * 0.34, r * 0.30, r * 0.18, -0.55, 0, Math.PI * 2);
    ctx.fill();
    ctx.restore();
  }

  function drawCoreChannel(ctx, pal, mode, opt) {
    const isCrystal = mode === 'crystal';
    ctx.save();

    if (isCrystal) {
      const tubeW = 3.2 + opt.smallBoost * 0.6;
      const left = CX - tubeW * 0.5;
      const fillG = ctx.createLinearGradient(left, 0, left + tubeW, 0);
      fillG.addColorStop(0.0, rgba(pal.coreTint, 0.14));
      fillG.addColorStop(0.32, 'rgba(255, 255, 255, 0.08)');
      fillG.addColorStop(0.55, 'rgba(8, 16, 32, 0.14)');
      fillG.addColorStop(1.0, rgba(pal.coreTint, 0.16));

      ctx.fillStyle = fillG;
      ctx.beginPath();
      ctx.roundRect(left, Y_TOP + 2, tubeW, Y_BOT - Y_TOP - 4, tubeW * 0.5);
      ctx.fill();

      const edgeG = ctx.createLinearGradient(0, Y_TOP + 2, 0, Y_BOT - 2);
      edgeG.addColorStop(0.0, rgba(pal.riserRim, 0));
      edgeG.addColorStop(0.14, rgba(pal.riserRim, 0.34));
      edgeG.addColorStop(0.86, rgba(pal.riserRim, 0.28));
      edgeG.addColorStop(1.0, rgba(pal.riserRim, 0));

      ctx.strokeStyle = edgeG;
      ctx.lineWidth = 0.42 * opt.strokeBoost;
      ctx.beginPath();
      ctx.moveTo(left + 0.35, Y_TOP + 3);
      ctx.lineTo(left + 0.35, Y_BOT - 3);
      ctx.moveTo(left + tubeW - 0.35, Y_TOP + 3);
      ctx.lineTo(left + tubeW - 0.35, Y_BOT - 3);
      ctx.stroke();
    } else {
      const axisG = ctx.createLinearGradient(0, Y_TOP, 0, Y_BOT);
      axisG.addColorStop(0.0, rgba(pal.coreTint, 0));
      axisG.addColorStop(0.16, rgba(pal.coreTint, mode === 'lumen' ? 0.24 : 0.15));
      axisG.addColorStop(0.50, rgba(pal.coreTint, mode === 'lumen' ? 0.28 : 0.18));
      axisG.addColorStop(0.84, rgba(pal.coreTint, mode === 'lumen' ? 0.22 : 0.14));
      axisG.addColorStop(1.0, rgba(pal.coreTint, 0));

      ctx.strokeStyle = axisG;
      ctx.lineWidth = (mode === 'lumen' ? 1.0 : 0.7) * opt.strokeBoost;
      ctx.lineCap = 'round';
      ctx.beginPath();
      ctx.moveTo(CX, Y_TOP + 1);
      ctx.lineTo(CX, Y_BOT - 1);
      ctx.stroke();

      const veilG = ctx.createLinearGradient(0, Y_TOP, 0, Y_BOT);
      veilG.addColorStop(0.0, rgba(pal.coreTint, 0));
      veilG.addColorStop(0.5, rgba(pal.coreTint, mode === 'lumen' ? 0.085 : 0.055));
      veilG.addColorStop(1.0, rgba(pal.coreTint, 0));
      ctx.strokeStyle = veilG;
      ctx.lineWidth = 3.8 * opt.strokeBoost;
      ctx.stroke();
    }

    ctx.globalCompositeOperation = 'lighter';
    for (const b of activeRisers) {
      const env = smoothstep(0.0, 0.12, b.v) * smoothstep(1.0, 0.88, b.v);
      const halo = ctx.createRadialGradient(b.x, b.y, 0.2, b.x, b.y, 6.5);
      halo.addColorStop(0.0, rgba(pal.coreTint, 0.22 * env * b.boost));
      halo.addColorStop(1.0, rgba(pal.coreTint, 0));
      ctx.fillStyle = halo;
      ctx.beginPath();
      ctx.arc(b.x, b.y, 6.5, 0, Math.PI * 2);
      ctx.fill();
    }

    ctx.restore();
  }

  function drawRiser(ctx, pal, b, opt) {
    const fadeIn = smoothstep(0.0, 0.11, b.v);
    const condense = smoothstep(0.84, 1.0, b.v);
    const r = (0.76 + 0.52 * b.v) * b.radiusMul * opt.riserBoost * (0.65 + 0.35 * fadeIn);
    const alpha = fadeIn * (0.86 + 0.14 * condense);

    ctx.save();
    ctx.save();
    ctx.globalCompositeOperation = 'lighter';
    const wakeLen = 5.5 + 3.5 * b.envelope;
    const wakeG = ctx.createLinearGradient(b.x, b.y, b.x, b.y + wakeLen);
    wakeG.addColorStop(0.0, rgba(pal.riserRim, 0.32 * alpha * b.boost));
    wakeG.addColorStop(1.0, rgba(pal.riserTint, 0));
    ctx.strokeStyle = wakeG;
    ctx.lineWidth = Math.max(0.32, r * 0.58);
    ctx.lineCap = 'round';
    ctx.beginPath();
    ctx.moveTo(b.x, b.y + r * 0.4);
    ctx.lineTo(b.x, b.y + wakeLen);
    ctx.stroke();

    const glow = ctx.createRadialGradient(b.x, b.y, 0.1, b.x, b.y, r * 3.1);
    glow.addColorStop(0.0, rgba(pal.riserTint, 0.40 * alpha * b.boost));
    glow.addColorStop(0.5, rgba(pal.dropGlow, 0.14 * alpha * b.boost));
    glow.addColorStop(1.0, rgba(pal.dropDeep, 0));
    ctx.fillStyle = glow;
    ctx.beginPath();
    ctx.arc(b.x, b.y, r * 3.1, 0, Math.PI * 2);
    ctx.fill();
    ctx.restore();

    ctx.translate(b.x, b.y);
    ctx.scale(1 / Math.sqrt(b.stretch), b.stretch);

    const fillAlpha = (0.18 + 0.72 * condense) * alpha;
    const fillG = ctx.createRadialGradient(-r * 0.25, -r * 0.28, r * 0.05, 0, 0, r);
    fillG.addColorStop(0.0, rgba(pal.dropSpec, 0.9 * fillAlpha));
    fillG.addColorStop(0.45, rgba(pal.dropLight, 0.65 * fillAlpha));
    fillG.addColorStop(1.0, rgba(pal.dropMid, 0.48 * fillAlpha));
    ctx.fillStyle = fillG;
    ctx.beginPath();
    ctx.arc(0, 0, r, 0, Math.PI * 2);
    ctx.fill();

    ctx.strokeStyle = rgba(pal.riserRim, (0.88 - 0.35 * condense) * alpha);
    ctx.lineWidth = Math.max(0.38, 0.44 * opt.strokeBoost);
    ctx.beginPath();
    ctx.arc(0, 0, r, 0, Math.PI * 2);
    ctx.stroke();

    ctx.fillStyle = rgba(pal.dropSpec, 0.95 * alpha);
    ctx.beginPath();
    ctx.arc(-r * 0.34, -r * 0.34, Math.max(0.22, r * 0.28), 0, Math.PI * 2);
    ctx.fill();
    ctx.restore();
  }

  function drawBasin(ctx, pal, mode, opt) {
    ctx.save();
    const poolAura = ctx.createRadialGradient(CX, Y_BOT + 0.6, 1.0, CX, Y_BOT + 0.6, 22);
    poolAura.addColorStop(0.0, rgba(pal.poolTop, mode === 'crystal' ? 0.42 : 0.32));
    poolAura.addColorStop(0.48, rgba(pal.poolDeep, 0.16));
    poolAura.addColorStop(1.0, rgba(pal.poolDeep, 0));
    ctx.fillStyle = poolAura;
    ctx.beginPath();
    ctx.ellipse(CX, Y_BOT + 0.6, 22, 6.4, 0, 0, Math.PI * 2);
    ctx.fill();

    const meniscus = ctx.createRadialGradient(CX, Y_BOT, 0.6, CX, Y_BOT, 12.5);
    meniscus.addColorStop(0.0, rgba(pal.dropLight, 0.36));
    meniscus.addColorStop(0.55, rgba(pal.poolTop, 0.16));
    meniscus.addColorStop(1.0, rgba(pal.poolTop, 0));
    ctx.fillStyle = meniscus;
    ctx.beginPath();
    ctx.ellipse(CX, Y_BOT, 12.5, 3.1, 0, 0, Math.PI * 2);
    ctx.fill();

    ctx.globalCompositeOperation = 'lighter';
    for (const r of ripples) {
      const a = Math.pow(clamp01(r.life), 1.45) * 0.44 * r.strength;
      ctx.strokeStyle = rgba(pal.dropLight, a);
      ctx.lineWidth = Math.max(0.32, 0.48 * opt.strokeBoost);
      ctx.beginPath();
      ctx.ellipse(r.x, r.y, r.r, r.r * 0.24, 0, 0, Math.PI * 2);
      ctx.stroke();
    }
    ctx.restore();
  }

  function drawCrown(ctx, pal) {
    let pulseBoost = 0;
    for (const cp of crownPulses) {
      pulseBoost += Math.sin(clamp01(cp.life) * Math.PI) * 0.24 * cp.strength;
    }
    ctx.save();
    ctx.globalCompositeOperation = 'lighter';
    const glowR = 9.5 + pulseBoost * 6;
    const crown = ctx.createRadialGradient(CX, Y_TOP, 0.4, CX, Y_TOP, glowR);
    crown.addColorStop(0.0, rgba(pal.crownGlow, Math.min(0.65, 0.26 + pulseBoost)));
    crown.addColorStop(0.45, rgba(pal.dropGlow, Math.min(0.28, 0.10 + pulseBoost * 0.4)));
    crown.addColorStop(1.0, rgba(pal.dropDeep, 0));
    ctx.fillStyle = crown;
    ctx.beginPath();
    ctx.arc(CX, Y_TOP, glowR, 0, Math.PI * 2);
    ctx.fill();
    ctx.restore();
  }

  function drawCrystalBack(ctx, pal) {
    ctx.save();
    ctx.beginPath();
    ctx.roundRect(21.5, 7, 57, 86, 14);
    ctx.clip();

    const glass = ctx.createLinearGradient(21.5, 0, 78.5, 0);
    glass.addColorStop(0.00, 'rgba(210, 232, 255, 0.14)');
    glass.addColorStop(0.14, 'rgba(210, 232, 255, 0.04)');
    glass.addColorStop(0.50, 'rgba(8, 16, 32, 0.18)');
    glass.addColorStop(0.86, 'rgba(210, 232, 255, 0.05)');
    glass.addColorStop(1.00, 'rgba(190, 220, 255, 0.14)');
    ctx.fillStyle = glass;
    ctx.fillRect(21.5, 7, 57, 86);

    const capG = ctx.createLinearGradient(21.5, 7, 78.5, 7);
    capG.addColorStop(0.0, rgba(pal.poolDeep, 0.55));
    capG.addColorStop(0.35, rgba(pal.poolTop, 0.34));
    capG.addColorStop(0.75, rgba(pal.poolDeep, 0.38));
    capG.addColorStop(1.0, rgba(pal.poolDeep, 0.58));
    ctx.fillStyle = capG;
    ctx.fillRect(21.5, 7, 57, 7.2);

    ctx.strokeStyle = 'rgba(255, 255, 255, 0.14)';
    ctx.lineWidth = 0.45;
    ctx.beginPath();
    ctx.moveTo(21.5, 14.2);
    ctx.lineTo(78.5, 14.2);
    ctx.stroke();

    const poolG = ctx.createLinearGradient(0, 82.5, 0, 93);
    poolG.addColorStop(0.0, rgba(pal.poolTop, 0.46));
    poolG.addColorStop(0.55, rgba(pal.poolDeep, 0.72));
    poolG.addColorStop(1.0, rgba(pal.poolDeep, 0.88));
    ctx.fillStyle = poolG;
    ctx.fillRect(21.5, 83.2, 57, 10);

    const rimG = ctx.createLinearGradient(24, 0, 76, 0);
    rimG.addColorStop(0.0, rgba(pal.dropLight, 0.05));
    rimG.addColorStop(0.5, rgba(pal.dropLight, 0.42));
    rimG.addColorStop(1.0, rgba(pal.dropLight, 0.05));
    ctx.strokeStyle = rimG;
    ctx.lineWidth = 0.65;
    ctx.beginPath();
    ctx.moveTo(22.5, 83.4);
    ctx.lineTo(77.5, 83.4);
    ctx.stroke();
    ctx.restore();
  }

  function drawCrystalFront(ctx, opt) {
    ctx.save();
    const shine = ctx.createLinearGradient(24.5, 0, 29.5, 0);
    shine.addColorStop(0.0, 'rgba(255, 255, 255, 0.26)');
    shine.addColorStop(0.45, 'rgba(255, 255, 255, 0.08)');
    shine.addColorStop(1.0, 'rgba(255, 255, 255, 0)');
    ctx.fillStyle = shine;
    ctx.beginPath();
    ctx.roundRect(24.8, 12, 4.4, 76, 2.2);
    ctx.fill();

    const fresnel = ctx.createLinearGradient(73.5, 0, 76.5, 0);
    fresnel.addColorStop(0.0, 'rgba(255, 255, 255, 0)');
    fresnel.addColorStop(1.0, 'rgba(225, 240, 255, 0.14)');
    ctx.fillStyle = fresnel;
    ctx.beginPath();
    ctx.roundRect(73.5, 16, 2.8, 68, 1.4);
    ctx.fill();

    const rimGrad = ctx.createLinearGradient(0, 7, 0, 93);
    rimGrad.addColorStop(0.0, 'rgba(240, 248, 255, 0.38)');
    rimGrad.addColorStop(0.5, 'rgba(210, 230, 255, 0.18)');
    rimGrad.addColorStop(1.0, 'rgba(200, 224, 255, 0.28)');
    ctx.strokeStyle = rimGrad;
    ctx.lineWidth = Math.max(0.75, 0.85 * opt.strokeBoost);
    ctx.beginPath();
    ctx.roundRect(21.5, 7, 57, 86, 14);
    ctx.stroke();
    ctx.restore();
  }

  function ensureCanvasResolution(target) {
    const dpr = Math.min(window.devicePixelRatio || 1, 3);
    const px = Math.round(target.size * dpr);
    if (target.canvas.width !== px || target.canvas.height !== px || target.dpr !== dpr) {
      target.dpr = dpr;
      target.canvas.width = px;
      target.canvas.height = px;
    }
    return dpr;
  }

  function isTargetVisible(target) {
    if (!target.canvas.isConnected) return false;
    if (target.kind === 'hero') {
      const pane = document.getElementById('chat-pane');
      if (pane && !pane.classList.contains('is-empty')) return false;
      if (document.body?.dataset?.activeView !== 'chat') return false;
    }
    // offsetParent is null when element or ancestor has display:none
    return target.canvas.offsetParent !== null;
  }

  function renderTarget(target) {
    const { ctx, size } = target;
    if (!ctx) return;
    const dpr = ensureCanvasResolution(target);
    const pal = effectivePaletteFor(target);
    const mode = effectiveModeFor(target);

    const smallBoost = clamp01((72 - size) / 48);
    const opt = {
      smallBoost,
      strokeBoost: 1 + smallBoost * 0.65,
      dropBoost: 1 + smallBoost * 0.42,
      riserBoost: 1 + smallBoost * 0.45,
      moteAlpha: 1 - smallBoost * 0.92
    };

    ctx.save();
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    ctx.clearRect(0, 0, size, size);
    ctx.scale(size / 100, size / 100);

    if (mode === 'crystal') drawCrystalBack(ctx, pal);
    drawBasin(ctx, pal, mode, opt);

    if (opt.moteAlpha > 0.08) {
      ctx.save();
      ctx.globalCompositeOperation = 'lighter';
      for (const m of motes) {
        const twinkle = 0.22 + 0.78 * (0.5 + 0.5 * Math.sin(m.phase));
        const col = m.kind === 'rail' ? pal.railFront : pal.dropLight;
        ctx.fillStyle = rgba(col, twinkle * 0.24 * opt.moteAlpha);
        ctx.beginPath();
        ctx.arc(m.x, m.y, m.r, 0, Math.PI * 2);
        ctx.fill();
      }
      ctx.restore();
    }

    drawHelixPass(ctx, pal, mode, false, opt);
    for (const d of activeDroplets) {
      if (d.z >= 0) continue;
      drawDropletWake(ctx, pal, mode, d, false, opt);
    }
    for (const d of activeDroplets) {
      if (d.z >= 0) continue;
      drawDroplet(ctx, pal, mode, d, opt);
    }

    drawCoreChannel(ctx, pal, mode, opt);
    for (const b of activeRisers) {
      drawRiser(ctx, pal, b, opt);
    }

    drawHelixPass(ctx, pal, mode, true, opt);
    for (const d of activeDroplets) {
      if (d.z < 0) continue;
      drawDropletWake(ctx, pal, mode, d, true, opt);
    }
    for (const d of activeDroplets) {
      if (d.z < 0) continue;
      drawDroplet(ctx, pal, mode, d, opt);
    }

    drawCrown(ctx, pal);
    if (mode === 'crystal') drawCrystalFront(ctx, opt);
    ctx.restore();
  }

  const targets = new Set();
  const reasoningMap = new WeakMap();
  let rafId = null;
  let lastTs = 0;

  function registerCanvas(canvas, size, kind) {
    if (!canvas) return null;
    canvas.style.width = `${size}px`;
    canvas.style.height = `${size}px`;
    const target = {
      canvas,
      ctx: canvas.getContext('2d'),
      size,
      kind,
      dpr: 0
    };
    targets.add(target);
    syncLoopState();
    return target;
  }

  function unregisterTarget(target) {
    if (!target) return;
    targets.delete(target);
    syncLoopState();
  }

  function renderAll() {
    for (const t of targets) {
      if (!t.canvas.isConnected) {
        targets.delete(t);
        continue;
      }
      if (isTargetVisible(t)) {
        renderTarget(t);
      }
    }
  }

  function frame(now) {
    rafId = null;
    if (styleMode === 'off' || document.hidden || targets.size === 0) return;

    const dt = lastTs ? Math.min(0.05, Math.max(0, (now - lastTs) / 1000)) : 0.016;
    lastTs = now;

    // Only advance & draw when at least one mounted target is visible
    let anyVisible = false;
    for (const t of targets) {
      if (!t.canvas.isConnected) {
        targets.delete(t);
        continue;
      }
      if (isTargetVisible(t)) anyVisible = true;
    }

    if (anyVisible) {
      update(dt);
      renderAll();
    }

    if (!reducedMotion && styleMode !== 'off' && !document.hidden && targets.size > 0) {
      rafId = requestAnimationFrame(frame);
    }
  }

  function syncLoopState() {
    if (styleMode === 'off' || document.hidden || targets.size === 0) {
      if (rafId != null) {
        cancelAnimationFrame(rafId);
        rafId = null;
      }
      return;
    }
    if (reducedMotion) {
      if (rafId != null) {
        cancelAnimationFrame(rafId);
        rafId = null;
      }
      if (!activeDroplets.length) update(0.016);
      renderAll();
      return;
    }
    if (rafId == null) {
      lastTs = 0;
      rafId = requestAnimationFrame(frame);
    }
  }

  function syncBodyFlags() {
    const body = document.body;
    if (!body) return;
    body.dataset.spiralIcon = styleMode;
    body.dataset.spiralPalette = paletteKey;

    const orb = document.getElementById('spiral-topbar-orb');
    if (orb) {
      const state = getSysState();
      const label = state === 'busy'
        ? 'Modesty · Thinking (click to pulse)'
        : state === 'alert'
          ? 'Modesty · Approval needed (click to pulse)'
          : 'Modesty · Idle (click to pulse)';
      orb.title = label;
      orb.setAttribute('aria-label', label);
    }
  }

  // Upgrade active .reasoning-panel.thinking .reason-pulse slots to live 18px spirals
  function syncReasoningPanels() {
    const panels = document.querySelectorAll('.reasoning-panel');
    for (const panel of panels) {
      const pulseEl = panel.querySelector('.reason-pulse');
      if (!pulseEl) continue;
      const isThinking = panel.classList.contains('thinking') && styleMode !== 'off';
      const existing = reasoningMap.get(pulseEl);

      if (isThinking && !existing) {
        const c = document.createElement('canvas');
        c.className = 'spiral-reason-canvas';
        c.setAttribute('aria-hidden', 'true');
        pulseEl.classList.add('has-spiral');
        pulseEl.appendChild(c);
        const target = registerCanvas(c, 18, 'reasoning');
        reasoningMap.set(pulseEl, target);
      } else if (!isThinking && existing) {
        unregisterTarget(existing);
        reasoningMap.delete(pulseEl);
        pulseEl.classList.remove('has-spiral');
        existing.canvas.remove();
      }
    }
  }

  function setStyle(next) {
    if (!VALID_STYLES.has(next)) return;
    styleMode = next;
    writePref(LS_STYLE, styleMode);
    syncBodyFlags();
    syncReasoningPanels();
    syncLoopState();
  }

  function setPalette(next) {
    if (!VALID_PALETTES.has(next)) return;
    paletteKey = next;
    writePref(LS_PALETTE, paletteKey);
    syncBodyFlags();
    if (reducedMotion) renderAll();
  }

  function init() {
    // Seed particle positions before first paint
    update(0.016);
    syncBodyFlags();

    const heroCanvas = document.getElementById('spiral-hero-canvas');
    const heroBtn = document.getElementById('spiral-empty-vessel');
    if (heroCanvas) {
      registerCanvas(heroCanvas, 68, 'hero');
    }
    heroBtn?.addEventListener('click', pulse);

    const topCanvas = document.getElementById('spiral-topbar-canvas');
    const topBtn = document.getElementById('spiral-topbar-orb');
    if (topCanvas) {
      registerCanvas(topCanvas, 22, 'topbar');
    }
    topBtn?.addEventListener('click', pulse);

    // Wire Settings → Appearance selectors
    const styleSel = document.getElementById('set-spiral-style');
    if (styleSel) {
      styleSel.value = styleMode;
      styleSel.addEventListener('change', () => setStyle(styleSel.value));
    }
    const palSel = document.getElementById('set-spiral-palette');
    if (palSel) {
      palSel.value = paletteKey;
      palSel.addEventListener('change', () => setPalette(palSel.value));
    }

    // Observe body sys-state changes for live tooltip & reduced-motion refresh
    if (document.body) {
      const bodyObs = new MutationObserver(() => {
        syncBodyFlags();
        if (reducedMotion) renderAll();
      });
      bodyObs.observe(document.body, {
        attributes: true,
        attributeFilter: ['data-sys-state', 'data-theme', 'data-active-view']
      });
    }

    // Observe chat stage for live thinking panels (main chat + split chat)
    const chatStage = document.getElementById('chat-stage');
    if (chatStage) {
      let reasonScheduled = false;
      const stageObs = new MutationObserver(() => {
        if (reasonScheduled) return;
        reasonScheduled = true;
        queueMicrotask(() => {
          reasonScheduled = false;
          syncReasoningPanels();
        });
      });
      stageObs.observe(chatStage, {
        childList: true,
        subtree: true,
        attributes: true,
        attributeFilter: ['class']
      });
      syncReasoningPanels();
    }

    document.addEventListener('visibilitychange', syncLoopState);
    syncLoopState();
  }

  window.StudioModules = window.StudioModules || {};
  window.StudioModules.SpiralIdleIcon = {
    pulse,
    setStyle,
    setPalette,
    getState: () => ({ style: styleMode, palette: paletteKey })
  };

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', init, { once: true });
  } else {
    init();
  }
})();
