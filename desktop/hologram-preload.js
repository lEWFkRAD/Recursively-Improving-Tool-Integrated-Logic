'use strict';
const { contextBridge, ipcRenderer } = require('electron');

function onChannel(channel, cb) {
  if (typeof cb !== 'function') return () => {};
  const listener = (_ev, payload) => cb(payload);
  ipcRenderer.on(channel, listener);
  return () => ipcRenderer.removeListener(channel, listener);
}

contextBridge.exposeInMainWorld('modestyHologram', {
  getConfig: () => ipcRenderer.invoke('hologram:get-config'),
  setPrefs: (patch) => ipcRenderer.invoke('hologram:set-prefs', patch || {}),
  moveBy: (dx, dy) => ipcRenderer.invoke('hologram:move-by', { dx: Number(dx) || 0, dy: Number(dy) || 0 }),
  setDragging: (active) => ipcRenderer.invoke('hologram:set-dragging', Boolean(active)),
  reportActivity: (state, label) =>
    ipcRenderer.invoke('hologram:report-activity', { state: String(state || 'idle'), label: String(label || '') }),
  showMenu: () => ipcRenderer.invoke('hologram:show-menu'),
  openModesty: () => ipcRenderer.invoke('hologram:open-modesty'),
  onCursorLook: (cb) => onChannel('hologram:cursor-look', cb),
  onPrefsChanged: (cb) => onChannel('hologram:prefs-changed', cb),
  onPulse: (cb) => onChannel('hologram:pulse', cb),
  onToy: (cb) => onChannel('hologram:toy', cb),
  onEmote: (cb) => onChannel('hologram:emote', cb),
});
