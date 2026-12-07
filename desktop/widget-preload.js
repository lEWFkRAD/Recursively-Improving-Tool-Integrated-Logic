const { contextBridge, ipcRenderer } = require('electron');

contextBridge.exposeInMainWorld('modestyWidget', {
  getConfig: () => ipcRenderer.invoke('widget:get-config'),
  setPrefs: (patch) => ipcRenderer.invoke('widget:set-prefs', patch),
  hide: () => ipcRenderer.invoke('widget:hide'),
  snap: (corner) => ipcRenderer.invoke('widget:snap', corner),
  openFullApp: () => ipcRenderer.invoke('widget:open-full-app'),
  quit: () => ipcRenderer.invoke('widget:quit'),
  logError: (source, message, detail) => ipcRenderer.invoke('widget:log-error', { source, message, detail }),
  onPrefs: (cb) => {
    if (typeof cb !== 'function') return () => {};
    const handler = (_ev, next) => cb(next);
    ipcRenderer.on('widget:prefs', handler);
    return () => ipcRenderer.removeListener('widget:prefs', handler);
  },
  onShown: (cb) => {
    if (typeof cb !== 'function') return () => {};
    const handler = () => cb();
    ipcRenderer.on('widget:shown', handler);
    return () => ipcRenderer.removeListener('widget:shown', handler);
  },
  onHidden: (cb) => {
    if (typeof cb !== 'function') return () => {};
    const handler = () => cb();
    ipcRenderer.on('widget:hidden', handler);
    return () => ipcRenderer.removeListener('widget:hidden', handler);
  },
});
