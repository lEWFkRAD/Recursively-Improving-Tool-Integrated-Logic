const { contextBridge, ipcRenderer } = require('electron');

let streamSeq = 0;
const streamHandlers = new Map();

ipcRenderer.on('modesty:stream-chunk', (_ev, payload) => {
  const h = streamHandlers.get(payload?.streamId);
  if (h?.onChunk) h.onChunk(payload.chunk);
});
ipcRenderer.on('modesty:stream-end', (_ev, payload) => {
  const id = payload?.streamId;
  const h = streamHandlers.get(id);
  streamHandlers.delete(id);
  if (h?.onEnd) h.onEnd();
});
ipcRenderer.on('modesty:stream-error', (_ev, payload) => {
  const id = payload?.streamId;
  const h = streamHandlers.get(id);
  streamHandlers.delete(id);
  if (h?.onError) h.onError(payload?.message || 'Stream error');
});

contextBridge.exposeInMainWorld('modestyDesktop', {
  getConfig: () => ipcRenderer.invoke('modesty:get-config'),
  readHtmlFile: (p) => ipcRenderer.invoke('modesty:read-html-file', p),
  openPath: (p) => ipcRenderer.invoke('modesty:open-path', p),
  setGlassWindow: (enabled) => ipcRenderer.invoke('modesty:set-glass-window', Boolean(enabled)),
  setGlassenUi: (enabled) => ipcRenderer.invoke('modesty:set-glassen-ui', Boolean(enabled)),
  setUiScale: (scale) => ipcRenderer.invoke('modesty:set-ui-scale', Number(scale)),
  launchDesktopHologram: () => ipcRenderer.invoke('modesty:launch-hologram'),
  relaunch: () => ipcRenderer.invoke('modesty:relaunch'),
  installUpdate: (opts) => ipcRenderer.invoke('modesty:install-update', opts || {}),
  onUpdateProgress: (cb) => {
    if (typeof cb !== 'function') return () => {};
    const listener = (_ev, payload) => cb(payload);
    ipcRenderer.on('modesty:update-progress', listener);
    return () => ipcRenderer.removeListener('modesty:update-progress', listener);
  },
  logError: (source, message, detail) => ipcRenderer.invoke('modesty:log-error', { source, message, detail }),
  openStream: async (opts, handlers = {}) => {
    const streamId = `ms_${++streamSeq}_${Date.now().toString(36)}`;
    streamHandlers.set(streamId, {
      onChunk: typeof handlers.onChunk === 'function' ? handlers.onChunk : null,
      onEnd: typeof handlers.onEnd === 'function' ? handlers.onEnd : null,
      onError: typeof handlers.onError === 'function' ? handlers.onError : null,
    });
    try {
      const res = await ipcRenderer.invoke('modesty:stream-open', {
        streamId,
        path: String(opts?.path || ''),
        method: String(opts?.method || 'POST'),
        headers: opts?.headers || {},
        body: opts?.body != null ? String(opts.body) : null,
      });
      return {
        ok: Boolean(res?.ok),
        status: Number(res?.status || 0),
        streamId,
        abort: () => {
          streamHandlers.delete(streamId);
          return ipcRenderer.invoke('modesty:stream-abort', streamId).catch(() => false);
        },
      };
    } catch (err) {
      streamHandlers.delete(streamId);
      throw err;
    }
  },
});
