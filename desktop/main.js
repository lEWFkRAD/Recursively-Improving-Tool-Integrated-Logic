const { app, BrowserWindow, Menu, ipcMain, shell } = require('electron');
const { spawn } = require('child_process');
const http = require('http');
const https = require('https');
const os = require('os');
const path = require('path');
const fs = require('fs');
const { fileURLToPath } = require('url');

const BIND_ADDR = process.env.MODESTY_BIND || '127.0.0.1:8790';
// Gateway endpoint: MODESTY_URL / MODESTY_TOKEN env win; otherwise
// gatewayUrl / gatewayToken from ~/.modesty/desktop-prefs.json are
// applied below (after the prefs helpers), so a packaged app can be
// pointed at a remote gateway with no local binary present.
let API_BASE = process.env.MODESTY_URL || `http://${BIND_ADDR}`;
let API_TOKEN = process.env.MODESTY_TOKEN || "";
const BIN_PATH = process.env.MODESTY_BIN || path.resolve(__dirname, '..', 'target', 'release', 'modesty');
const INDEX_HTML_PATH = path.join(__dirname, 'renderer', 'index.html');
const INDEX_HTML_REAL = (() => {
  try {
    return fs.realpathSync(INDEX_HTML_PATH);
  } catch {
    return path.resolve(INDEX_HTML_PATH);
  }
})();

const MAX_HTML_PREVIEW_BYTES = 5 * 1024 * 1024;
const BLOCKED_OPEN_EXTS = new Set([
  '.desktop',
  '.sh',
  '.bash',
  '.zsh',
  '.appimage',
  '.run',
  '.bin',
  '.py',
  '.js',
  '.mjs',
  '.exe',
  '.bat',
  '.cmd',
]);

let mainWindow = null;
let backendProc = null;

function parseSafeExternalUrl(raw) {
  try {
    const u = new URL(String(raw || '').trim());
    if (u.protocol === 'http:' || u.protocol === 'https:') {
      return u.href;
    }
  } catch {}
  return null;
}

function isAllowedRendererNavigation(rawUrl) {
  try {
    const u = new URL(String(rawUrl || ''));
    if (u.protocol !== 'file:') return false;
    const targetPath = fileURLToPath(u);
    const resolved = fs.realpathSync(targetPath);
    return resolved === INDEX_HTML_REAL;
  } catch {
    return false;
  }
}

function isWithinDir(targetPath, rootDir) {
  return targetPath === rootDir || targetPath.startsWith(rootDir + path.sep);
}

function killBackendProc() {
  const proc = backendProc;
  backendProc = null;
  if (!proc || proc.killed || proc.exitCode !== null) return;
  try {
    proc.kill('SIGTERM');
  } catch {
    return;
  }
  const forceTimer = setTimeout(() => {
    try {
      if (proc.exitCode === null && proc.signalCode === null) {
        proc.kill('SIGKILL');
      }
    } catch {}
  }, 1500);
  if (typeof forceTimer.unref === 'function') {
    forceTimer.unref();
  }
}

function pingBackend(url) {
  return new Promise((resolve) => {
    let parsed;
    try {
      parsed = new URL(`${String(url || '').replace(/\/+$/, '')}/api/health`);
    } catch {
      resolve(false);
      return;
    }
    const client = parsed.protocol === 'https:' ? https : parsed.protocol === 'http:' ? http : null;
    if (!client) {
      resolve(false);
      return;
    }
    const headers = API_TOKEN ? { Authorization: `Bearer ${API_TOKEN}` } : {};
    const req = client.get(parsed, { timeout: 800, headers }, (res) => {
      res.resume();
      resolve(res.statusCode === 200);
    });
    req.on('error', () => resolve(false));
    req.on('timeout', () => {
      req.destroy();
      resolve(false);
    });
  });
}

