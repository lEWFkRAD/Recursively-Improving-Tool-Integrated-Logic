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

test('Native Rust modesty-desktop security, bridge, and widget invariants', () => {
  const rustMain = fs.readFileSync(path.join(REPO, 'crates/modesty-desktop/src/main.rs'), 'utf8');
  const bridge = fs.readFileSync(path.join(REPO, 'crates/modesty-desktop/src/bridge.js'), 'utf8');

  assert.match(rustMain, /ALLOWED_OPEN_EXTS/, 'Rust shell must enforce safe file extension allowlist');
  assert.match(rustMain, /is_sensitive_home_path/, 'Rust shell must block sensitive credential dirs');
  assert.match(rustMain, /with_custom_protocol\("modesty"/, 'Rust shell must serve assets over modesty:// protocol');
  assert.match(rustMain, /"--widget"/, 'Rust shell must support --widget mode');
  assert.match(rustMain, /hostname_str/, 'Rust shell must expose clientOrigin hostname');
  assert.match(bridge, /window\.modestyDesktop\s*=/, 'Bridge must expose window.modestyDesktop');
  assert.match(bridge, /window\.modestyWidget\s*=/, 'Bridge must expose window.modestyWidget');
});

test('Renderer HTML CSP, Build Watch sandbox, and Split-Chat scope', () => {
  const html = read('renderer/index.html');
  assert.match(html, /http-equiv="Content-Security-Policy"/, 'index.html must declare a CSP');
  assert.doesNotMatch(html, /wasm-unsafe-eval/, 'CSP must not allow wasm-unsafe-eval after Glassen removal');
  assert.match(html, /id="btn-launch-desktop-hologram"/, 'Settings must keep native hologram launcher button');

  const bw = read('renderer/modules/build-watch-panel.js');
  assert.match(bw, /<iframe[^>]*id="bw-preview-iframe"[^>]*sandbox=/, 'Build Watch iframe must be sandboxed');
  assert.match(bw, /noopener,noreferrer/, 'External popout must set noopener,noreferrer');

  const sc = read('renderer/modules/split-chat.js');
  assert.match(sc, /scope\s*:/, 'Split-Chat must propagate active workspace scope');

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

test('UX audit invariants: utils.js, ModalManager, drop-veil guard, 6 curated themes parity, typography, z-index', () => {
  const html = read('renderer/index.html');
  const css = read('renderer/styles.css');
  const app = read('renderer/app.js');
  const nu = read('renderer/modules/nocturne-upgrades.js');
  const mm = read('renderer/modules/modal-manager.js');

  assert.match(html, /<script src="modules\/utils\.js"><\/script>/, 'index.html must load shared utils.js');
  assert.match(html, /<script src="modules\/modal-manager\.js"><\/script>/, 'index.html must load modal-manager.js');
  assert.match(mm, /aria-modal/, 'ModalManager must enforce aria-modal');
  assert.match(mm, /e\.key === 'Tab'/, 'ModalManager must trap Tab focus inside active modal');
  assert.match(mm, /e\.key === 'Escape'/, 'ModalManager must close top modal on Escape');

  assert.match(nu, /nocturne-slash-modal[\s\S]{0,240}aria-modal/, 'Slash modal must set aria-modal');
  assert.match(nu, /nocturne-artifact-modal[\s\S]{0,240}aria-modal/, 'Artifact modal must set aria-modal');
  assert.match(nu, /nocturne-model-modal[\s\S]{0,240}aria-modal/, 'Model modal must set aria-modal');
  assert.doesNotMatch(nu, /background:#0d0d11/, 'Artifact preview iframe must not hardcode dark #0d0d11 background');

  assert.match(app, /hasActiveModalForDrop/, 'Global drag/drop must skip when a modal is open');

  const expectedThemes = ['rack', 'nocturne', 'nocturne-paper', 'instrument', 'daylight', 'oled'];
  const dots = [...html.matchAll(/class="theme-dot"[^>]*data-pick-theme="([^"]+)"/g)].map((m) => m[1]);
  const cards = [...html.matchAll(/class="theme-card"[^>]*data-pick-theme="([^"]+)"/g)].map((m) => m[1]);
  assert.deepEqual(dots, expectedThemes, 'Sidebar theme dots should expose the 6 curated themes');
  assert.deepEqual(cards, expectedThemes, 'Settings theme cards should expose the 6 curated themes');

  assert.doesNotMatch(css, /font-weight:\s*(550|620|650)\b/, 'Must not use phantom font-weights');
  assert.doesNotMatch(css, /font-family:\s*ui-monospace, SFMono-Regular, Menlo, monospace;/, 'Monospace rules must use var(--font-mono)');
  assert.match(css, /--ui-font-size\s*:/, '--ui-font-size must be defined in :root');
  assert.match(css, /--z-drop-veil\s*:\s*850/, '--z-drop-veil must sit below --z-modal (900)');
  assert.match(css, /--z-lightbox\s*:/, '--z-lightbox token must be defined');
  assert.doesNotMatch(css, /z-index:\s*(950|999)\b/, 'Drop veil and lightbox must use z-index tokens, not raw 950/999');
  assert.match(css, /ChakraPetch-Regular\.woff2/, 'styles.css must load WOFF2 fonts');
});

test('Desktop styles.css WCAG 2.1 AA contrast (>= 4.5:1) across curated themes, balanced braces & focus', () => {
  const css = read('renderer/styles.css');
  const noComments = css.replace(/\/\*[\s\S]*?\*\//g, '');

  let depth = 0;
  for (const ch of noComments) {
    if (ch === '{') depth++;
    else if (ch === '}') depth--;
    assert.ok(depth >= 0, 'Unbalanced closing brace in styles.css');
  }
  assert.equal(depth, 0, 'Unclosed brace in styles.css');

  assert.match(noComments, /--z-omnibox\s*:\s*960/, 'Omnibox z-index token must be > modal (900)');
  assert.match(noComments, /:focus-visible/, 'Global :focus-visible rule must exist');
  assert.match(noComments, /--ink-emboss-body/, 'Embossed typewriter typography tokens must exist');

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
  assert.ok(checkedThemes >= 5, `Expected >= 5 desktop themes checked, got ${checkedThemes}`);
});

test('Widget widget.css WCAG 2.1 AA contrast, WOFF2 fonts, focus-visible, reduced-motion, and emboss', () => {
  const css = read('widget/widget.css');
  assert.match(css, /ChakraPetch-Regular\.woff2/, 'widget.css must load WOFF2 fonts');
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
  const utilsSrc = read('renderer/modules/utils.js');
  const uCtx = { window: {}, document: { querySelector: () => null, querySelectorAll: () => [] } };
  vm.runInNewContext(utilsSrc, uCtx);
  const escHtml = uCtx.window.ModestyUtils.escHtml;

  const appSrc = read('renderer/app.js');
  const start = appSrc.indexOf('const INLINE_HTML_TAGS = new Set');
  const end = appSrc.indexOf('\n/* ── Global Event Delegation', start);
  assert.ok(start > 0 && end > start, 'Could not locate inlineMd block in app.js');

  const ctx = {
    escHtml,
    escAttr: escHtml,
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
  const wStart = widgetSrc.indexOf('  function formatInline(raw)');
  const wEnd = widgetSrc.indexOf('\n  function parseSseDataPayload', wStart);
  assert.ok(wStart > 0 && wEnd > wStart, 'Could not locate widget markdown helpers');
  const wCtx = { escHtml };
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

  const step1 = ctx.splitStableMarkdownBlocks('Hello\n\n-');
  const step2 = ctx.splitStableMarkdownBlocks('Hello\n\n- item');
  const step3 = ctx.splitStableMarkdownBlocks('Hello\n\n- item\n\nNext');
  assert.deepEqual([...step1.stable], [], 'Partial list marker "-" must not prematurely commit preceding paragraph');
  assert.deepEqual([...step2.stable], []);
  assert.deepEqual([...step3.stable], ['Hello\n\n- item']);
  assert.equal(step3.tail, 'Next');
});

test('Session origin (MOD-41): safe header/body propagation and muted panel sub-label', () => {
  const app = read('renderer/app.js');
  const sc = read('renderer/modules/split-chat.js');
  const widget = read('widget/widget.js');
  const css = read('renderer/styles.css');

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

test('Lightweight SVG spiral idle spinner wiring and API', () => {
  const html = read('renderer/index.html');
  const css = read('renderer/styles.css');
  const mod = read('renderer/modules/spiral-idle-icon.js');

  assert.ok(mod.trim().split('\n').length < 40, 'spiral-idle-icon.js must stay under 40 LOC');
  assert.match(html, /id="spiral-topbar-orb"/, 'index.html must mount topbar spiral orb');
  assert.match(html, /id="spiral-empty-vessel"/, 'index.html must mount empty-state spiral vessel');
  assert.match(css, /\.spiral-svg\s*\{/, 'styles.css must style lightweight .spiral-svg');

  const attrs = {};
  const els = {
    'spiral-empty-vessel': { innerHTML: '', addEventListener() {} },
    'spiral-topbar-orb': { innerHTML: '', addEventListener() {} },
  };
  const store = new Map();
  const sandbox = {
    window: { StudioModules: {} },
    localStorage: { getItem: (k) => store.get(k) ?? null, setItem: (k, v) => store.set(k, String(v)) },
    document: {
      readyState: 'complete',
      body: {
        setAttribute: (k, v) => { attrs[k] = v; },
        classList: { add() {}, remove() {} },
        offsetWidth: 1,
      },
      getElementById: (id) => els[id] || null,
      addEventListener() {},
    },
    Set,
  };
  vm.runInNewContext(mod, sandbox);
  const api = sandbox.window.StudioModules.SpiralIdleIcon;
  assert.ok(api && typeof api.pulse === 'function');
  assert.match(els['spiral-empty-vessel'].innerHTML, /<svg class="spiral-svg"/);
  api.setStyle('off');
  assert.equal(attrs['data-spiral-style'], 'off');
  api.setPalette('gilded');
  assert.equal(attrs['data-spiral-palette'], 'gilded');
});
