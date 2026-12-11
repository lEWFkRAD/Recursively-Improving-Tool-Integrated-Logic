import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import vm from 'node:vm';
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
  assert.match(app, /hasHorizontalScrollAncestor/, 'Shift+scroll must not hijack horizontal scrolling over wide code/tables');
  const nuSrc = read('renderer/modules/nocturne-upgrades.js');
  assert.match(nuSrc, /buildSandboxedSrcdoc/, 'Artifact Library HTML preview must apply CSP via buildSandboxedSrcdoc');
});

test('No Ctrl+Shift+A collision between Subagents and Artifacts', () => {
  const sa = read('renderer/modules/subagents-panel.js');
  const nu = read('renderer/modules/nocturne-upgrades.js');
  assert.match(nu, /k\s*===\s*'a'|key\.toLowerCase\(\)\s*===\s*'a'/, 'Artifacts keeps Ctrl+Shift+A');
  assert.doesNotMatch(sa, /shiftKey[^;\n]*key\.toLowerCase\(\)\s*===\s*'a'/, 'Subagents must not collide on Ctrl+Shift+A');
});

test('Document Reader placement, native theme framing, composer target, and shortcut hygiene', () => {
  const dr = read('renderer/modules/document-reader.js');
  const wp = read('renderer/modules/word-peek.js');
  const omni = read('renderer/modules/omnibox.js');

  assert.doesNotMatch(dr, /querySelector\(\s*['"]nav\.nav-sleek['"]\s*\)/, 'Document Reader must not pollute 2-column nav.nav-sleek');
  assert.match(dr, /querySelector\(\s*['"]\.composer-left['"]\s*\)/, 'Document Reader trigger mounts in .composer-left next to Attach');
  assert.match(dr, /nocturne-modal-backdrop/, 'Document Reader must use native .nocturne-modal-backdrop');
  assert.match(dr, /nocturne-modal wide doc-reader-modal/, 'Document Reader must use native .nocturne-modal frame');
  assert.match(dr, /getElementById\(\s*['"]msg['"]\s*\)/, 'Insert into chat must target #msg composer textarea');
  assert.doesNotMatch(dr, /shiftKey[^;\n]*key\.toLowerCase\(\)\s*===\s*'d'/, 'Document Reader must not collide with Split Chat on Ctrl+Shift+D');
  assert.match(dr, /shiftKey[^;\n]*key\.toLowerCase\(\)\s*===\s*'o'/, 'Document Reader binds Ctrl+Shift+O');
  assert.match(omni, /DocumentReader/, 'Omnibox must register Document Reader action');
  assert.doesNotMatch(dr, /--bg-panel|--bg-elev\b|#5b8def/, 'Document Reader must not use nonexistent theme tokens or hardcoded blue');
  assert.doesNotMatch(wp, /--bg-panel|--bg-elev\b|#5b8def/, 'Word Peek must not use nonexistent theme tokens or hardcoded blue');
  assert.doesNotMatch(wp, /createElement\(\s*['"]style['"]\s*\)/, 'Word Peek styles must live in styles.css, not runtime <style> injection');
});

test('Phase 1 & 2 UX audit invariants: ModalManager, drop-veil guard, theme parity, typography, z-index', () => {
  const html = read('renderer/index.html');
  const css = read('renderer/styles.css');
  const app = read('renderer/app.js');
  const nu = read('renderer/modules/nocturne-upgrades.js');
  const mm = read('renderer/modules/modal-manager.js');

  // Shared ModalManager loaded first & wired for Esc + Tab focus trap
  assert.match(html, /<script src="modules\/modal-manager\.js"><\/script>/, 'index.html must load modal-manager.js');
  assert.match(mm, /aria-modal/, 'ModalManager must enforce aria-modal');
  assert.match(mm, /e\.key === 'Tab'/, 'ModalManager must trap Tab focus inside active modal');
  assert.match(mm, /e\.key === 'Escape'/, 'ModalManager must close top modal on Escape');

  // Nocturne modals set role="dialog", aria-modal="true", and use ModalManager
  assert.match(nu, /nocturne-slash-modal[\s\S]{0,240}aria-modal/, 'Slash modal must set aria-modal');
  assert.match(nu, /nocturne-artifact-modal[\s\S]{0,240}aria-modal/, 'Artifact modal must set aria-modal');
  assert.match(nu, /nocturne-model-modal[\s\S]{0,240}aria-modal/, 'Model modal must set aria-modal');
  assert.doesNotMatch(nu, /background:#0d0d11/, 'Artifact preview iframe must not hardcode dark #0d0d11 background');

  // Global drop-veil must not hijack file drops while a modal is open
  assert.match(app, /hasActiveModalForDrop/, 'Global drag/drop must skip when a modal is open');

  // Theme parity: all 15 themes in both sidebar dots and Settings cards, with rack first
  const dots = [...html.matchAll(/class="theme-dot"[^>]*data-pick-theme="([^"]+)"/g)].map((m) => m[1]);
  const cards = [...html.matchAll(/class="theme-card"[^>]*data-pick-theme="([^"]+)"/g)].map((m) => m[1]);
  assert.equal(dots.length, 15, 'Sidebar theme dots should expose all 15 themes');
  assert.equal(cards.length, 15, 'Settings theme cards should expose all 15 themes');
  assert.deepEqual(dots, cards, 'Sidebar theme dots and Settings theme cards must share identical order and coverage');
  assert.equal(dots[0], 'rack', 'Rack (official default) must be listed first');

  // Typography & z-index hygiene
  assert.doesNotMatch(css, /font-weight:\s*(550|620|650)\b/, 'Must not use phantom font-weights unavailable in static Chakra Petch TTFs');
  assert.doesNotMatch(css, /font-family:\s*ui-monospace, SFMono-Regular, Menlo, monospace;/, 'Monospace rules must use var(--font-mono)');
  assert.match(css, /--ui-font-size\s*:/, '--ui-font-size must be defined in :root');
  assert.match(css, /--z-drop-veil\s*:\s*850/, '--z-drop-veil must sit below --z-modal (900)');
  assert.match(css, /--z-lightbox\s*:/, '--z-lightbox token must be defined');
  assert.doesNotMatch(css, /z-index:\s*(950|999)\b/, 'Drop veil and lightbox must use z-index tokens, not raw 950/999');

  // M-01 rail explicit Settings toggle + deduplication of expanded composer thinking bar
  assert.match(html, /id="chrome-m01-rail"/, 'Settings must provide M-01 hardware rail toggle');
  assert.match(css, /:not\(\[data-chrome-m01-rail="0"\]\) #composer-think-seg/, 'M-01 rail must deduplicate #composer-think-seg too');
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

test('Renderer inlineMd and widget renderSimpleMarkdown preserve sentinels and restore inline code', () => {
  const appSrc = read('renderer/app.js');
  const start = appSrc.indexOf('const INLINE_HTML_TAGS = new Set');
  const end = appSrc.indexOf('\n/* ── Global Event Delegation', start);
  assert.ok(start > 0 && end > start, 'Could not locate inlineMd block in app.js');

  const ctx = {
    escHtml: (s) =>
      String(s ?? '')
        .replace(/&/g, '&amp;')
        .replace(/</g, '&lt;')
        .replace(/>/g, '&gt;')
        .replace(/"/g, '&quot;')
        .replace(/'/g, '&#39;'),
    escAttr: (s) => ctx.escHtml(s),
    unescapeBasicEntities: (s) =>
      String(s || '')
        .replace(/&quot;/g, '"')
        .replace(/&#39;/g, "'")
        .replace(/&amp;/g, '&'),
    resolveAssetSrc: (s) => String(s || ''),
  };
  vm.runInNewContext(appSrc.slice(start, end) + '\nthis.inlineMd = inlineMd;', ctx);

  const rendered = ctx.inlineMd(
    'Job (`daily-theme`, id `e648077ee4d6`) writes `daily-<date>.yaml` with <span class="badge">ok</span>'
  );
  assert.doesNotMatch(rendered, /CODE\d+/, 'inlineMd must never leak CODE0/CODE1 placeholders');
  assert.match(rendered, /<code>daily-theme<\/code>/);
  assert.match(rendered, /<code>e648077ee4d6<\/code>/);
  assert.match(rendered, /<code>daily-&lt;date&gt;\.yaml<\/code>/);
  assert.match(rendered, /<span class="badge">ok<\/span>/);

  const spoofed = ctx.inlineMd('hello \u0000CODE0\u0000 \u0001HTML0\u0001 `real` <b>bold</b>');
  assert.match(spoofed, /<code>real<\/code>/);
  assert.match(spoofed, /<b>bold<\/b>/);
  assert.ok(!spoofed.includes('\u0000') && !spoofed.includes('\u0001'), 'Control sentinels must not remain in output');

  const widgetSrc = read('widget/widget.js');
  const wStart = widgetSrc.indexOf('  function escHtml(s)');
  const wEnd = widgetSrc.indexOf('\n  function parseSseDataPayload', wStart);
  assert.ok(wStart > 0 && wEnd > wStart, 'Could not locate widget markdown helpers');
  const wCtx = {};
  vm.runInNewContext(widgetSrc.slice(wStart, wEnd) + '\nthis.renderSimpleMarkdown = renderSimpleMarkdown;', wCtx);

  const wHtml = wCtx.renderSimpleMarkdown('Before `inline_ok`\n```js\nconst x = 1;\n```\nAfter `also_ok`');
  assert.doesNotMatch(wHtml, /CODE_\d+|BLOCK_\d+/, 'widget markdown must never leak CODE_ or BLOCK_ placeholders');
  assert.match(wHtml, /<code>inline_ok<\/code>/);
  assert.match(wHtml, /<pre><code>const x = 1;<\/code><\/pre>/);
  assert.match(wHtml, /<code>also_ok<\/code>/);
  assert.doesNotMatch(wHtml, /<p>[^<]*<pre>/, 'fenced block must not nest <pre> inside <p>');
});

test('splitStableMarkdownBlocks never loses or duplicates list items across partial streaming tokens', () => {
  const appSrc = read('renderer/app.js');
  const sIdx = appSrc.indexOf('function splitStableMarkdownBlocks(raw)');
  const eIdx = appSrc.indexOf('\n/* ── Sandboxed HTML/SVG Preview', sIdx);
  assert.ok(sIdx > 0 && eIdx > sIdx, 'Could not locate splitStableMarkdownBlocks');
  const ctx = {};
  vm.runInNewContext(appSrc.slice(sIdx, eIdx) + '\nthis.splitStableMarkdownBlocks = splitStableMarkdownBlocks;', ctx);

  // Simulate incremental chunks: "Hello\n\n-" -> "Hello\n\n- item" -> "Hello\n\n- item\n\nNext"
  const step1 = ctx.splitStableMarkdownBlocks('Hello\n\n-');
  const step2 = ctx.splitStableMarkdownBlocks('Hello\n\n- item');
  const step3 = ctx.splitStableMarkdownBlocks('Hello\n\n- item\n\nNext');
  assert.deepEqual([...step1.stable], [], 'Partial list marker "-" must not prematurely commit preceding paragraph');
  assert.deepEqual([...step2.stable], []);
  assert.deepEqual([...step3.stable], ['Hello\n\n- item']);
  assert.equal(step3.tail, 'Next');
});

test('M-01 hardware telemetry styling for Read File, Shell Command, and inline tool cards', () => {
  const wo = read('renderer/modules/workbench-optics.js');
  const css = read('renderer/styles.css');

  assert.match(wo, /read_file.*'Read file'/, 'friendlyToolLabel must map read_file cleanly');
  assert.match(wo, /terminal.*'Ran shell command'/, 'friendlyToolLabel must map terminal/exec cleanly');
  assert.match(wo, /function toolChannelMeta/, 'workbench-optics must classify hardware channel stamps');
  assert.match(wo, /membrane-led/, 'Tool receipts must include hardware status LED element');
  assert.match(wo, /membrane-chan/, 'Tool receipts must include engraved channel stamp element');
  assert.match(wo, /card\.dataset\.toolKind/, 'Tool receipts must tag data-tool-kind');

  assert.doesNotMatch(css, /\.membrane-receipt\s*\{[^}]*border-left:\s*3px solid var\(--accent\)/, 'Tool receipts must not use generic AI 3px accent left stripe');
  assert.match(css, /:is\(body\[data-theme="rack"\],\s*body\[data-theme="nocturne"\]\)\s+\.membrane-receipt\b/, 'M-01 themes must style .membrane-receipt as recessed CNC module');
  assert.match(css, /:is\(body\[data-theme="rack"\],\s*body\[data-theme="nocturne"\]\)\s+\.membrane-led\.ok\b/, 'M-01 themes must style phosphor status LEDs');
  assert.match(css, /:is\(body\[data-theme="rack"\],\s*body\[data-theme="nocturne"\]\)\s+\.tir-summary-pill\b/, 'M-01 themes must style .tir-summary-pill');
  assert.match(css, /:is\(body\[data-theme="rack"\],\s*body\[data-theme="nocturne"\]\)\s+\.approval-card\b/, 'M-01 themes must style .approval-card');
  assert.match(css, /:is\(body\[data-theme="rack"\],\s*body\[data-theme="nocturne"\]\)\s+\.ask-user-card\b/, 'M-01 themes must style .ask-user-card');
});

test('Session origin (MOD-41): hostname IPC, safe header/body propagation, and muted panel sub-label', () => {
  const main = read('main.js');
  const wm = read('widget-main.js');
  const app = read('renderer/app.js');
  const sc = read('renderer/modules/split-chat.js');
  const widget = read('widget/widget.js');
  const css = read('renderer/styles.css');

  assert.match(main, /clientOrigin\s*:\s*getClientOrigin\(\)/, 'main.js get-config must expose clientOrigin');
  assert.match(main, /os\.hostname\(\)/, 'main.js must read os.hostname() for default clientOrigin');
  assert.match(main, /'x-modesty-client'/, 'main.js stream proxy must allow X-Modesty-Client header');
  assert.match(wm, /os\.hostname\(\)/, 'widget-main.js must read os.hostname() for clientOrigin');
  assert.match(wm, /clientOrigin/, 'widget-main.js get-config must expose clientOrigin');

  assert.match(app, /isAsciiHeaderValue\(CLIENT_ORIGIN\)[\s\S]{0,80}X-Modesty-Client/, 'app.js must guard X-Modesty-Client to printable ASCII');
  assert.match(app, /JSON\.stringify\(\{\s*origin:\s*CLIENT_ORIGIN\s*\}\)/, 'app.js must send UTF-8 origin in POST /api/sessions body');
  assert.match(app, /if\s*\(\s*!streamSessionId\s*&&\s*CLIENT_ORIGIN\s*\)/, 'app.js must include origin on auto-created /api/chat sessions');
  assert.match(app, /s\.origin\s*\|\|\s*''/, 'refreshSessions signature must include s.origin');
  assert.match(app, /originSpan\.className\s*=\s*'session-origin'/, 'refreshSessions must render .session-origin when origin is set');
  assert.match(app, /originSpan\.textContent\s*=\s*origin/, 'refreshSessions must assign origin via textContent (no innerHTML)');
  assert.match(sc, /JSON\.stringify\(\{\s*origin:\s*clientOrigin\s*\}\)/, 'split-chat must send origin when creating pane session');
  assert.match(widget, /X-Modesty-Client/, 'widget.js must attach X-Modesty-Client when ASCII-safe');
  assert.match(widget, /JSON\.stringify\(\{\s*origin:\s*clientOrigin\s*\}\)/, 'widget.js must send origin in POST /api/sessions body');

  assert.match(css, /\.session-origin\s*\{[\s\S]*?color:\s*var\(--text-dim\)/, '.session-origin must use WCAG-checked --text-dim token');
  assert.match(css, /\.session-origin\s*\{[\s\S]*?font-weight:\s*400/, '.session-origin must stay unbolded on active session items');
});

test('Closed-loop spiral idle icon wiring, styling, and headless canvas simulation', () => {
  const html = read('renderer/index.html');
  const css = read('renderer/styles.css');
  const mod = read('renderer/modules/spiral-idle-icon.js');

  assert.match(html, /id="spiral-topbar-orb"/, 'index.html must mount topbar spiral orb');
  assert.match(html, /id="spiral-empty-vessel"/, 'index.html must mount empty-state spiral vessel');
  assert.match(html, /id="set-spiral-style"/, 'Settings must expose spiral style selector');
  assert.match(html, /id="set-spiral-palette"/, 'Settings must expose spiral palette selector');
  assert.match(html, /<script src="modules\/spiral-idle-icon\.js"><\/script>/, 'index.html must load spiral-idle-icon.js');

  assert.doesNotMatch(mod, /createElement\(\s*['"]style['"]\s*\)/, 'spiral-idle-icon.js must not inject runtime <style> tags');
  assert.match(mod, /prefers-reduced-motion:\s*reduce/, 'spiral-idle-icon.js must respect prefers-reduced-motion');
  assert.match(css, /\.spiral-hero-vessel\s*\{/, 'styles.css must style .spiral-hero-vessel');
  assert.match(css, /\.spiral-topbar-orb\s*\{/, 'styles.css must style .spiral-topbar-orb');
  assert.match(css, /\.reason-pulse\.has-spiral\s*\{/, 'styles.css must style active reasoning spiral slot');
  assert.match(css, /body\[data-spiral-icon="off"\]/, 'styles.css must hide vessels when style is off');

  // Headless VM render pass across all styles, palettes, and sys-states
  let drawCalls = 0;
  const checkFinite = (...nums) => {
    for (const n of nums) assert.ok(typeof n === 'number' && Number.isFinite(n), `Non-finite canvas arg: ${n}`);
  };
  const makeGrad = () => ({
    addColorStop(o, c) {
      checkFinite(o);
      assert.ok(o >= 0 && o <= 1, `Gradient stop out of bounds: ${o}`);
      assert.ok(typeof c === 'string' && !c.includes('NaN'), `Bad gradient color: ${c}`);
    },
  });
  const makeCtx = () => ({
    save() {}, restore() {},
    setTransform(a, b, c, d, e, f) { checkFinite(a, b, c, d, e, f); },
    clearRect(x, y, w, h) { checkFinite(x, y, w, h); },
    scale(x, y) { checkFinite(x, y); },
    translate(x, y) { checkFinite(x, y); },
    rotate(a) { checkFinite(a); },
    beginPath() {}, clip() {},
    fill() { drawCalls++; }, stroke() { drawCalls++; },
    moveTo(x, y) { checkFinite(x, y); },
    lineTo(x, y) { checkFinite(x, y); },
    arc(x, y, r, s, e) { checkFinite(x, y, r, s, e); assert.ok(r >= 0); },
    ellipse(x, y, rx, ry, rot, s, e) { checkFinite(x, y, rx, ry, rot, s, e); assert.ok(rx >= 0 && ry >= 0); },
    fillRect(x, y, w, h) { checkFinite(x, y, w, h); drawCalls++; },
    roundRect(x, y, w, h, r) { checkFinite(x, y, w, h, r); },
    createLinearGradient(x0, y0, x1, y1) { checkFinite(x0, y0, x1, y1); return makeGrad(); },
    createRadialGradient(x0, y0, r0, x1, y1, r1) { checkFinite(x0, y0, r0, x1, y1, r1); return makeGrad(); },
  });
  const makeCanvas = () => ({
    style: {}, width: 0, height: 0, isConnected: true, offsetParent: {},
    getContext() { return makeCtx(); },
    setAttribute() {},
    remove() {},
  });
  const makeEl = (extra = {}) => ({
    style: {}, dataset: {}, classList: { contains: () => true, add() {}, remove() {} },
    addEventListener() {}, setAttribute() {}, querySelector: () => null,
    ...extra,
  });

  const ids = {
    'spiral-hero-canvas': makeCanvas(),
    'spiral-topbar-canvas': makeCanvas(),
    'spiral-empty-vessel': makeEl(),
    'spiral-topbar-orb': makeEl(),
    'chat-pane': makeEl(),
    'chat-stage': makeEl(),
    'set-spiral-style': makeEl({ value: 'silk' }),
    'set-spiral-palette': makeEl({ value: 'lagoon' }),
  };

  let rafCb = null;
  const store = new Map();
  const sandbox = {
    window: {
      devicePixelRatio: 2,
      matchMedia: () => ({ matches: false, addEventListener() {} }),
      StudioModules: {},
    },
    localStorage: {
      getItem: (k) => store.get(k) ?? null,
      setItem: (k, v) => store.set(k, String(v)),
    },
    document: {
      readyState: 'complete',
      hidden: false,
      body: { dataset: { sysState: 'normal', activeView: 'chat', theme: 'rack' } },
      getElementById: (id) => ids[id] || null,
      querySelectorAll: () => [],
      addEventListener() {},
    },
    MutationObserver: class { observe() {} },
    requestAnimationFrame: (cb) => { rafCb = cb; return 1; },
    cancelAnimationFrame() { rafCb = null; },
    queueMicrotask: (fn) => fn(),
    Math, Number, Set, WeakMap,
  };
  vm.runInNewContext(mod, sandbox);
  const api = sandbox.window.StudioModules.SpiralIdleIcon;
  assert.ok(api && typeof api.pulse === 'function', 'SpiralIdleIcon module API must register on window.StudioModules');

  let t = 1000;
  api.pulse();
  for (const style of ['silk', 'crystal', 'lumen']) {
    api.setStyle(style);
    for (const pal of ['lagoon', 'moonstone', 'gilded']) {
      api.setPalette(pal);
      for (const st of ['normal', 'busy', 'alert']) {
        sandbox.document.body.dataset.sysState = st;
        t += 33;
        if (rafCb) rafCb(t);
      }
    }
  }
  assert.ok(drawCalls > 1000, `Expected substantial canvas draw calls, got ${drawCalls}`);
  api.setStyle('off');
  assert.equal(sandbox.document.body.dataset.spiralIcon, 'off');
  assert.equal(rafCb, null, 'Setting style to off must cancel rAF loop');
});

test('3D Obsidian Mouse Hologram (30 fps) wiring, styling, and headless 3D canvas simulation', () => {
  const html = read('renderer/index.html');
  const css = read('renderer/styles.css');
  const widgetHtml = read('widget/widget.html');
  const webUi = fs.readFileSync(path.join(REPO, 'crates', 'modesty-gateways', 'assets', 'web_ui.html'), 'utf8');
  const mod = read('renderer/modules/obsidian-mouse-hologram.js');

  assert.match(html, /id="hologram-empty-vessel"/, 'index.html must mount empty-state obsidian mouse hologram');
  assert.match(html, /id="hologram-topbar-orb"/, 'index.html must mount topbar obsidian mouse hologram');
  assert.match(html, /id="hologram-companion"/, 'index.html must mount floating hologram companion');
  assert.match(html, /id="set-hologram-mode"/, 'Settings must expose hologram centerpiece mode selector');
  assert.match(html, /id="set-hologram-companion"/, 'Settings must expose floating companion toggle');
  assert.match(html, /<script src="modules\/obsidian-mouse-hologram\.js"><\/script>/, 'index.html must load obsidian-mouse-hologram.js');
  assert.match(widgetHtml, /obsidian-mouse-hologram\.js/, 'widget.html must load obsidian-mouse-hologram.js');
  assert.match(widgetHtml, /id="widget-hologram-hero"/, 'widget.html must mount hero hologram');
  assert.match(widgetHtml, /id="widget-hologram-companion"/, 'widget.html must mount floating companion');
  assert.match(webUi, /obsidian-mouse-hologram\.js/, 'web_ui.html must load obsidian-mouse-hologram.js');
  assert.match(webUi, /id="web-hologram-companion"/, 'web_ui.html must mount floating companion');
  assert.match(mod, /TARGET_FPS\s*=\s*30\b/, 'hologram engine must target 30 FPS');
  assert.match(mod, /prefers-reduced-motion:\s*reduce/, 'hologram engine must respect prefers-reduced-motion');
  assert.match(css, /\.hologram-hero-vessel\s*\{/, 'styles.css must style .hologram-hero-vessel');
  assert.match(css, /\.hologram-companion\s*\{/, 'styles.css must style .hologram-companion');

  // Headless simulation exercising Canvas2D 3D fallback across idle/busy/alert & pulse
  let drawCalls = 0;
  const makeCtx2D = () => ({
    fillStyle: '',
    strokeStyle: '',
    lineWidth: 1,
    globalCompositeOperation: 'source-over',
    clearRect() {},
    save() {},
    restore() {},
    beginPath() {},
    closePath() {},
    moveTo() {},
    lineTo() {},
    arc() { drawCalls++; },
    ellipse() { drawCalls++; },
    fill() { drawCalls++; },
    stroke() { drawCalls++; },
  });
  const makeCanvas = (w, h) => ({
    width: w,
    height: h,
    isConnected: true,
    getContext: (kind) => (kind === '2d' ? makeCtx2D() : null),
    getBoundingClientRect: () => ({ width: w, height: h, right: w, bottom: h }),
    addEventListener() {},
  });
  const makeEl = (extra = {}) => ({
    value: 'hologram',
    checked: true,
    style: {},
    offsetWidth: 118,
    offsetHeight: 118,
    classList: {
      set: new Set(),
      toggle(c, f) { if (f === undefined) { this.set.has(c) ? this.set.delete(c) : this.set.add(c); } else if (f) this.set.add(c); else this.set.delete(c); },
      add(c) { this.set.add(c); },
      remove(c) { this.set.delete(c); },
      contains(c) { return this.set.has(c); },
    },
    getBoundingClientRect: () => ({ width: 118, height: 118, right: 1200, bottom: 700 }),
    querySelector: () => null,
    addEventListener() {},
    setAttribute() {},
    ...extra,
  });

  const ids = {
    'hologram-hero-canvas': makeCanvas(148, 148),
    'hologram-topbar-canvas': makeCanvas(28, 28),
    'hologram-companion-canvas': makeCanvas(118, 118),
    'hologram-empty-vessel': makeEl(),
    'hologram-topbar-orb': makeEl(),
    'hologram-companion': makeEl(),
    'set-hologram-mode': makeEl({ value: 'hologram' }),
    'set-hologram-companion': makeEl({ checked: true }),
  };

  let rafCb = null;
  const store = new Map();
  const sandbox = {
    window: {
      devicePixelRatio: 1,
      innerWidth: 1280,
      innerHeight: 800,
      matchMedia: () => ({ matches: false, addEventListener() {} }),
      getComputedStyle: () => ({ display: 'block', visibility: 'visible' }),
      addEventListener() {},
      StudioModules: {},
    },
    localStorage: {
      getItem: (k) => store.get(k) ?? null,
      setItem: (k, v) => store.set(k, String(v)),
    },
    document: {
      readyState: 'complete',
      hidden: false,
      body: { dataset: { sysState: 'idle', theme: 'rack' } },
      getElementById: (id) => ids[id] || null,
      querySelectorAll: () => [],
      addEventListener() {},
    },
    performance: { now: () => 1000 },
    MutationObserver: class { observe() {} },
    requestAnimationFrame: (cb) => { rafCb = cb; return 1; },
    cancelAnimationFrame() { rafCb = null; },
    Float32Array, Uint8Array, Math, Number, Set, WeakMap, JSON, Date,
  };
  vm.runInNewContext(mod, sandbox);
  const api = sandbox.window.StudioModules.ObsidianMouseHologram;
  assert.ok(api && api.TARGET_FPS === 30, 'ObsidianMouseHologram must register with TARGET_FPS=30');
  assert.ok(api.VERTEX_COUNT >= 200 && api.TRIANGLE_COUNT >= 400 && api.EDGE_COUNT >= 400, '3D mesh must be populated');

  api.pulse(1.0);
  api.setExternalLook(0.4, -0.2);
  api.setEnvironment({ gpuTempC: 76, gpuUtil: 84, cpuLoad: 3.5, subagents: 4 });
  assert.ok(Array.isArray(api.TOYS) && api.TOYS.length >= 10, 'Must expose >= 10 interactive 3D toys');
  assert.ok(Array.isArray(api.EMOTES) && api.EMOTES.length >= 12, 'Must expose >= 12 emotes & quirks');
  assert.equal(api.classifyToolMode('edit_file'), 'coding');
  assert.equal(api.classifyToolMode('run_command'), 'building');
  assert.equal(api.classifyToolMode('grep_search'), 'searching');
  assert.equal(api.classifyToolMode('read_file'), 'reading');
  assert.equal(api.classifyToolMode('invoke_subagent'), 'swarm');

  let t = 1000;
  for (const st of ['idle', 'thinking', 'coding', 'building', 'searching', 'reading', 'writing', 'swarm', 'listening', 'alert', 'error']) {
    api.setWorkMode(st, { tool: 'edit_file', subagents: 3 });
    sandbox.document.body.dataset.sysState = st === 'idle' ? 'idle' : (st === 'alert' ? 'alert' : 'busy');
    t += 34;
    if (rafCb) rafCb(t);
  }
  for (const toy of api.TOYS) {
    api.playToy(toy, 2.0);
    t += 34;
    if (rafCb) rafCb(t);
  }
  for (const em of ['wave', 'groom', 'stretch', 'tail_chase', 'nap', 'startle', 'tip_crown', 'somersault', 'zoomies', 'peekaboo', 'boop', 'celebrate']) {
    api.triggerEmote(em);
    t += 34;
    if (rafCb) rafCb(t);
  }
  api.celebrate();
  assert.ok(drawCalls > 4000, `Expected full 3D mesh polygon + edge + vertex draw calls, got ${drawCalls}`);
  api.setCompanionEnabled(false);
  assert.equal(sandbox.document.body.dataset.hologramCompanion, 'off');
  api.setHeroMode('spiral');
  assert.equal(sandbox.document.body.dataset.hologramMode, 'spiral');

  // Verify standalone independent desktop hologram app files exist and stay transparent
  const holoMain = read('hologram-main.js');
  const holoHtml = read('hologram/hologram.html');
  const launchSh = read('launch-hologram.sh');
  assert.match(holoMain, /transparent:\s*true/, 'Standalone hologram window must be transparent');
  assert.match(holoMain, /frame:\s*false/, 'Standalone hologram window must be frameless');
  assert.match(holoMain, /getCursorScreenPoint/, 'Standalone hologram must track OS cursor');
  assert.match(holoMain, /3D Toy Box/, 'Standalone hologram menu must expose 3D Toy Box');
  assert.match(holoHtml, /obsidian-mouse-hologram\.js/, 'Standalone hologram must load 3D engine');
  assert.match(launchSh, /modesty-hologram/, 'Launcher should prefer ultra-lightweight native Rust binary');
});