async function ensureBackend() {
  if (await pingBackend(API_BASE)) {
    return true;
  }
  const isLoopbackBase = /^https?:\/\/(127\.0\.0\.1|localhost|\[::1\])(?::\d+)?(?:\/|$)/.test(API_BASE);
  if (!isLoopbackBase) {
    console.error(`[modesty-desktop] remote gateway ${API_BASE} unreachable; not spawning a local backend`);
    return false;
  }
  if (!fs.existsSync(BIN_PATH)) {
    console.error(`[modesty-desktop] binary not found at ${BIN_PATH}`);
    return false;
  }
  backendProc = spawn(BIN_PATH, ['serve', '--bind', BIND_ADDR], {
    stdio: ['ignore', 'pipe', 'pipe'],
    env: { ...process.env },
  });
  backendProc.stdout.on('data', (d) => process.stdout.write(`[modesty] ${d}`));
  backendProc.stderr.on('data', (d) => process.stderr.write(`[modesty] ${d}`));
  backendProc.on('exit', (code) => {
    console.log(`[modesty-desktop] backend exited (${code})`);
    backendProc = null;
  });

  for (let i = 0; i < 40; i++) {
    await new Promise((r) => setTimeout(r, 75));
    if (await pingBackend(API_BASE)) return true;
  }
  console.error('[modesty-desktop] backend health check timed out; stopping spawned process');
  killBackendProc();
  return false;
}

const PREFS_PATH = path.join(os.homedir(), '.modesty', 'desktop-prefs.json');

function loadDesktopPrefs() {
  try {
    return JSON.parse(fs.readFileSync(PREFS_PATH, 'utf8')) || {};
  } catch {
    return {};
  }
}

function saveDesktopPrefs(patch) {
  const cur = loadDesktopPrefs();
  const next = { ...cur, ...patch };
  const dir = path.dirname(PREFS_PATH);
  const tmpPath = `${PREFS_PATH}.tmp.${process.pid}.${Date.now()}`;
  try {
    fs.mkdirSync(dir, { recursive: true });
    fs.writeFileSync(tmpPath, JSON.stringify(next, null, 2), { mode: 0o600 });
    fs.renameSync(tmpPath, PREFS_PATH);
    return next;
  } catch (err) {
    console.error(`[modesty-desktop] failed to save desktop prefs: ${err.message}`);
    try {
      if (fs.existsSync(tmpPath)) fs.unlinkSync(tmpPath);
    } catch {}
    return cur;
  }
}

// Apply a saved remote gateway when the env did not choose one.
const SAVED_PREFS = loadDesktopPrefs();
if (!process.env.MODESTY_URL && SAVED_PREFS.gatewayUrl) {
  API_BASE = String(SAVED_PREFS.gatewayUrl).replace(/\/+$/, "");
}
if (!API_TOKEN && SAVED_PREFS.gatewayToken) {
  API_TOKEN = String(SAVED_PREFS.gatewayToken);
}

const ACTIVE_GLASS_WINDOW =
  process.env.MODESTY_GLASS_WINDOW === '1' || Boolean(loadDesktopPrefs().glassWindow);

// Glassen elastic-glass chrome (renderer/modules/glassen-ui.js):
// on unless MODESTY_GLASS=0 or the glassenUi desktop pref is false.
const ACTIVE_GLASSEN_UI =
  process.env.MODESTY_GLASS !== '0' && loadDesktopPrefs().glassenUi !== false;

if (ACTIVE_GLASS_WINDOW) {
  app.commandLine.appendSwitch('enable-transparent-visuals');
}

// Linux: keep Chromium off the system Mesa/EGL stack for GPU compositing.
// On Omarchy (Mesa 26.2.5 Gallium, hybrid Intel Iris Xe + NVIDIA) the GPU
// process aborts inside dri_create_fence_fd via EGL_CreateSyncKHR and
// Chromium respawns it endlessly, so the window never becomes usable
// (repeated SIGABRT coredumps, 2026-12-04). Software rendering avoids the
// Mesa EGL path entirely; this UI does not need GPU acceleration.
if (process.platform === 'linux') {
  app.disableHardwareAcceleration();
}

