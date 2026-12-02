const { contextBridge, ipcRenderer } = require('electron');

contextBridge.exposeInMainWorld('modestyDesktop', {
  getConfig: () => ipcRenderer.invoke('modesty:get-config'),
  readHtmlFile: (p) => ipcRenderer.invoke('modesty:read-html-file', p),
  openPath: (p) => ipcRenderer.invoke('modesty:open-path', p),
  setGlassWindow: (enabled) => ipcRenderer.invoke('modesty:set-glass-window', Boolean(enabled)),
  relaunch: () => ipcRenderer.invoke('modesty:relaunch'),
});
