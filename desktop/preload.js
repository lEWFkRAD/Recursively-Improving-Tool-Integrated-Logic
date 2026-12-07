const { contextBridge, ipcRenderer } = require('electron');

contextBridge.exposeInMainWorld('modestyDesktop', {
  getConfig: () => ipcRenderer.invoke('modesty:get-config'),
  readHtmlFile: (p) => ipcRenderer.invoke('modesty:read-html-file', p),
  openPath: (p) => ipcRenderer.invoke('modesty:open-path', p),
  setGlassWindow: (enabled) => ipcRenderer.invoke('modesty:set-glass-window', Boolean(enabled)),
  setGlassenUi: (enabled) => ipcRenderer.invoke('modesty:set-glassen-ui', Boolean(enabled)),
  setUiScale: (scale) => ipcRenderer.invoke('modesty:set-ui-scale', Number(scale)),
  relaunch: () => ipcRenderer.invoke('modesty:relaunch'),
  logError: (source, message, detail) => ipcRenderer.invoke('modesty:log-error', { source, message, detail }),
});
