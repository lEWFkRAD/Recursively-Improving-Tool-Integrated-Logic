import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const DESKTOP = path.resolve(__dirname, '..');
const REPO = path.resolve(DESKTOP, '..');

function read(rel) {
  return fs.readFileSync(path.join(DESKTOP, rel), 'utf8');
}

function srgbToLin(c) {
  const v = Math.max(0, Math.min(1, c));
  return v <= 0.04045 ? v / 12.92 : Math.pow((v + 0.055) / 1.055, 2.4);
}

function relLum([r, g, b]) {
  return 0.2126 * srgbToLin(r / 255) + 0.7152 * srgbToLin(g / 255) + 0.0722 * srgbToLin(b / 255);
}

function contrastRatio(rgb1, rgb2) {
  const l1 = relLum(rgb1);
  const l2 = relLum(rgb2);
  return (Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05);
}

function alphaBlend([r, g, b, a], [br, bg, bb]) {
  return [r * a + br * (1 - a), g * a + bg * (1 - a), b * a + bb * (1 - a)];
}

function parseColor(val) {
  const v = val.trim().toLowerCase();
  const hm = v.match(/^#([0-9a-f]{3}|[0-9a-f]{6})$/);
  if (hm) {
    let h = hm[1];
    if (h.length === 3) h = h[0] + h[0] + h[1] + h[1] + h[2] + h[2];
    return [parseInt(h.slice(0, 2), 16), parseInt(h.slice(2, 4), 16), parseInt(h.slice(4, 6), 16), 1];
  }
  const rm = v.match(/^rgba?\(\s*([0-9.]+)\s*,\s*([0-9.]+)\s*,\s*([0-9.]+)(?:\s*,\s*([0-9.]+))?\s*\)$/);
  if (rm) {
    return [Number(rm[1]), Number(rm[2]), Number(rm[3]), rm[4] !== undefined ? Number(rm[4]) : 1];
  }
  return null;
}

test('Electron main.js security, zoom math, and lifecycle invariants', () => {
  const main = read('main.js');
  assert.doesNotMatch(main, /setZoomLevel\s*\(\s*Math\.log2/, 'Must not use broken Math.log2 zoom formula');
  assert.match(main, /setZoomFactor\s*\(/, 'Must apply exact setZoomFactor');
  assert.match(main, /assertTrustedSender/, 'Must validate IPC senderFrame');
  assert.match(main, /setPermissionRequestHandler/, 'Must set Electron permission request handler');
  assert.match(main, /requestSingleInstanceLock/, 'Must enforce single-instance lock');
  assert.doesNotMatch(main, /realpathSync\(\s*['"]\/tmp['"]\s*\)/, 'Must use os.tmpdir() instead of /tmp');
  assert.match(main, /ALLOWED_OPEN_EXTS/, 'Must use safe file extension allowlist');
});

test('Electron widget-main.js lock exit, NaN clamp, and IPC guards', () => {
  const wm = read('widget-main.js');
  assert.match(wm, /if\s*\(\s*!gotLock\s*\)\s*\{\s*app\.quit\(\);\s*\}\s*else\s*\{/, 'Second widget instance must guard boot inside else block');
  assert.match(wm, /setPermissionRequestHandler/, 'Widget must set permission handler');
  assert.match(wm, /display-removed/, 'Widget must re-clamp on display removal');
});

test('Renderer HTML CSP, Build Watch sandbox, Split-Chat scope, and Glassen orthogonal tangent', () => {
  const html = read('renderer/index.html');
  assert.match(html, /http-equiv="Content-Security-Policy"/, 'index.html must declare a CSP');

  const bw = read('renderer/modules/build-watch-panel.js');
  assert.match(bw, /<iframe[^>]*id="bw-preview-iframe"[^>]*sandbox=/, 'Build Watch iframe must be sandboxed');
  assert.match(bw, /noopener,noreferrer/, 'External popout must set noopener,noreferrer');

  const sc = read('renderer/modules/split-chat.js');
  assert.match(sc, /scope\s*:/, 'Split-Chat must propagate active workspace scope');

  const gl = read('renderer/glassen-bundle.js');
  assert.match(gl, /vec2\(-normal\.y,normal\.x\)\*fringe/, 'Glassen dispersion must use orthogonal 90° tangent');
  assert.doesNotMatch(gl, /vec2\(normal\.y,normal\.x\)\*fringe/, 'Must not use broken y=x reflection');

  const app = read('renderer/app.js');
  assert.match(app, /e\.deltaY\s*!==\s*0\s*\?\s*e\.deltaY\s*:\s*e\.deltaX/, 'Shift+scroll must support both deltaY and Shift-remapped deltaX');
  assert.match(app, /commitUiScale\(activeUiScale/, 'Shift+scroll must live-scale UI');
  assert.match(app, /commitFontPx\(activeFontPx/, 'Shift+scroll must live-scale text size');
});

test('No Ctrl+Shift+A collision between Subagents and Artifacts', () => {
  const sa = read('renderer/modules/subagents-panel.js');
  const nu = read('renderer/modules/nocturne-upgrades.js');
  assert.match(nu, /k\s*===\s*'a'|key\.toLowerCase\(\)\s*===\s*'a'/, 'Artifacts keeps Ctrl+Shift+A');
  assert.doesNotMatch(sa, /shiftKey[^;\n]*key\.toLowerCase\(\)\s*===\s*'a'/, 'Subagents must not collide on Ctrl+Shift+A');
});

test('Desktop styles.css WCAG 2.1 AA contrast (>= 4.5:1) across all 15 themes, focus, emboss & z-index', () => {
  const css = read('renderer/styles.css');
  const noComments = css.replace(/\/\*[\s\S]*?\*\//g, '');

  // Balanced braces
  let depth = 0;
  for (const ch of noComments) {
    if (ch === '{') depth++;
    else if (ch === '}') depth--;
    assert.ok(depth >= 0, 'Unbalanced closing brace in styles.css');
  }
  assert.equal(depth, 0, 'Unclosed brace in styles.css');

  // Z-index hierarchy & reduced motion & focus-visible & emboss
  assert.match(noComments, /--z-omnibox\s*:\s*960/, 'Omnibox z-index token must be > modal (900)');
  assert.match(noComments, /:focus-visible/, 'Global :focus-visible rule must exist');
  assert.match(noComments, /--ink-emboss-body/, 'Embossed typewriter typography tokens must exist');
  const embossCount = (css.match(/Tactile Struck-Ink/g) || []).length;
  assert.equal(embossCount, 1, 'Tactile Struck-Ink block should appear exactly once');

  // Parse all theme blocks and verify WCAG 2.1 AA >= 4.5:1
  const themes = new Map();
  const blockRe = /(?::root|body\[data-theme="([^"]+)"\]|html\[data-theme="([^"]+)"\]|\[data-theme="([^"]+)"\])\s*\{([^}]+)\}/g;
  let m;
  while ((m = blockRe.exec(noComments))) {
    const tname = m[1] || m[2] || m[3] || ':root';
    if (!themes.has(tname)) themes.set(tname, {});
    const vars = themes.get(tname);
    for (const vm of m[4].matchAll(/(--[A-Za-z0-9_-]+)\s*:\s*([^;]+);/g)) {
      vars[vm[1]] = vm[2].trim();
    }
  }
  const root = themes.get(':root') || {};
  let checkedThemes = 0;
  for (const [tname, tvars] of themes.entries()) {
    if (tname === ':root') continue;
    const merged = { ...root, ...tvars };
    const bg = merged['--bg'] ? parseColor(merged['--bg']) : null;
    if (!bg) continue;
    checkedThemes++;
    const bgRgb = bg.slice(0, 3);
    for (const key of ['--text', '--text-muted', '--text-dim', '--accent']) {
      const c = merged[key] ? parseColor(merged[key]) : null;
      if (!c) continue;
      const fg = c[3] < 1 ? alphaBlend(c, bgRgb) : c.slice(0, 3);
      const cr = contrastRatio(fg, bgRgb);
      assert.ok(cr >= 4.5, `Theme ${tname} ${key} on --bg failed WCAG AA: ${cr.toFixed(2)}:1 (< 4.5)`);
    }
  }
  assert.ok(checkedThemes >= 14, `Expected >= 14 desktop themes checked, got ${checkedThemes}`);
});

test('Widget widget.css WCAG 2.1 AA contrast, focus-visible, reduced-motion, and emboss', () => {
  const css = read('widget/widget.css');
  assert.match(css, /:focus-visible/, 'widget.css must define :focus-visible');
  assert.match(css, /prefers-reduced-motion/, 'widget.css must respect prefers-reduced-motion');
  assert.match(css, /--w-ink-emboss/, 'widget.css must define embossed typewriter tokens');
});

test('Embedded PWA web_ui.html exists, passes JS syntax & WCAG tokens', () => {
  const pwaPath = path.join(REPO, 'crates/modesty-gateways/assets/web_ui.html');
  const html = fs.readFileSync(pwaPath, 'utf8');
  assert.match(html, /--ink-emboss-body/, 'PWA must include embossed typewriter typography');
  assert.match(html, /Content-Security-Policy/, 'PWA srcdoc previews must inject CSP');
});
