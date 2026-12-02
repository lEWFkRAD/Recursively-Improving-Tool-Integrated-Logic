const { app, BrowserWindow, Menu, ipcMain, shell } = require('electron');
const { spawn } = require('child_process');
const http = require('http');
const os = require('os');
const path = require('path');
const fs = require('fs');

const BIND_ADDR = process.env.MODESTY_BIND || '127.0.0.1:8790';
const API_BASE = process.env.MODESTY_URL || `http://${BIND_ADDR}`;
const BIN_PATH = process.env.MODESTY_BIN || path.resolve(__dirname, '..', 'target', 'release', 'modesty');

let mainWindow = null;
let backendProc = null;

function pingBackend(url) {
  return new Promise((resolve) => {
    const req = http.get(`${url}/api/health`, { timeout: 800 }, (res) => {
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
  fs.mkdirSync(path.dirname(PREFS_PATH), { recursive: true });
  fs.writeFileSync(PREFS_PATH, JSON.stringify(next, null, 2));
  return next;
}

const ACTIVE_GLASS_WINDOW =
  process.env.MODESTY_GLASS_WINDOW === '1' || Boolean(loadDesktopPrefs().glassWindow);

if (ACTIVE_GLASS_WINDOW) {
  app.commandLine.appendSwitch('enable-transparent-visuals');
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
      sandbox: false,
    },
  });

  mainWindow.loadFile(path.join(__dirname, 'renderer', 'index.html'));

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
    if (params.linkURL) {
      if (template.length) template.push({ type: 'separator' });
      template.push({
        label: 'Open Link',
        click: () => shell.openExternal(params.linkURL),
      });
    }
    if (template.length) {
      Menu.buildFromTemplate(template).popup();
    }
  });

  mainWindow.webContents.setWindowOpenHandler(({ url }) => {
    shell.openExternal(url);
    return { action: 'deny' };
  });

  mainWindow.on('closed', () => {
    mainWindow = null;
  });
}

ipcMain.handle('modesty:get-config', () => ({
  apiBase: API_BASE,
  bindAddr: BIND_ADDR,
  homeDir: os.homedir(),
  glassWindow: ACTIVE_GLASS_WINDOW,
  glassWindowSaved: Boolean(loadDesktopPrefs().glassWindow),
}));

ipcMain.handle('modesty:set-glass-window', (_event, enabled) => {
  const saved = saveDesktopPrefs({ glassWindow: Boolean(enabled) });
  return { ok: true, glassWindowSaved: Boolean(saved.glassWindow), needsRelaunch: Boolean(saved.glassWindow) !== ACTIVE_GLASS_WINDOW };
});

ipcMain.handle('modesty:relaunch', () => {
  app.relaunch({
    args: ['--no-sandbox', '--enable-transparent-visuals', __dirname],
  });
  app.exit(0);
  return true;
});

ipcMain.handle('modesty:read-html-file', (_event, rawPath) => {
  try {
    let p = String(rawPath || '').trim();
    if (p.startsWith('file://')) p = decodeURIComponent(p.slice(7));
    if (p.startsWith('~/')) p = path.join(os.homedir(), p.slice(2));
    const resolved = path.resolve(p);
    const home = os.homedir();
    if (!resolved.startsWith(home + path.sep) && !resolved.startsWith('/tmp/')) {
      return { ok: false, error: 'Path outside home or /tmp' };
    }
    const ext = path.extname(resolved).toLowerCase();
    if (!['.html', '.htm', '.svg'].includes(ext)) {
      return { ok: false, error: `Unsupported preview extension: ${ext}` };
    }
    const content = fs.readFileSync(resolved, 'utf8');
    return { ok: true, path: resolved, content };
  } catch (err) {
    return { ok: false, error: err.message };
  }
});

ipcMain.handle('modesty:open-path', (_event, target) => {
  const s = String(target || '').trim();
  if (!s) return false;
  if (/^https?:\/\//i.test(s)) {
    shell.openExternal(s);
    return true;
  }
  let p = s.startsWith('file://') ? decodeURIComponent(s.slice(7)) : s;
  if (p.startsWith('~/')) p = path.join(os.homedir(), p.slice(2));
  shell.openPath(p);
  return true;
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

app.on('window-all-closed', () => {
  if (backendProc) {
    backendProc.kill('SIGTERM');
    backendProc = null;
  }
  if (process.platform !== 'darwin') app.quit();
});
