'use strict';
/* ── Modesty Standalone Independent Desktop Obsidian Mouse Hologram ──────────
   Frameless, 100%-transparent, always-on-top, all-workspaces Electron window
   hosting the 30 FPS ~50% translucent 3D Obsidian Mouse Hologram independently
   on the user's OS desktop.
     · Tracks global OS cursor smoothly so the mouse looks where you work
     · Connects directly to the local Modesty gateway daemon so it animates
       (paws typing, floating holo code console, ear perks, tail wag) while
       Modesty is coding, running jobs, thinking, or streaming
     · Optional gentle autonomous desktop roam/patrol + click-through ghost mode
     · Right-click menu & system tray + Ctrl+Shift+H toggle hotkey
   ─────────────────────────────────────────────────────────────────────────── */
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
} = require('electron');
const { spawn } = require('child_process');
const os = require('os');
const path = require('path');
const fs = require('fs');
const { fileURLToPath } = require('url');
const { pickOzonePlatform } = require('./linux-display');
const { createLogger } = require('./logger');
const { HOLOGRAM_APP_USER_MODEL_ID } = require('./app-identity');

if (process.platform === 'win32') {
  app.setAppUserModelId(HOLOGRAM_APP_USER_MODEL_ID);
}

const log = createLogger('modesty-hologram', { fileName: 'hologram.log' });
log.attachProcessHooks(app);

const BIND_ADDR = process.env.MODESTY_BIND || '127.0.0.1:8790';
const DESKTOP_PREFS_PATH = path.join(os.homedir(), '.modesty', 'desktop-prefs.json');
const HOLO_PREFS_PATH = path.join(os.homedir(), '.modesty', 'hologram-prefs.json');
const ICON_DARK_PATH = path.join(__dirname, 'icon-dark.png');
const ICON_LIGHT_PATH = path.join(__dirname, 'icon-light.png');
const ICON_FALLBACK_PATH = path.join(__dirname, 'icon.png');
const HOLO_HTML_PATH = path.join(__dirname, 'hologram', 'hologram.html');
const HOLO_HTML_REAL = (() => {
  try { return fs.realpathSync(HOLO_HTML_PATH); } catch { return path.resolve(HOLO_HTML_PATH); }
})();

const SIZES = { compact: 148, standard: 196, hero: 256 };

function getThemeIconPath() {
  const preferred = nativeTheme.shouldUseDarkColors ? ICON_DARK_PATH : ICON_LIGHT_PATH;
  return fs.existsSync(preferred) ? preferred : ICON_FALLBACK_PATH;
}

