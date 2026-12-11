const { app, BrowserWindow, Menu, ipcMain, shell, session, nativeTheme } = require('electron');
const { spawn } = require('child_process');
const http = require('http');
const https = require('https');
const os = require('os');
const path = require('path');
const fs = require('fs');
const { fileURLToPath } = require('url');
const { pickOzonePlatform } = require('./linux-display');
const { createLogger } = require('./logger');
const { APP_USER_MODEL_ID } = require('./app-identity');
const {
  getDesktopPlatformTarget,
  getServerPlatformTarget,
  sanitizeSegment,
  resolveUpdateDownloadUrl,
  downloadAndVerifyUpdate,
} = require('./updater');
const DESKTOP_PKG = require('./package.json');

// Set before any window or notification exists so Windows attributes them
// to the Modesty shortcut instead of the generic electron.exe identity.
if (process.platform === 'win32') {
  app.setAppUserModelId(APP_USER_MODEL_ID);
}

const log = createLogger('modesty-desktop', { fileName: 'desktop.log' });
log.attachProcessHooks(app);

const BIND_ADDR = process.env.MODESTY_BIND || '127.0.0.1:8790';
// Gateway endpoint: MODESTY_URL / MODESTY_TOKEN env win; otherwise
// gatewayUrl / gatewayToken from ~/.modesty/desktop-prefs.json are
// applied below (after the prefs helpers), so a packaged app can be
// pointed at a remote gateway with no local binary present.
let API_BASE = String(process.env.MODESTY_URL || `http://${BIND_ADDR}`).replace(/\/+$/, '');
let API_TOKEN = process.env.MODESTY_TOKEN || '';
const BIN_NAME = process.platform === 'win32' ? 'modesty.exe' : 'modesty';
const BIN_PATH = (() => {
  if (process.env.MODESTY_BIN) return process.env.MODESTY_BIN;
  const candidates = [
    path.resolve(__dirname, '..', 'target', 'release', BIN_NAME),
    path.join(os.homedir(), '.local', 'bin', BIN_NAME),
  ];
  if (process.platform === 'win32' && process.env.LOCALAPPDATA) {
    candidates.push(path.join(process.env.LOCALAPPDATA, 'Modesty', 'bin', BIN_NAME));
  }
  for (const c of candidates) {
    try {
      if (fs.existsSync(c)) return c;
    } catch {}
  }
  return candidates[0];
})();
const INDEX_HTML_PATH = path.join(__dirname, 'renderer', 'index.html');
const INDEX_HTML_REAL = (() => {
  try {
    return fs.realpathSync(INDEX_HTML_PATH);
  } catch {
    return path.resolve(INDEX_HTML_PATH);
  }
})();

const MAX_HTML_PREVIEW_BYTES = 5 * 1024 * 1024;
// Strict allowlist of non-executable document/media/source extensions safe to
// open via shell.openPath. Any other extension (including .html, .svg, .exe,
// .sh, .msi, .ps1, .jar, .app, .dmg, .lnk) is revealed in the file manager
// via shell.showItemInFolder instead of executed.
const ALLOWED_OPEN_EXTS = new Set([
  '.txt', '.md', '.json', '.csv', '.pdf',
  '.png', '.jpg', '.jpeg', '.gif', '.webp',
  '.mp3', '.wav', '.mp4', '.mov',
  '.log', '.yaml', '.yml', '.toml',
  '.rs', '.js', '.ts', '.py', '.css', '.swift',
  '.c', '.h', '.cpp', '.go', '.sql',
  '.xlsx', '.docx', '.pptx',
]);
const ALLOWED_PERMISSIONS = new Set(['clipboard-sanitized-write', 'media']);

let mainWindow = null;
let backendProc = null;
let isQuitting = false;
let cachedDesktopPrefs = null;
const streamHttpAgent = new http.Agent({ keepAlive: true, maxSockets: Infinity });
const streamHttpsAgent = new https.Agent({ keepAlive: true, maxSockets: Infinity });
const activeStreams = new Map();

function abortStreamById(streamId) {
  const entry = activeStreams.get(streamId);
  if (!entry) return false;
  activeStreams.delete(streamId);
  try { entry.res?.destroy(); } catch {}
  try { entry.req?.destroy(); } catch {}
  return true;
}

