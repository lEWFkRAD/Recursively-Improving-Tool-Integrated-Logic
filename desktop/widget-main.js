const {
  app,
  BrowserWindow,
  Tray,
  Menu,
  ipcMain,
  globalShortcut,
  screen,
  nativeImage,
  nativeTheme,
  shell,
  session,
} = require('electron');
const { spawn } = require('child_process');
const http = require('http');
const https = require('https');
const os = require('os');
const path = require('path');
const fs = require('fs');
const { fileURLToPath } = require('url');
const { pickOzonePlatform } = require('./linux-display');
const { createLogger } = require('./logger');
const { WIDGET_APP_USER_MODEL_ID } = require('./app-identity');

// The widget is its own app on the taskbar, separate from the main window.
if (process.platform === 'win32') {
  app.setAppUserModelId(WIDGET_APP_USER_MODEL_ID);
}

const log = createLogger('modesty-widget', { fileName: 'widget.log' });
log.attachProcessHooks(app);

const BIND_ADDR = process.env.MODESTY_BIND || '127.0.0.1:8790';
const DESKTOP_PREFS_PATH = path.join(os.homedir(), '.modesty', 'desktop-prefs.json');
const WIDGET_PREFS_PATH = path.join(os.homedir(), '.modesty', 'widget-prefs.json');
const ICON_DARK_PATH = path.join(__dirname, 'icon-dark.png');
const ICON_LIGHT_PATH = path.join(__dirname, 'icon-light.png');
const ICON_FALLBACK_PATH = path.join(__dirname, 'icon.png');
function getThemeIconPath() {
  const preferred = nativeTheme.shouldUseDarkColors ? ICON_DARK_PATH : ICON_LIGHT_PATH;
  return fs.existsSync(preferred) ? preferred : ICON_FALLBACK_PATH;
}
const WIDGET_HTML_PATH = path.join(__dirname, 'widget', 'widget.html');
const WIDGET_HTML_REAL = (() => {
  try {
    return fs.realpathSync(WIDGET_HTML_PATH);
  } catch {
    return path.resolve(WIDGET_HTML_PATH);
  }
})();