app.setName('Modesty Obsidian Mouse');
const gotLock = app.requestSingleInstanceLock();
if (!gotLock) {
  app.quit();
} else {
  function readJsonSafe(p) {
    try { return JSON.parse(fs.readFileSync(p, 'utf8')) || {}; } catch { return {}; }
  }

  function loadPrefs() {
    const s = readJsonSafe(HOLO_PREFS_PATH);
    return {
      sizePreset: (s.sizePreset && SIZES[s.sizePreset]) ? s.sizePreset : 'standard',
      pinned: s.pinned !== false,
      allWorkspaces: s.allWorkspaces !== false,
      roam: s.roam === true,
      quirks: s.quirks !== false,
      clickThrough: s.clickThrough === true,
      demoMode: typeof s.demoMode === 'string' ? s.demoMode : 'auto',
      x: Number.isFinite(s.x) ? Math.round(s.x) : null,
      y: Number.isFinite(s.y) ? Math.round(s.y) : null,
    };
  }

  function savePrefs(patch) {
    const next = { ...loadPrefs(), ...patch };
    const dir = path.dirname(HOLO_PREFS_PATH);
    const tmp = `${HOLO_PREFS_PATH}.tmp.${process.pid}.${Date.now()}`;
    try {
      fs.mkdirSync(dir, { recursive: true });
      fs.writeFileSync(tmp, JSON.stringify(next, null, 2) + '\n', { encoding: 'utf8', mode: 0o600 });
      fs.renameSync(tmp, HOLO_PREFS_PATH);
      return next;
    } catch {
      try { if (fs.existsSync(tmp)) fs.unlinkSync(tmp); } catch {}
      return next;
    }
  }

  const desktopPrefs = readJsonSafe(DESKTOP_PREFS_PATH);
  const API_BASE = String(
    process.env.MODESTY_URL ||
    (typeof desktopPrefs.gatewayUrl === 'string' && desktopPrefs.gatewayUrl.trim()) ||
    `http://${BIND_ADDR}`
  ).replace(/\/+$/, '');
  const API_TOKEN =
    process.env.MODESTY_TOKEN ||
    (typeof desktopPrefs.gatewayToken === 'string' ? desktopPrefs.gatewayToken.trim() : '');

  // Keep Linux transparent visuals safe; allow GPU opt-in via MODESTY_ENABLE_GPU=1
  if (
    process.env.MODESTY_DISABLE_GPU === '1' ||
    (process.platform === 'linux' && process.env.MODESTY_ENABLE_GPU !== '1')
  ) {
    app.disableHardwareAcceleration();
  }
  if (process.platform === 'linux') {
    app.commandLine.appendSwitch('enable-transparent-visuals');
    const ozone = pickOzonePlatform();
    if (ozone) app.commandLine.appendSwitch('ozone-platform', ozone);
  }

  let win = null;
  let tray = null;
  let prefs = loadPrefs();
  let isDragging = false;
  let isQuitting = false;
  let liveState = 'idle';
  let liveLabel = 'READY';
  let cursorTimer = null;
  let roamTimer = null;
  let roamPhase = 0;
  let roamAnchorX = null;
  let roamAnchorY = null;

  function windowPixelSize() {
    const s = SIZES[prefs.sizePreset] || SIZES.standard;
    return { w: s, h: s + 28 };
  }

  function clampToDisplays(x, y, w, h) {
    const displays = screen.getAllDisplays();
    const target = displays.find((d) => {
      const b = d.workArea;
      return x >= b.x - w / 2 && x <= b.x + b.width && y >= b.y - h / 2 && y <= b.y + b.height;
    }) || screen.getPrimaryDisplay();
    const wa = target.workArea;
    return {
      x: Math.round(Math.max(wa.x, Math.min(wa.x + wa.width - w, x))),
      y: Math.round(Math.max(wa.y, Math.min(wa.y + wa.height - h, y))),
    };
  }

  function assertSender(event) {
    try {
      const url = event?.senderFrame?.url || '';
      if (!url.startsWith('file://')) throw new Error('Untrusted origin');
      const p = fs.realpathSync(fileURLToPath(url));
      if (p !== HOLO_HTML_REAL) throw new Error('Untrusted file');
    } catch {
      throw new Error('Unauthorized IPC caller');
    }
  }

  function launchSibling(scriptName) {
    try {
      const electronBin = process.execPath;
      const scriptPath = path.join(__dirname, scriptName);
      if (!fs.existsSync(scriptPath)) return;
      const child = spawn(electronBin, [scriptPath], {
        cwd: __dirname,
        detached: true,
        stdio: 'ignore',
      });
      child.unref();
    } catch (err) {
      log.error('launch-sibling', err.message);
    }
  }

  function applyWindowPrefs() {
    if (!win || win.isDestroyed()) return;
    const { w, h } = windowPixelSize();
    const bounds = win.getBounds();
    const clamped = clampToDisplays(bounds.x, bounds.y, w, h);
    win.setBounds({ x: clamped.x, y: clamped.y, width: w, height: h });
    win.setAlwaysOnTop(prefs.pinned, 'floating');
    try { win.setVisibleOnAllWorkspaces(prefs.allWorkspaces, { visibleOnFullScreen: true }); } catch {}
    win.setIgnoreMouseEvents(Boolean(prefs.clickThrough), { forward: true });
    win.webContents.send('hologram:prefs-changed', prefs);
    rebuildTrayMenu();
  }

  function buildMenuTemplate() {
    const modeItem = (id, label) => ({
      label,
      type: 'radio',
      checked: prefs.demoMode === id,
      click: () => {
        prefs = savePrefs({ demoMode: id });
        applyWindowPrefs();
      },
    });
    const sizeItem = (id, label) => ({
      label,
      type: 'radio',
      checked: prefs.sizePreset === id,
      click: () => {
        prefs = savePrefs({ sizePreset: id });
        applyWindowPrefs();
      },
    });
    return [
      { label: `Obsidian Mouse · ${liveLabel || liveState.toUpperCase()}`, enabled: false },
      { type: 'separator' },
      {
        label: win && win.isVisible() ? 'Hide Desktop Mouse (Ctrl+Shift+H)' : 'Show Desktop Mouse (Ctrl+Shift+H)',
        click: () => toggleVisibility(),
      },
      {
        label: 'Autonomous Desktop Roam',
        type: 'checkbox',
        checked: prefs.roam,
        click: (item) => {
          prefs = savePrefs({ roam: item.checked });
          if (prefs.roam && win && !win.isDestroyed()) {
            const b = win.getBounds();
            roamAnchorX = b.x;
            roamAnchorY = b.y;
          }
          applyWindowPrefs();
        },
      },
      {
        label: 'Autonomous Idle Quirks',
        type: 'checkbox',
        checked: prefs.quirks,
        click: (item) => {
          prefs = savePrefs({ quirks: item.checked });
          applyWindowPrefs();
        },
      },
      {
        label: 'Ghost Click-Through (pass clicks to apps below)',
        type: 'checkbox',
        checked: prefs.clickThrough,
        click: (item) => {
          prefs = savePrefs({ clickThrough: item.checked });
          applyWindowPrefs();
        },
      },
      {
        label: 'Always on Top',
        type: 'checkbox',
        checked: prefs.pinned,
        click: (item) => {
          prefs = savePrefs({ pinned: item.checked });
          applyWindowPrefs();
        },
      },
      {
        label: 'Show on All Workspaces',
        type: 'checkbox',
        checked: prefs.allWorkspaces,
        click: (item) => {
          prefs = savePrefs({ allWorkspaces: item.checked });
          applyWindowPrefs();
        },
      },
      { type: 'separator' },
      {
        label: '3D Toy Box',
        submenu: [
          ['cheese', 'Holo-Cheese Wedge'],
          ['yarn', 'Plasma Yarn Orb'],
          ['laser', 'Laser Pointer Chase'],
          ['coffee', 'Cyber-Espresso (Zoomies)'],
          ['cube', '4D Tesseract Cube'],
          ['umbrella', 'Cyber-Rain Parasol'],
          ['music', 'Mini DJ Synth'],
          ['drone', 'Holo-Drone Glider'],
          ['juggle', 'Crown Juggle'],
          ['party', 'Fireworks Party'],
          ['clear', 'Put Toy Away'],
        ].map(([id, label]) => ({
          label,
          click: () => win && !win.isDestroyed() && win.webContents.send('hologram:toy', id),
        })),
      },
      {
        label: 'Emotes & Quirks',
        submenu: [
          ['wave', 'Wave Hello'],
          ['celebrate', 'Backflip & Celebrate'],
          ['pet', 'Pet / Head Scritch'],
          ['groom', 'Groom Whiskers'],
          ['stretch', 'Stretch & Yawn'],
          ['tail_chase', 'Chase Tail'],
          ['nap', 'Cozy Nap'],
          ['tip_crown', 'Tip Crown'],
          ['somersault', 'Barrel Roll'],
          ['zoomies', 'Zoomies!'],
          ['peekaboo', 'Peek-a-Boo'],
          ['startle', 'Startle Glitch'],
        ].map(([id, label]) => ({
          label,
          click: () => win && !win.isDestroyed() && win.webContents.send('hologram:emote', id),
        })),
      },
      {
        label: 'Activity Animation',
        submenu: [
          modeItem('auto', 'Auto (Live Modesty Gateway)'),
          modeItem('coding', 'Coding & Hologram Terminal'),
          modeItem('building', 'Building & Forge Wrench'),
          modeItem('searching', 'Searching & Magnifying Radar'),
          modeItem('reading', 'Reading Holo-Tome'),
          modeItem('thinking', 'Thinking & Neural Rings'),
          modeItem('writing', 'Writing & Luminous Stylus'),
          modeItem('swarm', 'Swarm Conductor & Drones'),
          modeItem('listening', 'Listening & Audio Rings'),
          modeItem('alert', 'Alert / Approval Beacon'),
          modeItem('idle', 'Calm Idle'),
        ],
      },
      {
        label: 'Size',
        submenu: [
          sizeItem('compact', 'Compact (148 px)'),
          sizeItem('standard', 'Standard (196 px)'),
          sizeItem('hero', 'Hero (256 px)'),
        ],
      },
      { type: 'separator' },
      { label: 'Open Modesty Desktop', click: () => launchSibling('main.js') },
      { label: 'Open Field Unit Widget', click: () => launchSibling('widget-main.js') },
      { type: 'separator' },
      {
        label: 'Quit Desktop Mouse',
        click: () => {
          isQuitting = true;
          app.quit();
        },
      },
    ];
  }

  function rebuildTrayMenu() {
    if (!tray) return;
    tray.setToolTip(`Modesty Obsidian Mouse · ${liveLabel || liveState}`);
    tray.setContextMenu(Menu.buildFromTemplate(buildMenuTemplate()));
  }

  function toggleVisibility() {
    if (!win || win.isDestroyed()) return;
    if (win.isVisible()) {
      win.hide();
    } else {
      win.showInactive();
      win.webContents.send('hologram:pulse', 0.9);
    }
    rebuildTrayMenu();
  }

  function startDesktopTrackers() {
    // 1. Global OS cursor look-at at ~15 Hz (zero CPU when hidden)
    if (cursorTimer) clearInterval(cursorTimer);
    cursorTimer = setInterval(() => {
      if (!win || win.isDestroyed() || !win.isVisible()) return;
      try {
        const pt = screen.getCursorScreenPoint();
        const b = win.getBounds();
        const cx = b.x + b.width * 0.5;
        const cy = b.y + b.height * 0.48;
        const lx = Math.max(-1, Math.min(1, (pt.x - cx) / 520));
        const ly = Math.max(-1, Math.min(1, (pt.y - cy) / 380));
        win.webContents.send('hologram:cursor-look', { lx, ly });
      } catch {}
    }, 66);

    // 2. Gentle autonomous desktop roam (moves window smoothly when enabled)
    if (roamTimer) clearInterval(roamTimer);
    roamTimer = setInterval(() => {
      if (!prefs.roam || isDragging || !win || win.isDestroyed() || !win.isVisible()) return;
      const wa = screen.getPrimaryDisplay().workArea;
      const { w, h } = windowPixelSize();
      if (roamAnchorX === null || roamAnchorY === null) {
        const b = win.getBounds();
        roamAnchorX = b.x;
        roamAnchorY = b.y;
      }
      // Subtle figure-8 hover patrol near bottom/right or around anchor; slightly livelier while coding/thinking
      const speed = (liveState === 'coding' || liveState === 'thinking') ? 0.045 : 0.022;
      roamPhase += speed;
      const rangeX = Math.min(180, wa.width * 0.14);
      const rangeY = Math.min(48, wa.height * 0.05);
      const tx = roamAnchorX + Math.sin(roamPhase) * rangeX;
      const ty = roamAnchorY + Math.sin(roamPhase * 2) * rangeY;
      const clamped = clampToDisplays(tx, ty, w, h);
      win.setPosition(clamped.x, clamped.y, false);
    }, 66);
  }

  function createWindow() {
    const wa = screen.getPrimaryDisplay().workArea;
    const { w, h } = windowPixelSize();
    const defaultX = wa.x + wa.width - w - 28;
    const defaultY = wa.y + wa.height - h - 28;
    const pos = clampToDisplays(
      prefs.x !== null ? prefs.x : defaultX,
      prefs.y !== null ? prefs.y : defaultY,
      w,
      h
    );
    roamAnchorX = pos.x;
    roamAnchorY = pos.y;

    win = new BrowserWindow({
      x: pos.x,
      y: pos.y,
      width: w,
      height: h,
      transparent: true,
      backgroundColor: '#00000000',
      frame: false,
      hasShadow: false,
      resizable: false,
      maximizable: false,
      minimizable: false,
      fullscreenable: false,
      skipTaskbar: true,
      alwaysOnTop: prefs.pinned,
      focusable: true,
      icon: getThemeIconPath(),
      webPreferences: {
        preload: path.join(__dirname, 'hologram-preload.js'),
        contextIsolation: true,
        nodeIntegration: false,
        sandbox: true,
        backgroundThrottling: true,
      },
    });

    try { win.setVisibleOnAllWorkspaces(prefs.allWorkspaces, { visibleOnFullScreen: true }); } catch {}
    win.setIgnoreMouseEvents(Boolean(prefs.clickThrough), { forward: true });

    win.webContents.setWindowOpenHandler(() => ({ action: 'deny' }));
    win.loadFile(HOLO_HTML_PATH);

    win.on('moved', () => {
      if (!win || win.isDestroyed() || prefs.roam) return;
      const b = win.getBounds();
      prefs = savePrefs({ x: b.x, y: b.y });
      roamAnchorX = b.x;
      roamAnchorY = b.y;
    });

    win.on('close', (e) => {
      if (!isQuitting) {
        e.preventDefault();
        win.hide();
        rebuildTrayMenu();
      }
    });
  }

  function createTray() {
    const img = nativeImage.createFromPath(getThemeIconPath()).resize({ width: 18, height: 18 });
    tray = new Tray(img);
    tray.on('click', () => toggleVisibility());
    rebuildTrayMenu();
  }

  ipcMain.handle('hologram:get-config', (ev) => {
    assertSender(ev);
    return {
      apiBase: API_BASE,
      apiToken: API_TOKEN,
      prefs,
      platform: process.platform,
    };
  });

  ipcMain.handle('hologram:set-prefs', (ev, patch) => {
    assertSender(ev);
    if (!patch || typeof patch !== 'object') return prefs;
    const clean = {};
    if (patch.sizePreset && SIZES[patch.sizePreset]) clean.sizePreset = patch.sizePreset;
    if (typeof patch.pinned === 'boolean') clean.pinned = patch.pinned;
    if (typeof patch.allWorkspaces === 'boolean') clean.allWorkspaces = patch.allWorkspaces;
    if (typeof patch.roam === 'boolean') clean.roam = patch.roam;
    if (typeof patch.quirks === 'boolean') clean.quirks = patch.quirks;
    if (typeof patch.clickThrough === 'boolean') clean.clickThrough = patch.clickThrough;
    if (typeof patch.demoMode === 'string') clean.demoMode = patch.demoMode;
    prefs = savePrefs(clean);
    applyWindowPrefs();
    return prefs;
  });

  ipcMain.handle('hologram:move-by', (ev, { dx, dy }) => {
    assertSender(ev);
    if (!win || win.isDestroyed()) return false;
    const b = win.getBounds();
    const clamped = clampToDisplays(b.x + (Number(dx) || 0), b.y + (Number(dy) || 0), b.width, b.height);
    win.setPosition(clamped.x, clamped.y, false);
    roamAnchorX = clamped.x;
    roamAnchorY = clamped.y;
    return true;
  });

  ipcMain.handle('hologram:set-dragging', (ev, active) => {
    assertSender(ev);
    isDragging = Boolean(active);
    if (!isDragging && win && !win.isDestroyed()) {
      const b = win.getBounds();
      prefs = savePrefs({ x: b.x, y: b.y });
      roamAnchorX = b.x;
      roamAnchorY = b.y;
    }
    return true;
  });

  ipcMain.handle('hologram:report-activity', (ev, { state, label }) => {
    assertSender(ev);
    const changed = state !== liveState || label !== liveLabel;
    liveState = state || 'idle';
    liveLabel = label || '';
    if (changed) rebuildTrayMenu();
    return true;
  });

  ipcMain.handle('hologram:show-menu', (ev) => {
    assertSender(ev);
    if (!win || win.isDestroyed()) return false;
    Menu.buildFromTemplate(buildMenuTemplate()).popup({ window: win });
    return true;
  });

  ipcMain.handle('hologram:open-modesty', (ev) => {
    assertSender(ev);
    launchSibling('main.js');
    return true;
  });

  app.on('second-instance', () => {
    if (win && !win.isDestroyed()) {
      if (!win.isVisible()) win.showInactive();
      win.webContents.send('hologram:pulse', 1.0);
    }
  });

  app.whenReady().then(() => {
    createWindow();
    createTray();
    startDesktopTrackers();
    try {
      globalShortcut.register('CommandOrControl+Shift+H', () => toggleVisibility());
    } catch {}
    nativeTheme.on('updated', () => {
      if (tray) {
        const img = nativeImage.createFromPath(getThemeIconPath()).resize({ width: 18, height: 18 });
        tray.setImage(img);
      }
    });
  });

  app.on('will-quit', () => {
    if (cursorTimer) clearInterval(cursorTimer);
    if (roamTimer) clearInterval(roamTimer);
    globalShortcut.unregisterAll();
  });
}