function abortStreamsForSender(senderId) {
  for (const [id, entry] of Array.from(activeStreams.entries())) {
    if (entry.senderId === senderId) {
      abortStreamById(id);
    }
  }
}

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

function isAllowedFrameNavigation(url, isMainFrame) {
  if (isMainFrame) return isAllowedRendererNavigation(url);
  const s = String(url || '').trim();
  if (!s) return false;
  if (s === 'about:blank' || s === 'about:srcdoc') return true;
  if (/^(?:data|blob):/i.test(s)) return true;
  if (isAllowedRendererNavigation(s)) return true;
  try {
    const u = new URL(s);
    if (u.protocol === 'http:' || u.protocol === 'https:') {
      if (u.hostname === '127.0.0.1' || u.hostname === 'localhost' || u.hostname === '[::1]') {
        return true;
      }
      if (u.protocol === 'https:' && u.hostname.toLowerCase().endsWith('.ts.net')) {
        return true;
      }
      try {
        const apiOrigin = new URL(API_BASE).origin;
        if (u.origin === apiOrigin) return true;
      } catch {}
    }
  } catch {}
  return false;
}

function assertTrustedSender(event) {
  const frameUrl = event?.senderFrame?.url || '';
  if (!event?.senderFrame || !isAllowedRendererNavigation(frameUrl)) {
    throw new Error('Untrusted IPC sender');
  }
}

function isWithinDir(targetPath, rootDir) {
  return targetPath === rootDir || targetPath.startsWith(rootDir + path.sep);
}

const SENSITIVE_HOME_REL_PATHS = [
  '.ssh',
  '.gnupg',
  '.aws',
  '.kube',
  '.netrc',
  path.join('.modesty', 'master.key'),
  path.join('.modesty', 'vault.enc'),
];

function isSensitiveHomePath(resolvedPath, homeReal) {
  if (!isWithinDir(resolvedPath, homeReal)) return false;
  return SENSITIVE_HOME_REL_PATHS.some((rel) => {
    const blocked = path.join(homeReal, rel);
    return isWithinDir(resolvedPath, blocked);
  });
}

function getSpawnBindAddr() {
  try {
    const u = new URL(API_BASE);
    const host = u.hostname === 'localhost' ? '127.0.0.1' : u.hostname;
    const port = u.port || (u.protocol === 'https:' ? '443' : '80');
    return `${host}:${port}`;
  } catch {
    return BIND_ADDR;
  }
}

function killBackendProc({ keepAliveTimer = isQuitting } = {}) {
  const proc = backendProc;
  backendProc = null;
  if (!proc || proc.killed || proc.exitCode !== null || proc.signalCode !== null) {
    return Promise.resolve();
  }
  return new Promise((resolve) => {
    let settled = false;
    const done = () => {
      if (settled) return;
      settled = true;
      clearTimeout(forceTimer);
      resolve();
    };
    proc.once('exit', done);
    proc.once('error', done);
    try {
      proc.kill('SIGTERM');
    } catch {
      done();
      return;
    }
    const forceTimer = setTimeout(() => {
      try {
        if (proc.exitCode === null && proc.signalCode === null) {
          proc.kill('SIGKILL');
        }
      } catch {}
      done();
    }, 1500);
    if (!keepAliveTimer && typeof forceTimer.unref === 'function') {
      forceTimer.unref();
    }
  });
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
  const spawnBind = getSpawnBindAddr();
  let spawnFailed = false;
  const proc = spawn(BIN_PATH, ['serve', '--bind', spawnBind], {
    stdio: ['ignore', 'pipe', 'pipe'],
    env: { ...process.env },
    windowsHide: true,
  });
  backendProc = proc;
  proc.stdout.on('data', (d) => process.stdout.write(`[modesty] ${d}`));
  proc.stderr.on('data', (d) => process.stderr.write(`[modesty] ${d}`));
  proc.on('error', (err) => {
    spawnFailed = true;
    console.error(`[modesty-desktop] backend spawn error: ${err.message}`);
    if (backendProc === proc) backendProc = null;
  });
  proc.on('exit', (code, signal) => {
    console.log(`[modesty-desktop] backend exited (${code ?? signal})`);
    if (backendProc === proc) backendProc = null;
  });

  for (let i = 0; i < 40; i++) {
    if (spawnFailed || !backendProc || proc.exitCode !== null || proc.signalCode !== null) {
      console.error('[modesty-desktop] backend terminated before becoming healthy');
      return false;
    }
    await new Promise((r) => setTimeout(r, 75));
    if (await pingBackend(API_BASE)) return true;
  }
  console.error('[modesty-desktop] backend health check timed out; stopping spawned process');
  await killBackendProc();
  return false;
}