// Linux/Wayland: run on native Wayland instead of XWayland when a Wayland
// session is present; XWayland compositing of this window costs a pinned
// CPU core in the renderer (observed 2026-12-04 on Omarchy/Hyprland).
if (process.platform === 'linux' && process.env.WAYLAND_DISPLAY) {
  app.commandLine.appendSwitch('ozone-platform', 'wayland');
}

function createWindow() {
  mainWindow = new BrowserWindow({
    width: 1340,
    height: 860,
    minWidth: 920,
    minHeight: 620,
    title: 'Modesty',
    icon: path.join(__dirname, 'icon.png'),
    transparent: ACTIVE_GLASS_WINDOW,
    backgroundColor: ACTIVE_GLASS_WINDOW ? '#00000000' : '#1c1816',
    autoHideMenuBar: true,
    webPreferences: {
      preload: path.join(__dirname, 'preload.js'),
      contextIsolation: true,
      nodeIntegration: false,
      sandbox: true,
    },
  });

  mainWindow.loadFile(INDEX_HTML_PATH);
  mainWindow.webContents.setZoomLevel(Math.log2(normalizeUiScale(loadDesktopPrefs().uiScale)));

  // Lock top-level navigation strictly to renderer/index.html
  mainWindow.webContents.on('will-navigate', (event, url) => {
    if (!isAllowedRendererNavigation(url)) {
      event.preventDefault();
    }
  });

  // Native right-click menu for Cut/Copy/Paste/Select All/Open Link
  mainWindow.webContents.on('context-menu', (_event, params) => {
    const template = [];
    const hasSelection = !!(params.selectionText && params.selectionText.trim());
    if (params.isEditable) {
      template.push({ label: 'Cut', role: 'cut' });
      template.push({ label: 'Copy', role: 'copy' });
      template.push({ label: 'Paste', role: 'paste' });
      template.push({ type: 'separator' });
      template.push({ label: 'Select All', role: 'selectAll' });
    } else if (hasSelection) {
      template.push({ label: 'Copy', role: 'copy' });
    }
    const safeLink = params.linkURL ? parseSafeExternalUrl(params.linkURL) : null;
    if (safeLink) {
      if (template.length) template.push({ type: 'separator' });
      template.push({
        label: 'Open Link',
        click: () => {
          shell.openExternal(safeLink);
        },
      });
    }
    if (template.length) {
      Menu.buildFromTemplate(template).popup();
    }
  });

  mainWindow.webContents.setWindowOpenHandler(({ url }) => {
    const safeUrl = parseSafeExternalUrl(url);
    if (safeUrl) {
      shell.openExternal(safeUrl);
    }
    return { action: 'deny' };
  });

  mainWindow.on('closed', () => {
    mainWindow = null;
  });
}

ipcMain.handle('modesty:get-config', () => ({
  apiBase: API_BASE,
  apiToken: API_TOKEN,
  bindAddr: BIND_ADDR,
  homeDir: os.homedir(),
  glassWindow: ACTIVE_GLASS_WINDOW,
  glassWindowSaved: Boolean(loadDesktopPrefs().glassWindow),
  glassenUi: ACTIVE_GLASSEN_UI,
  glassenUiSaved: loadDesktopPrefs().glassenUi !== false,
  uiScale: normalizeUiScale(loadDesktopPrefs().uiScale),
}));

ipcMain.handle('modesty:set-glass-window', (_event, enabled) => {
  const saved = saveDesktopPrefs({ glassWindow: Boolean(enabled) });
  return {
    ok: true,
    glassWindowSaved: Boolean(saved.glassWindow),
    needsRelaunch: Boolean(saved.glassWindow) !== ACTIVE_GLASS_WINDOW,
  };
});

ipcMain.handle('modesty:set-glassen-ui', (_event, enabled) => {
  const saved = saveDesktopPrefs({ glassenUi: Boolean(enabled) });
  return { ok: true, glassenUiSaved: saved.glassenUi !== false };
});

function normalizeUiScale(raw) {
  const n = Number(raw);
  if (!Number.isFinite(n) || n <= 0) return 1;
  return Math.min(2, Math.max(0.75, n));
}