// Single-instance lock so invoking the launcher toggles/focuses the existing widget.
app.setName('Modesty Widget');
const gotLock = app.requestSingleInstanceLock();
if (!gotLock) {
  app.quit();
} else {
  const ALLOWED_WIDGET_PERMISSIONS = new Set(['clipboard-sanitized-write']);

  function readJsonSafe(p) {
    try {
      return JSON.parse(fs.readFileSync(p, 'utf8')) || {};
    } catch {
      return {};
    }
  }

  function loadDesktopPrefs() {
    return readJsonSafe(DESKTOP_PREFS_PATH);
  }

  function loadWidgetPrefs() {
    const saved = readJsonSafe(WIDGET_PREFS_PATH);
    return {
      theme: typeof saved.theme === 'string' ? saved.theme : 'rack',
      compact: Boolean(saved.compact),
      pinned: saved.pinned !== false,
      allWorkspaces: saved.allWorkspaces !== false,
      x: Number.isFinite(saved.x) ? Math.round(saved.x) : null,
      y: Number.isFinite(saved.y) ? Math.round(saved.y) : null,
      sessionId: typeof saved.sessionId === 'string' ? saved.sessionId : null,
    };
  }

  function saveWidgetPrefs(patch) {
    const cur = loadWidgetPrefs();
    const next = { ...cur, ...patch };
    const dir = path.dirname(WIDGET_PREFS_PATH);
    const tmpPath = `${WIDGET_PREFS_PATH}.tmp.${process.pid}.${Date.now()}`;
    try {
      fs.mkdirSync(dir, { recursive: true });
      fs.writeFileSync(tmpPath, JSON.stringify(next, null, 2) + '\n', {
        encoding: 'utf8',
        mode: 0o600,
      });
      fs.renameSync(tmpPath, WIDGET_PREFS_PATH);
      return next;
    } catch (err) {
      console.error('[modesty-widget] failed to save prefs:', err.message);
      try {
        if (fs.existsSync(tmpPath)) fs.unlinkSync(tmpPath);
      } catch {}
      return cur;
    }
  }

  const desktopPrefs = loadDesktopPrefs();
  const API_BASE = String(
    process.env.MODESTY_URL ||
    (typeof desktopPrefs.gatewayUrl === 'string' && desktopPrefs.gatewayUrl.trim()) ||
    `http://${BIND_ADDR}`
  ).replace(/\/+$/, '');
  const API_TOKEN =
    process.env.MODESTY_TOKEN ||
    (typeof desktopPrefs.gatewayToken === 'string' ? desktopPrefs.gatewayToken.trim() : '');

  // Keep Chromium off Mesa/EGL on Linux by default (opt-in via MODESTY_ENABLE_GPU=1)
  // to avoid GPU-process aborts; keep transparent visuals on X11.
  if (
    process.env.MODESTY_DISABLE_GPU === '1' ||
    (process.platform === 'linux' && process.env.MODESTY_ENABLE_GPU !== '1')
  ) {
    app.disableHardwareAcceleration();
  }
  if (process.platform === 'linux') {
    app.commandLine.appendSwitch('enable-transparent-visuals');
    const ozonePlatform = pickOzonePlatform();
    if (ozonePlatform) app.commandLine.appendSwitch('ozone-platform', ozonePlatform);
  }

  const FULL_WIDTH = 388;
  const FULL_HEIGHT = 532;
  const COMPACT_WIDTH = 352;
  const COMPACT_HEIGHT = 122;
  const EDGE_MARGIN = 22;
  const SHORTCUT_ACCEL = process.env.MODESTY_WIDGET_SHORTCUT || 'CommandOrControl+Shift+M';

  let widgetWindow = null;
  let tray = null;
  let isQuitting = false;
  let prefs = loadWidgetPrefs();
  let saveBoundsTimer = null;

  function clearSaveBoundsTimer() {
    if (saveBoundsTimer) {
      clearTimeout(saveBoundsTimer);
      saveBoundsTimer = null;
    }
  }

  function parseSafeExternalUrl(raw) {
    try {
      const u = new URL(String(raw || '').trim());
      if (u.protocol === 'http:' || u.protocol === 'https:') return u.href;
    } catch {}
    return null;
  }

  function isAllowedWidgetNav(rawUrl) {
    try {
      const u = new URL(String(rawUrl || ''));
      if (u.protocol !== 'file:') return false;
      return fs.realpathSync(fileURLToPath(u)) === WIDGET_HTML_REAL;
    } catch {
      return false;
    }
  }

  function assertTrustedWidgetSender(event) {
    const frameUrl = event?.senderFrame?.url || '';
    if (!event?.senderFrame || !isAllowedWidgetNav(frameUrl)) {
      throw new Error('Untrusted widget IPC sender');
    }
  }

  function defaultPosition(width, height) {
    const wa = screen.getPrimaryDisplay().workArea;
    return {
      x: wa.x + wa.width - width - EDGE_MARGIN,
      y: wa.y + wa.height - height - EDGE_MARGIN,
    };
  }

  function clampPosition(x, y, width, height) {
    const safeW = Number.isFinite(width) && width > 0 ? Math.round(width) : FULL_WIDTH;
    const safeH = Number.isFinite(height) && height > 0 ? Math.round(height) : FULL_HEIGHT;
    const fallback = defaultPosition(safeW, safeH);
    const safeX = Number.isFinite(x) ? Math.round(x) : fallback.x;
    const safeY = Number.isFinite(y) ? Math.round(y) : fallback.y;
    const center = {
      x: Math.round(safeX + safeW / 2),
      y: Math.round(safeY + safeH / 2),
    };
    const display = screen.getDisplayNearestPoint(center);
    const wa = display.workArea;
    const maxX = Math.max(wa.x, wa.x + wa.width - safeW);
    const maxY = Math.max(wa.y, wa.y + wa.height - safeH);
    return {
      x: Math.min(maxX, Math.max(wa.x, safeX)),
      y: Math.min(maxY, Math.max(wa.y, safeY)),
    };
  }

  function reclampWidgetWindow() {
    if (!widgetWindow || widgetWindow.isDestroyed()) return;
    const cur = widgetWindow.getBounds();
    const clamped = clampPosition(cur.x, cur.y, cur.width, cur.height);
    if (clamped.x !== cur.x || clamped.y !== cur.y) {
      widgetWindow.setPosition(clamped.x, clamped.y, false);
      prefs = saveWidgetPrefs({ x: clamped.x, y: clamped.y });
    }
  }

  function applyWindowBehavior() {
    if (!widgetWindow || widgetWindow.isDestroyed()) return;
    try {
      widgetWindow.setAlwaysOnTop(Boolean(prefs.pinned), 'floating');
    } catch {}
    try {
      widgetWindow.setVisibleOnAllWorkspaces(Boolean(prefs.allWorkspaces), {
        visibleOnFullScreen: true,
      });
    } catch {}
  }

  function applyWindowSize(compact) {
    if (!widgetWindow || widgetWindow.isDestroyed()) return;
    const targetW = compact ? COMPACT_WIDTH : FULL_WIDTH;
    const targetH = compact ? COMPACT_HEIGHT : FULL_HEIGHT;
    const cur = widgetWindow.getBounds();
    const display = screen.getDisplayMatching(cur);
    const wa = display.workArea;
    const winCenterX = cur.x + cur.width / 2;
    const winCenterY = cur.y + cur.height / 2;
    const waCenterX = wa.x + wa.width / 2;
    const waCenterY = wa.y + wa.height / 2;

    // Anchor to whichever horizontal/vertical screen edge the widget is nearest.
    const nextX = winCenterX < waCenterX ? cur.x : cur.x + (cur.width - targetW);
    const nextY = winCenterY < waCenterY ? cur.y : cur.y + (cur.height - targetH);
    const clamped = clampPosition(nextX, nextY, targetW, targetH);

    // Temporarily enable resizable so Linux/Windows WMs permit programmatic setBounds.
    const wasResizable = widgetWindow.isResizable();
    try {
      if (!wasResizable) widgetWindow.setResizable(true);
      widgetWindow.setBounds(
        { x: clamped.x, y: clamped.y, width: targetW, height: targetH },
        false
      );
    } finally {
      if (!wasResizable && !widgetWindow.isDestroyed()) {
        widgetWindow.setResizable(false);
      }
    }
    prefs = saveWidgetPrefs({ compact: Boolean(compact), x: clamped.x, y: clamped.y });
  }

  function snapToCorner(corner) {
    if (!widgetWindow || widgetWindow.isDestroyed()) return;
    const cur = widgetWindow.getBounds();
    const wa = screen.getDisplayMatching(cur).workArea;
    let x = wa.x + wa.width - cur.width - EDGE_MARGIN;
    let y = wa.y + wa.height - cur.height - EDGE_MARGIN;
    if (corner === 'top-right') {
      y = wa.y + EDGE_MARGIN;
    } else if (corner === 'top-left') {
      x = wa.x + EDGE_MARGIN;
      y = wa.y + EDGE_MARGIN;
    } else if (corner === 'bottom-left') {
      x = wa.x + EDGE_MARGIN;
    }
    const clamped = clampPosition(x, y, cur.width, cur.height);
    widgetWindow.setPosition(clamped.x, clamped.y, false);
    prefs = saveWidgetPrefs({ x: clamped.x, y: clamped.y });
  }

  function hideWidgetWindow() {
    if (!widgetWindow || widgetWindow.isDestroyed()) return;
    clearSaveBoundsTimer();
    widgetWindow.hide();
    if (!widgetWindow.isDestroyed()) {
      widgetWindow.webContents.send('widget:hidden');
    }
    refreshTrayMenu();
  }

  function toggleWidgetVisibility(forceShow = false) {
    if (!widgetWindow || widgetWindow.isDestroyed()) {
      createWidgetWindow();
      return;
    }
    if (!forceShow && widgetWindow.isVisible()) {
      hideWidgetWindow();
    } else {
      widgetWindow.show();
      widgetWindow.focus();
      applyWindowBehavior();
      widgetWindow.webContents.send('widget:shown');
      refreshTrayMenu();
    }
  }

  function openFullModestyApp() {
    const launcher = path.join(__dirname, 'launch.sh');
    const useShellLauncher = process.platform !== 'win32' && fs.existsSync(launcher);
    const cmd = useShellLauncher ? launcher : process.execPath;
    const args = useShellLauncher ? [] : [__dirname];
    try {
      const child = spawn(cmd, args, {
        detached: true,
        stdio: 'ignore',
        env: { ...process.env },
      });
      child.on('error', (err) => {
        console.error('[modesty-widget] full app process error:', err.message);
      });
      child.unref();
      return true;
    } catch (err) {
      console.error('[modesty-widget] failed to launch full app:', err.message);
      return false;
    }
  }

  function createWidgetWindow() {
    const width = prefs.compact ? COMPACT_WIDTH : FULL_WIDTH;
    const height = prefs.compact ? COMPACT_HEIGHT : FULL_HEIGHT;
    const pos =
      prefs.x !== null && prefs.y !== null
        ? clampPosition(prefs.x, prefs.y, width, height)
        : defaultPosition(width, height);

    widgetWindow = new BrowserWindow({
      x: pos.x,
      y: pos.y,
      width,
      height,
      minWidth: COMPACT_WIDTH,
      minHeight: COMPACT_HEIGHT,
      maxWidth: 460,
      maxHeight: 680,
      title: 'Modesty Widget',
      icon: getThemeIconPath(),
      frame: false,
      transparent: true,
      backgroundColor: '#00000000',
      resizable: false,
      maximizable: false,
      minimizable: false,
      fullscreenable: false,
      skipTaskbar: true,
      hasShadow: false,
      type: process.platform === 'linux' ? 'utility' : undefined,
      alwaysOnTop: Boolean(prefs.pinned),
      webPreferences: {
        preload: path.join(__dirname, 'widget-preload.js'),
        contextIsolation: true,
        nodeIntegration: false,
        sandbox: true,
      },
    });

    applyWindowBehavior();
    log.attachWebContentsHooks(widgetWindow.webContents, 'widget');
    widgetWindow.loadFile(WIDGET_HTML_PATH).catch((err) => {
      log.error('failed to load widget HTML', err);
    });

    widgetWindow.webContents.on('will-navigate', (event, url) => {
      if (!isAllowedWidgetNav(url)) event.preventDefault();
    });

    widgetWindow.webContents.on('will-frame-navigate', (details) => {
      if (!isAllowedWidgetNav(details.url)) details.preventDefault();
    });

    widgetWindow.webContents.on('will-attach-webview', (event) => {
      event.preventDefault();
    });

    widgetWindow.webContents.setWindowOpenHandler(({ url }) => {
      const safeUrl = parseSafeExternalUrl(url);
      if (safeUrl) {
        shell.openExternal(safeUrl).catch((err) => {
          console.error('[modesty-widget] openExternal failed:', err.message);
        });
      }
      return { action: 'deny' };
    });

    widgetWindow.on('moved', () => {
      if (!widgetWindow || widgetWindow.isDestroyed()) return;
      clearSaveBoundsTimer();
      saveBoundsTimer = setTimeout(() => {
        saveBoundsTimer = null;
        if (!widgetWindow || widgetWindow.isDestroyed()) return;
        const b = widgetWindow.getBounds();
        prefs = saveWidgetPrefs({ x: b.x, y: b.y });
      }, 220);
    });

    widgetWindow.on('close', (event) => {
      clearSaveBoundsTimer();
      if (!isQuitting) {
        event.preventDefault();
        hideWidgetWindow();
      }
    });

    widgetWindow.on('closed', () => {
      clearSaveBoundsTimer();
      widgetWindow = null;
    });
  }

  function buildTrayIcon() {
    try {
      const img = nativeImage.createFromPath(getThemeIconPath());
      if (!img.isEmpty()) {
        return img.resize({ width: 22, height: 22, quality: 'best' });
      }
    } catch {}
    return nativeImage.createEmpty();
  }

  function applyThemeIcons() {
    const iconPath = getThemeIconPath();
    if (widgetWindow && !widgetWindow.isDestroyed() && typeof widgetWindow.setIcon === 'function') {
      try { widgetWindow.setIcon(iconPath); } catch {}
    }
    if (tray && !tray.isDestroyed()) {
      try { tray.setImage(buildTrayIcon()); } catch {}
    }
  }

  function refreshTrayMenu() {
    if (!tray) return;
    const visible = Boolean(widgetWindow && !widgetWindow.isDestroyed() && widgetWindow.isVisible());
    const menu = Menu.buildFromTemplate([
      {
        label: visible ? 'Hide Modesty Widget' : 'Show Modesty Widget',
        accelerator: SHORTCUT_ACCEL,
        click: () => toggleWidgetVisibility(false),
      },
      {
        label: prefs.compact ? 'Expand Card' : 'Compact Pill Mode',
        click: () => {
          const next = !prefs.compact;
          applyWindowSize(next);
          if (widgetWindow && !widgetWindow.isDestroyed()) {
            widgetWindow.webContents.send('widget:prefs', prefs);
          }
          refreshTrayMenu();
        },
      },
      { type: 'separator' },
      {
        label: 'Always on Top',
        type: 'checkbox',
        checked: Boolean(prefs.pinned),
        click: (item) => {
          prefs = saveWidgetPrefs({ pinned: Boolean(item.checked) });
          applyWindowBehavior();
          if (widgetWindow && !widgetWindow.isDestroyed()) {
            widgetWindow.webContents.send('widget:prefs', prefs);
          }
        },
      },
      {
        label: 'Show on All Workspaces',
        type: 'checkbox',
        checked: Boolean(prefs.allWorkspaces),
        click: (item) => {
          prefs = saveWidgetPrefs({ allWorkspaces: Boolean(item.checked) });
          applyWindowBehavior();
          if (widgetWindow && !widgetWindow.isDestroyed()) {
            widgetWindow.webContents.send('widget:prefs', prefs);
          }
        },
      },
      {
        label: 'Snap Position',
        submenu: [
          { label: 'Bottom Right', click: () => snapToCorner('bottom-right') },
          { label: 'Bottom Left', click: () => snapToCorner('bottom-left') },
          { label: 'Top Right', click: () => snapToCorner('top-right') },
          { label: 'Top Left', click: () => snapToCorner('top-left') },
        ],
      },
      {
        label: 'Theme',
        submenu: [
          { id: 'rack', label: 'M-01 Rack (Dark CNC)' },
          { id: 'instrument', label: 'OP-1 Instrument (Silver CNC)' },
          { id: 'fireside', label: 'Fireside' },
          { id: 'matcha', label: 'Matcha' },
          { id: 'twilight', label: 'Twilight' },
        ].map((t) => ({
          label: t.label,
          type: 'radio',
          checked: prefs.theme === t.id,
          click: () => {
            prefs = saveWidgetPrefs({ theme: t.id });
            if (widgetWindow && !widgetWindow.isDestroyed()) {
              widgetWindow.webContents.send('widget:prefs', prefs);
            }
            refreshTrayMenu();
          },
        })),
      },
      { type: 'separator' },
      {
        label: 'Open Full Modesty Desktop',
        click: () => openFullModestyApp(),
      },
      { type: 'separator' },
      {
        label: 'Quit Widget',
        click: () => {
          isQuitting = true;
          app.quit();
        },
      },
    ]);
    tray.setContextMenu(menu);
  }

  function createTray() {
    tray = new Tray(buildTrayIcon());
    tray.setToolTip('Modesty Desktop Widget');
    tray.on('click', () => toggleWidgetVisibility(false));
    tray.on('double-click', () => toggleWidgetVisibility(true));
    refreshTrayMenu();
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
      const req = client.get(parsed, { timeout: 900, headers }, (res) => {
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

  // IPC handlers (strict senderFrame validation on all widget:* channels)
  ipcMain.handle('widget:get-config', (event) => {
    assertTrustedWidgetSender(event);
    let clientOrigin = '';
    try {
      clientOrigin = String(os.hostname() || '').trim();
    } catch {
      clientOrigin = '';
    }
    return {
      apiBase: API_BASE,
      apiToken: API_TOKEN,
      clientOrigin,
      shortcut: SHORTCUT_ACCEL,
      platform: process.platform,
      prefs,
    };
  });

  ipcMain.handle('widget:set-prefs', (event, patch) => {
    assertTrustedWidgetSender(event);
    const clean = {};
    if (typeof patch?.theme === 'string') clean.theme = patch.theme;
    if (typeof patch?.pinned === 'boolean') clean.pinned = patch.pinned;
    if (typeof patch?.allWorkspaces === 'boolean') clean.allWorkspaces = patch.allWorkspaces;
    if (typeof patch?.sessionId === 'string' || patch?.sessionId === null) {
      clean.sessionId = patch.sessionId;
    }
    const compactChanged =
      typeof patch?.compact === 'boolean' && patch.compact !== prefs.compact;
    prefs = saveWidgetPrefs(clean);
    if (compactChanged) {
      applyWindowSize(patch.compact);
    }
    applyWindowBehavior();
    refreshTrayMenu();
    return prefs;
  });

  ipcMain.handle('widget:hide', (event) => {
    assertTrustedWidgetSender(event);
    hideWidgetWindow();
    return true;
  });

  ipcMain.handle('widget:snap', (event, corner) => {
    assertTrustedWidgetSender(event);
    snapToCorner(String(corner || 'bottom-right'));
    return prefs;
  });

  ipcMain.handle('widget:open-full-app', (event) => {
    assertTrustedWidgetSender(event);
    return openFullModestyApp();
  });

  ipcMain.handle('widget:quit', (event) => {
    assertTrustedWidgetSender(event);
    isQuitting = true;
    app.quit();
    return true;
  });

  ipcMain.handle('widget:log-error', (event, payload) => {
    assertTrustedWidgetSender(event);
    const src = String(payload?.source || 'widget').slice(0, 80);
    const msg = String(payload?.message || 'unknown widget error').slice(0, 1000);
    const detail = payload?.detail ? String(payload.detail).slice(0, 2000) : '';
    log.error(`ipc:${src}: ${msg}`, detail || undefined);
    return true;
  });

  app.on('second-instance', () => {
    toggleWidgetVisibility(true);
  });

  app.whenReady()
    .then(async () => {
      session.defaultSession.setPermissionRequestHandler((webContents, permission, callback, details) => {
        const reqUrl = details?.requestingUrl || webContents?.getURL?.() || '';
        const trusted = isAllowedWidgetNav(reqUrl);
        callback(trusted && ALLOWED_WIDGET_PERMISSIONS.has(permission));
      });
      session.defaultSession.setPermissionCheckHandler((webContents, permission, _origin, details) => {
        const wcUrl = webContents?.getURL?.() || '';
        const reqUrl = details?.requestingUrl || wcUrl;
        return isAllowedWidgetNav(wcUrl) && isAllowedWidgetNav(reqUrl) && ALLOWED_WIDGET_PERMISSIONS.has(permission);
      });

      log.info('widget ready', { apiBase: API_BASE });
      await pingBackend(API_BASE);
      if (process.platform === 'linux') {
        // Small settle delay for X11 transparent visual compositing
        await new Promise((r) => setTimeout(r, 120));
      }
      createWidgetWindow();
      createTray();
      nativeTheme.on('updated', applyThemeIcons);

      screen.on('display-removed', reclampWidgetWindow);
      screen.on('display-metrics-changed', reclampWidgetWindow);

      try {
        const registered = globalShortcut.register(SHORTCUT_ACCEL, () => {
          toggleWidgetVisibility(false);
        });
        if (!registered) {
          console.warn(`[modesty-widget] global shortcut ${SHORTCUT_ACCEL} could not be registered (already in use or unavailable on this compositor)`);
        }
      } catch (err) {
        console.warn('[modesty-widget] shortcut registration failed:', err.message);
      }
    })
    .catch((err) => {
      log.error('fatal startup error', err);
      app.quit();
    });

  app.on('will-quit', () => {
    log.info('will-quit');
    clearSaveBoundsTimer();
    globalShortcut.unregisterAll();
  });

  app.on('window-all-closed', () => {
    if (isQuitting) app.quit();
  });
}