const PREFS_PATH = path.join(os.homedir(), '.modesty', 'desktop-prefs.json');

function loadDesktopPrefs(forceReload = false) {
  if (!forceReload && cachedDesktopPrefs !== null) {
    return cachedDesktopPrefs;
  }
  try {
    cachedDesktopPrefs = JSON.parse(fs.readFileSync(PREFS_PATH, 'utf8')) || {};
  } catch {
    cachedDesktopPrefs = {};
  }
  return cachedDesktopPrefs;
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
    cachedDesktopPrefs = next;
    return next;
  } catch (err) {
    console.error(`[modesty-desktop] failed to save desktop prefs: ${err.message}`);
    try {
      if (fs.existsSync(tmpPath)) fs.unlinkSync(tmpPath);
    } catch {}
    return cur;
  }
}

// Single-instance lock: focus existing window instead of spawning duplicates.
const gotSingleInstanceLock = app.requestSingleInstanceLock();
if (!gotSingleInstanceLock) {
  app.quit();
} else {
  // Apply a saved remote gateway when the env did not choose one.
  const SAVED_PREFS = loadDesktopPrefs();
  if (!process.env.MODESTY_URL && SAVED_PREFS.gatewayUrl) {
    API_BASE = String(SAVED_PREFS.gatewayUrl).replace(/\/+$/, '');
  }
  if (!API_TOKEN && SAVED_PREFS.gatewayToken) {
    API_TOKEN = String(SAVED_PREFS.gatewayToken);
  }

  const ACTIVE_GLASS_WINDOW =
    process.env.MODESTY_GLASS_WINDOW === '1' || Boolean(SAVED_PREFS.glassWindow);

  // Glassen elastic-glass chrome (renderer/modules/glassen-ui.js):
  // on unless MODESTY_GLASS=0 or the glassenUi desktop pref is false.
  const ACTIVE_GLASSEN_UI =
    process.env.MODESTY_GLASS !== '0' && SAVED_PREFS.glassenUi !== false;

  if (ACTIVE_GLASS_WINDOW) {
    app.commandLine.appendSwitch('enable-transparent-visuals');
  }

  // Linux: keep Chromium off the system Mesa/EGL stack by default to avoid
  // GPU-process SIGABRT crashes (e.g. Mesa 26.2.5 hybrid Intel Iris Xe + NVIDIA
  // inside dri_create_fence_fd / EGL_CreateSyncKHR). Set MODESTY_ENABLE_GPU=1 to
  // opt in to hardware acceleration on Linux, or MODESTY_DISABLE_GPU=1 anywhere.
  if (
    process.env.MODESTY_DISABLE_GPU === '1' ||
    (process.platform === 'linux' && process.env.MODESTY_ENABLE_GPU !== '1')
  ) {
    app.disableHardwareAcceleration();
  }

  // Linux/Wayland: run on native Wayland instead of XWayland when a Wayland
  // session is present; XWayland compositing of this window costs a pinned
  // CPU core in the renderer (observed 2026-12-04 on Omarchy/Hyprland).
  // Exception (pure-NVIDIA -> XWayland, MODESTY_OZONE override): linux-display.js.
  const ozonePlatform = pickOzonePlatform();
  if (ozonePlatform) app.commandLine.appendSwitch('ozone-platform', ozonePlatform);

  function normalizeUiScale(raw) {
    const n = Number(raw);
    if (!Number.isFinite(n) || n <= 0) return 1;
    return Math.min(1.6, Math.max(0.8, n));
  }

  function getThemeIconPath() {
    const preferred = path.join(__dirname, nativeTheme.shouldUseDarkColors ? 'icon-dark.png' : 'icon-light.png');
    return fs.existsSync(preferred) ? preferred : path.join(__dirname, 'icon.png');
  }

  function applyThemeIcon() {
    const iconPath = getThemeIconPath();
    if (mainWindow && !mainWindow.isDestroyed() && typeof mainWindow.setIcon === 'function') {
      try { mainWindow.setIcon(iconPath); } catch {}
    }
    if (process.platform === 'darwin' && app.dock && typeof app.dock.setIcon === 'function') {
      try { app.dock.setIcon(iconPath); } catch {}
    }
  }

  function createWindow() {
    mainWindow = new BrowserWindow({
      width: 1340,
      height: 860,
      minWidth: 920,
      minHeight: 620,
      title: 'Modesty',
      icon: getThemeIconPath(),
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

    const initialScale = normalizeUiScale(loadDesktopPrefs().uiScale);
    const wcId = mainWindow.webContents.id;
    log.attachWebContentsHooks(mainWindow.webContents, 'main');
    mainWindow.webContents.on('destroyed', () => abortStreamsForSender(wcId));
    mainWindow.webContents.on('did-start-navigation', (_ev, _url, _inPlace, isMainFrame) => {
      if (isMainFrame) abortStreamsForSender(wcId);
    });
    mainWindow.webContents.on('did-finish-load', () => {
      if (mainWindow && !mainWindow.isDestroyed()) {
        mainWindow.webContents.setZoomFactor(normalizeUiScale(loadDesktopPrefs().uiScale));
      }
    });
    mainWindow.loadFile(INDEX_HTML_PATH).catch((err) => {
      log.error('failed to load renderer', err);
    });
    try {
      mainWindow.webContents.setZoomFactor(initialScale);
    } catch {}

    // Lock top-level navigation strictly to renderer/index.html
    mainWindow.webContents.on('will-navigate', (event, url) => {
      if (!isAllowedRendererNavigation(url)) {
        event.preventDefault();
      }
    });

    // Guard subframe navigations and deny all <webview> attachments
    mainWindow.webContents.on('will-frame-navigate', (details) => {
      if (!isAllowedFrameNavigation(details.url, details.isMainFrame)) {
        details.preventDefault();
      }
    });

    mainWindow.webContents.on('will-attach-webview', (event) => {
      event.preventDefault();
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
            shell.openExternal(safeLink).catch((err) => {
              console.error(`[modesty-desktop] openExternal failed: ${err.message}`);
            });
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
        shell.openExternal(safeUrl).catch((err) => {
          console.error(`[modesty-desktop] openExternal failed: ${err.message}`);
        });
      }
      return { action: 'deny' };
    });

    mainWindow.on('closed', () => {
      mainWindow = null;
    });
  }

  function getClientOrigin() {
    try {
      return String(os.hostname() || '').trim();
    } catch {
      return '';
    }
  }

  ipcMain.handle('modesty:get-config', (event) => {
    assertTrustedSender(event);
    const prefs = loadDesktopPrefs();
    return {
      apiBase: API_BASE,
      apiToken: API_TOKEN,
      bindAddr: getSpawnBindAddr(),
      homeDir: os.homedir(),
      clientOrigin: getClientOrigin(),
      glassWindow: ACTIVE_GLASS_WINDOW,
      glassWindowSaved: Boolean(prefs.glassWindow),
      glassenUi: ACTIVE_GLASSEN_UI,
      glassenUiSaved: prefs.glassenUi !== false,
      glassenUiPref: typeof prefs.glassenUi === 'boolean' ? prefs.glassenUi : null,
      uiScale: normalizeUiScale(prefs.uiScale),
      appVersion: String(DESKTOP_PKG.version || '0.1.0'),
      desktopPlatform: getDesktopPlatformTarget(),
      serverPlatform: getServerPlatformTarget(),
    };
  });

  ipcMain.handle('modesty:set-glass-window', (event, enabled) => {
    assertTrustedSender(event);
    const saved = saveDesktopPrefs({ glassWindow: Boolean(enabled) });
    return {
      ok: true,
      glassWindowSaved: Boolean(saved.glassWindow),
      needsRelaunch: Boolean(saved.glassWindow) !== ACTIVE_GLASS_WINDOW,
    };
  });

  ipcMain.handle('modesty:set-glassen-ui', (event, enabled) => {
    assertTrustedSender(event);
    const saved = saveDesktopPrefs({ glassenUi: Boolean(enabled) });
    return { ok: true, glassenUiSaved: saved.glassenUi !== false };
  });

  let uiScaleSaveTimer = null;
  let pendingUiScaleSave = null;
  app.on('will-quit', () => {
    if (uiScaleSaveTimer) {
      clearTimeout(uiScaleSaveTimer);
      uiScaleSaveTimer = null;
    }
    if (pendingUiScaleSave !== null) {
      saveDesktopPrefs({ uiScale: pendingUiScaleSave });
      pendingUiScaleSave = null;
    }
  });

  ipcMain.handle('modesty:set-ui-scale', (event, raw) => {
    assertTrustedSender(event);
    const scale = normalizeUiScale(raw);
    if (mainWindow && !mainWindow.isDestroyed()) {
      mainWindow.webContents.setZoomFactor(scale);
    }
    pendingUiScaleSave = scale;
    if (uiScaleSaveTimer) clearTimeout(uiScaleSaveTimer);
    uiScaleSaveTimer = setTimeout(() => {
      uiScaleSaveTimer = null;
      if (pendingUiScaleSave !== null) {
        saveDesktopPrefs({ uiScale: pendingUiScaleSave });
        pendingUiScaleSave = null;
      }
    }, 300);
    return { ok: true, uiScale: scale };
  });

  ipcMain.handle('modesty:launch-hologram', async (event) => {
    assertTrustedSender(event);
    try {
      // Prefer ultra-lightweight native Rust modesty-hologram binary when available
      if (process.env.MODESTY_HOLOGRAM_ELECTRON !== '1') {
        const rustCandidates = [
          path.join(__dirname, '..', 'target', 'release', 'modesty-hologram'),
          path.join(os.homedir(), '.local', 'bin', 'modesty-hologram'),
          path.join(__dirname, '..', 'target', 'debug', 'modesty-hologram'),
        ];
        const rustBin = rustCandidates.find((p) => {
          try { fs.accessSync(p, fs.constants.X_OK); return true; } catch { return false; }
        });
        if (rustBin) {
          const child = spawn(rustBin, [], {
            cwd: __dirname,
            detached: true,
            stdio: 'ignore',
          });
          child.unref();
          return { ok: true, backend: 'rust' };
        }
      }
      const holoScript = path.join(__dirname, 'hologram-main.js');
      if (!fs.existsSync(holoScript)) return { ok: false, error: 'hologram-main.js not found' };
      const args = [];
      if (process.argv.includes('--no-sandbox')) args.push('--no-sandbox');
      args.push('--enable-transparent-visuals', '--class=modesty-hologram', holoScript);
      const child = spawn(process.execPath, args, {
        cwd: __dirname,
        detached: true,
        stdio: 'ignore',
      });
      child.unref();
      return { ok: true, backend: 'electron' };
    } catch (err) {
      return { ok: false, error: err.message };
    }
  });

  ipcMain.handle('modesty:relaunch', async (event) => {
    assertTrustedSender(event);
    const prefs = loadDesktopPrefs();
    const wantGlass = process.env.MODESTY_GLASS_WINDOW === '1' || Boolean(prefs.glassWindow);
    const relaunchArgs = [];
    if (process.argv.includes('--no-sandbox')) {
      relaunchArgs.push('--no-sandbox');
    }
    if (wantGlass) {
      relaunchArgs.push('--enable-transparent-visuals');
    }
    relaunchArgs.push(__dirname);
    isQuitting = true;
    await killBackendProc({ keepAliveTimer: true });
    app.relaunch({ args: relaunchArgs });
    app.exit(0);
    return true;
  });

  ipcMain.handle('modesty:install-update', async (event, opts = {}) => {
    assertTrustedSender(event);
    const kind = String(opts?.kind || 'desktop').toLowerCase();
    const version = sanitizeSegment(opts?.version || 'latest', 'latest');
    const channel = String(opts?.channel || 'stable').toLowerCase() === 'canary' ? 'canary' : 'stable';
    const installUrl = String(opts?.installUrl || '').trim();
    const downloadPath = String(opts?.downloadPath || opts?.downloadUrl || '').trim();
    const expectedSha256 = String(opts?.sha256 || '').trim();
    const filename = String(opts?.filename || '').trim();

    if (kind === 'server' && BIN_PATH && fs.existsSync(BIN_PATH)) {
      return await new Promise((resolve) => {
        const args = ['update', 'install', '--url', API_BASE, '--channel', channel, '--dest', BIN_PATH];
        const child = spawn(BIN_PATH, args, {
          env: { ...process.env, ...(API_TOKEN ? { MODESTY_GATEWAY_TOKEN: API_TOKEN } : {}) },
          windowsHide: true,
        });
        let stdout = '';
        let stderr = '';
        child.stdout?.on('data', (d) => { stdout += d.toString(); });
        child.stderr?.on('data', (d) => { stderr += d.toString(); });
        child.on('error', (err) => {
          resolve({ ok: false, error: err.message });
        });
        child.on('close', (code) => {
          if (code === 0) {
            resolve({
              ok: true,
              verified: true,
              needsRelaunch: true,
              action: 'server-installed',
              message: stdout.trim() || `Updated Modesty server to v${version}. Restart to activate.`,
            });
          } else {
            resolve({
              ok: false,
              error: (stderr || stdout || `Updater exited with code ${code}`).trim(),
            });
          }
        });
      });
    }

    if (!downloadPath && installUrl) {
      let parsed;
      try {
        parsed = new URL(installUrl);
      } catch {
        return { ok: false, error: 'Invalid install URL' };
      }
      if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') {
        return { ok: false, error: 'Blocked unsupported install URL protocol' };
      }
      await shell.openExternal(parsed.toString());
      return {
        ok: true,
        action: 'opened-url',
        message: 'Opened update link in your browser.',
      };
    }

    let resolvedUrl;
    try {
      resolvedUrl = resolveUpdateDownloadUrl(API_BASE, downloadPath);
    } catch (err) {
      return { ok: false, error: err.message };
    }

    const destDir = path.join(os.tmpdir(), 'modesty-updates', kind, version);
    const inferredName = filename || path.basename(new URL(resolvedUrl).pathname) || `modesty-${version}.bin`;
    const sender = event.sender;
    try {
      const result = await downloadAndVerifyUpdate({
        url: resolvedUrl,
        destDir,
        filename: inferredName,
        expectedSha256,
        token: API_TOKEN,
        apiBase: API_BASE,
        onProgress: ({ receivedBytes, totalBytes }) => {
          if (!sender.isDestroyed()) {
            sender.send('modesty:update-progress', {
              kind,
              version,
              receivedBytes,
              totalBytes,
            });
          }
        },
      });

      const lower = result.savedPath.toLowerCase();
      let action = 'revealed';
      if (
        (process.platform === 'win32' && (lower.endsWith('.exe') || lower.endsWith('.msi'))) ||
        (process.platform === 'darwin' && (lower.endsWith('.dmg') || lower.endsWith('.pkg')))
      ) {
        const errText = await shell.openPath(result.savedPath);
        action = errText ? 'revealed' : 'launched-installer';
        if (errText) shell.showItemInFolder(result.savedPath);
      } else {
        shell.showItemInFolder(result.savedPath);
      }

      return {
        ok: true,
        verified: result.verified,
        sha256: result.sha256,
        bytes: result.bytes,
        savedPath: result.savedPath,
        action,
        needsRelaunch: action === 'launched-installer',
        message:
          action === 'launched-installer'
            ? `Verified v${version} and launched installer.`
            : `Verified v${version} and saved to ${result.savedPath}.`,
      };
    } catch (err) {
      return { ok: false, error: err?.message || String(err) };
    }
  });

  ipcMain.handle('modesty:read-html-file', (event, rawPath) => {
    assertTrustedSender(event);
    try {
      let p = String(rawPath || '').trim();
      if (!p) return { ok: false, error: 'Empty path' };
      if (/^file:\/\//i.test(p)) {
        try {
          p = fileURLToPath(p);
        } catch {
          return { ok: false, error: 'Malformed file URI' };
        }
      }
      if (p.startsWith('~/')) p = path.join(os.homedir(), p.slice(2));
      const resolved = fs.realpathSync(p);
      const homeReal = fs.realpathSync(os.homedir());
      let tmpReal;
      try {
        tmpReal = fs.realpathSync(os.tmpdir());
      } catch {
        tmpReal = path.resolve(os.tmpdir());
      }
      if (!isWithinDir(resolved, homeReal) && !isWithinDir(resolved, tmpReal)) {
        return { ok: false, error: 'Path outside home or temp directory' };
      }
      if (isSensitiveHomePath(resolved, homeReal)) {
        return { ok: false, error: 'Path is inside a protected credential directory' };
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

  ipcMain.handle('modesty:open-path', async (event, target) => {
    assertTrustedSender(event);
    const s = String(target || '').trim();
    if (!s) return false;
    const safeExternal = parseSafeExternalUrl(s);
    if (safeExternal) {
      try {
        await shell.openExternal(safeExternal);
        return true;
      } catch (err) {
        console.error(`[modesty-desktop] openExternal failed: ${err.message}`);
        return false;
      }
    }
    let p = s;
    if (/^file:\/\//i.test(p)) {
      try {
        p = fileURLToPath(p);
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

    if (!isWithinDir(resolved, homeReal) || isSensitiveHomePath(resolved, homeReal)) {
      return false;
    }
    if (!st.isDirectory()) {
      const ext = path.extname(resolved).toLowerCase();
      const isPosixExec = process.platform !== 'win32' && (st.mode & 0o111) !== 0;
      const isWinScript = process.platform === 'win32' && ext === '.js';
      if (isPosixExec || isWinScript || !ALLOWED_OPEN_EXTS.has(ext)) {
        shell.showItemInFolder(resolved);
        return true;
      }
    }
    const errMsg = await shell.openPath(resolved);
    return !errMsg;
  });

  ipcMain.handle('modesty:log-error', (event, payload) => {
    assertTrustedSender(event);
    const src = String(payload?.source || 'renderer').slice(0, 80);
    const msg = String(payload?.message || 'unknown renderer error').slice(0, 1000);
    const detail = payload?.detail ? String(payload.detail).slice(0, 2000) : '';
    log.error(`ipc:${src}: ${msg}`, detail || undefined);
    return true;
  });

  // Unlimited-socket HTTP/HTTPS streaming bridge for /api/* SSE turns so Electron never
  // hits Chromium's 6-connection-per-origin HTTP/1.1 cap when running 5+ concurrent sessions.
  ipcMain.handle('modesty:stream-open', (event, opts) => {
    assertTrustedSender(event);
    const streamId = String(opts?.streamId || '').trim();
    const reqPath = String(opts?.path || '').trim();
    const method = String(opts?.method || 'POST').toUpperCase();
    if (!streamId || streamId.length > 64) {
      return Promise.reject(new Error('Invalid streamId'));
    }
    if (!reqPath.startsWith('/api/') || reqPath.includes('..') || /[\r\n]/.test(reqPath)) {
      return Promise.reject(new Error('Disallowed stream path'));
    }
    if (!['GET', 'POST'].includes(method)) {
      return Promise.reject(new Error('Disallowed stream method'));
    }

    let targetUrl;
    try {
      targetUrl = new URL(`${API_BASE}${reqPath}`);
    } catch (err) {
      return Promise.reject(new Error(`Invalid gateway URL: ${err.message}`));
    }
    const client = targetUrl.protocol === 'https:' ? https : targetUrl.protocol === 'http:' ? http : null;
    if (!client) {
      return Promise.reject(new Error('Unsupported gateway protocol'));
    }

    const ALLOWED_REQ_HEADERS = new Set([
      'content-type',
      'authorization',
      'x-csrf-token',
      'x-basalt-scope',
      'x-modesty-client',
      'accept',
    ]);
    const outHeaders = {};
    const inHeaders = opts?.headers && typeof opts.headers === 'object' ? opts.headers : {};
    for (const [k, v] of Object.entries(inHeaders)) {
      const kl = k.toLowerCase();
      if (ALLOWED_REQ_HEADERS.has(kl) && v != null && !/[\r\n]/.test(String(v))) {
        outHeaders[k] = String(v);
      }
    }
    if (API_TOKEN && !Object.keys(outHeaders).some((k) => k.toLowerCase() === 'authorization')) {
      outHeaders.Authorization = `Bearer ${API_TOKEN}`;
    }
    if (!Object.keys(outHeaders).some((k) => k.toLowerCase() === 'accept')) {
      outHeaders.Accept = 'text/event-stream';
    }

    const bodyBuf = opts?.body != null ? Buffer.from(String(opts.body), 'utf8') : null;
    if (bodyBuf) {
      outHeaders['Content-Length'] = String(bodyBuf.length);
    }

    const sender = event.sender;
    const senderId = sender.id;
    const sendSafe = (channel, payload) => {
      try {
        if (!sender.isDestroyed()) sender.send(channel, payload);
      } catch {}
    };

    return new Promise((resolve, reject) => {
      let settled = false;
      const req = client.request(
        targetUrl,
        {
          method,
          headers: outHeaders,
          agent: targetUrl.protocol === 'https:' ? streamHttpsAgent : streamHttpAgent,
        },
        (res) => {
          const status = res.statusCode || 0;
          const ok = status >= 200 && status < 300;
          activeStreams.set(streamId, { req, res, senderId });

          res.on('data', (chunk) => {
            sendSafe('modesty:stream-chunk', { streamId, chunk: new Uint8Array(chunk) });
          });
          res.on('end', () => {
            activeStreams.delete(streamId);
            sendSafe('modesty:stream-end', { streamId });
          });
          res.on('error', (err) => {
            activeStreams.delete(streamId);
            log.warn(`stream ${streamId} response error`, err);
            sendSafe('modesty:stream-error', { streamId, message: err.message || 'Stream read error' });
          });

          if (!settled) {
            settled = true;
            resolve({ ok, status });
          }
        }
      );

      activeStreams.set(streamId, { req, res: null, senderId });

      req.on('error', (err) => {
        activeStreams.delete(streamId);
        if (!settled) {
          settled = true;
          reject(err);
        } else {
          sendSafe('modesty:stream-error', { streamId, message: err.message || 'Stream request error' });
        }
      });

      if (bodyBuf) req.write(bodyBuf);
      req.end();
    });
  });

  ipcMain.handle('modesty:stream-abort', (event, streamId) => {
    assertTrustedSender(event);
    return abortStreamById(String(streamId || ''));
  });

  app.on('second-instance', () => {
    if (mainWindow && !mainWindow.isDestroyed()) {
      if (mainWindow.isMinimized()) mainWindow.restore();
      mainWindow.show();
      mainWindow.focus();
    } else {
      createWindow();
      applyThemeIcon();
    }
  });

  app.whenReady()
    .then(async () => {
      // Lock down Chromium permission requests & checks to the trusted local renderer.
      session.defaultSession.setPermissionRequestHandler((webContents, permission, callback, details) => {
        const reqUrl = details?.requestingUrl || webContents?.getURL?.() || '';
        const trusted = isAllowedRendererNavigation(reqUrl);
        callback(trusted && ALLOWED_PERMISSIONS.has(permission));
      });
      session.defaultSession.setPermissionCheckHandler((webContents, permission, _requestingOrigin, details) => {
        const wcUrl = webContents?.getURL?.() || '';
        const reqUrl = details?.requestingUrl || wcUrl;
        const trusted = isAllowedRendererNavigation(wcUrl) && isAllowedRendererNavigation(reqUrl);
        return trusted && ALLOWED_PERMISSIONS.has(permission);
      });

      log.info('app ready', { apiBase: API_BASE, ozonePlatform: ozonePlatform || 'default' });
      await ensureBackend();
      if (ACTIVE_GLASS_WINDOW && process.platform === 'linux') {
        await new Promise((r) => setTimeout(r, 150));
      }
      createWindow();
      applyThemeIcon();
      nativeTheme.on('updated', applyThemeIcon);

      app.on('activate', async () => {
        if (BrowserWindow.getAllWindows().length === 0) {
          await ensureBackend();
          createWindow();
          applyThemeIcon();
        }
      });
    })
    .catch((err) => {
      log.error('fatal startup error', err);
      app.quit();
    });

  app.on('before-quit', () => {
    isQuitting = true;
    log.info('before-quit');
    for (const id of Array.from(activeStreams.keys())) {
      abortStreamById(id);
    }
    killBackendProc({ keepAliveTimer: true });
  });

  app.on('window-all-closed', () => {
    killBackendProc({ keepAliveTimer: process.platform !== 'darwin' });
    if (process.platform !== 'darwin') app.quit();
  });
}