ipcMain.handle('modesty:set-ui-scale', (_event, raw) => {
  const scale = normalizeUiScale(raw);
  const saved = saveDesktopPrefs({ uiScale: scale });
  return { ok: true, uiScale: saved.uiScale };
});

ipcMain.handle('modesty:relaunch', () => {
  const prefs = loadDesktopPrefs();
  const wantGlass = process.env.MODESTY_GLASS_WINDOW === '1' || Boolean(prefs.glassWindow);
  const relaunchArgs = ['--no-sandbox'];
  if (wantGlass) {
    relaunchArgs.push('--enable-transparent-visuals');
  }
  relaunchArgs.push(__dirname);
  app.relaunch({
    args: relaunchArgs,
  });
  app.exit(0);
  return true;
});

ipcMain.handle('modesty:read-html-file', (_event, rawPath) => {
  try {
    let p = String(rawPath || '').trim();
    if (!p) return { ok: false, error: 'Empty path' };
    if (p.startsWith('file://')) {
      try {
        p = decodeURIComponent(p.slice(7));
      } catch {
        return { ok: false, error: 'Malformed file URI' };
      }
    }
    if (p.startsWith('~/')) p = path.join(os.homedir(), p.slice(2));
    const resolved = fs.realpathSync(p);
    const homeReal = fs.realpathSync(os.homedir());
    const tmpReal = fs.realpathSync('/tmp');
    if (!resolved.startsWith(homeReal + path.sep) && !resolved.startsWith(tmpReal + path.sep)) {
      return { ok: false, error: 'Path outside home or /tmp' };
    }
    const ext = path.extname(resolved).toLowerCase();
    if (!['.html', '.htm', '.svg'].includes(ext)) {
      return { ok: false, error: `Unsupported preview extension: ${ext}` };
    }
    const st = fs.statSync(resolved);
    if (!st.isFile()) {
      return { ok: false, error: 'Preview target is not a regular file' };
    }
    if (st.size > MAX_HTML_PREVIEW_BYTES) {
      return { ok: false, error: 'File exceeds 5 MB preview limit' };
    }
    const content = fs.readFileSync(resolved, 'utf8');
    return { ok: true, path: resolved, content };
  } catch (err) {
    return { ok: false, error: err.message };
  }
});

ipcMain.handle('modesty:open-path', async (_event, target) => {
  const s = String(target || '').trim();
  if (!s) return false;
  const safeExternal = parseSafeExternalUrl(s);
  if (safeExternal) {
    await shell.openExternal(safeExternal);
    return true;
  }
  let p = s;
  if (p.startsWith('file://')) {
    try {
      p = decodeURIComponent(p.slice(7));
    } catch {
      return false;
    }
  }
  if (p === '~') p = os.homedir();
  else if (p.startsWith('~/')) p = path.join(os.homedir(), p.slice(2));

  let resolved;
  let homeReal;
  let st;
  try {
    resolved = fs.realpathSync(p);
    homeReal = fs.realpathSync(os.homedir());
    st = fs.statSync(resolved);
  } catch {
    return false;
  }

  if (!isWithinDir(resolved, homeReal)) {
    return false;
  }
  if (!st.isDirectory()) {
    if ((st.mode & 0o111) !== 0) {
      return false;
    }
    const ext = path.extname(resolved).toLowerCase();
    if (BLOCKED_OPEN_EXTS.has(ext)) {
      return false;
    }
  }
  const errMsg = await shell.openPath(resolved);
  return !errMsg;
});

app.whenReady().then(async () => {
  await ensureBackend();
  if (ACTIVE_GLASS_WINDOW && process.platform === 'linux') {
    await new Promise((r) => setTimeout(r, 150));
  }
  createWindow();

  app.on('activate', () => {
    if (BrowserWindow.getAllWindows().length === 0) createWindow();
  });
});

app.on('before-quit', () => {
  killBackendProc();
});

app.on('window-all-closed', () => {
  killBackendProc();
  if (process.platform !== 'darwin') app.quit();
});
