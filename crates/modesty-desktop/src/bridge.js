(() => {
  'use strict';
  if (window.__modestyBridgeInstalled) return;
  window.__modestyBridgeInstalled = true;

  let seq = 0;
  const pending = new Map();
  const listeners = new Map();

  window.__modestyIpcResolve = (id, ok, value) => {
    const entry = pending.get(id);
    if (!entry) return;
    pending.delete(id);
    if (ok) entry.resolve(value);
    else entry.reject(new Error(String(value || 'IPC error')));
  };

  window.__modestyIpcEmit = (channel, payload) => {
    const set = listeners.get(channel);
    if (!set) return;
    for (const cb of Array.from(set)) {
      try { cb(payload); } catch {}
    }
  };

  function invoke(cmd, args = {}) {
    const id = ++seq;
    return new Promise((resolve, reject) => {
      pending.set(id, { resolve, reject });
      try {
        window.ipc.postMessage(JSON.stringify({ id, cmd, args }));
      } catch (err) {
        pending.delete(id);
        reject(err);
      }
    });
  }

  function on(channel, cb) {
    if (typeof cb !== 'function') return () => {};
    let set = listeners.get(channel);
    if (!set) {
      set = new Set();
      listeners.set(channel, set);
    }
    set.add(cb);
    return () => set.delete(cb);
  }

  window.modestyDesktop = {
    getConfig: () => invoke('desktop:get-config'),
    readHtmlFile: (p) => invoke('desktop:read-html-file', { path: String(p || '') }),
    openPath: (p) => invoke('desktop:open-path', { path: String(p || '') }),
    setGlassWindow: (enabled) => invoke('desktop:set-glass-window', { enabled: Boolean(enabled) }),
    setUiScale: (scale) => invoke('desktop:set-ui-scale', { scale: Number(scale) }),
    launchDesktopHologram: () => invoke('desktop:launch-hologram'),
    launchWidget: () => invoke('desktop:launch-widget'),
    relaunch: () => invoke('desktop:relaunch'),
    installUpdate: (opts) => invoke('desktop:install-update', opts || {}),
    onUpdateProgress: (cb) => on('modesty:update-progress', cb),
    logError: (source, message, detail) =>
      invoke('desktop:log-error', { source: String(source || ''), message: String(message || ''), detail: String(detail || '') }),
    minimize: () => invoke('window:minimize'),
    maximize: () => invoke('window:maximize'),
    close: () => invoke('window:close'),
    setAlwaysOnTop: (onTop) => invoke('window:set-always-on-top', { enabled: Boolean(onTop) }),
    setSize: (width, height) => invoke('window:set-size', { width: Number(width), height: Number(height) }),
  };

  window.modestyWidget = {
    getConfig: () => invoke('widget:get-config'),
    setPrefs: (patch) => invoke('widget:set-prefs', patch || {}),
    hide: () => invoke('widget:hide'),
    snap: (corner) => invoke('widget:snap', { corner: String(corner || 'bottom-right') }),
    openFullApp: () => invoke('widget:open-full-app'),
    launchHologram: () => invoke('desktop:launch-hologram'),
    quit: () => invoke('widget:quit'),
    logError: (source, message, detail) =>
      invoke('widget:log-error', { source: String(source || ''), message: String(message || ''), detail: String(detail || '') }),
    onPrefs: (cb) => on('widget:prefs', cb),
    onShown: (cb) => on('widget:shown', cb),
    onHidden: (cb) => on('widget:hidden', cb),
  };
})();
