/* Modesty Desktop — Document Reader Module (Zero-Build, XSS-Safe)
 * - Native sidebar button + Ctrl+Shift+D shortcut to open Document Reader modal
 * - Supports local Document Reader OCR daemon (live page previews + text + history)
 *   and transparent fallback to SHATNER anydoc-mcp / inline text extraction
 * - Drag-and-drop or pick PDF/PNG/JPEG/TIFF/BMP/DOCX/XLSX/CSV/TXT files (up to 10 files, 25 MiB each)
 * - Copy extracted text or insert directly into the Modesty chat composer
 */
(() => {
  'use strict';

  const MAX_FILES = 10;
  const MAX_BYTES = 25 * 1024 * 1024;
  const ACCEPT = '.pdf,.png,.jpg,.jpeg,.tiff,.tif,.bmp,.docx,.xlsx,.csv,.txt';
  const ALLOWED_EXTS = new Set(['pdf', 'png', 'jpg', 'jpeg', 'tiff', 'tif', 'bmp', 'docx', 'xlsx', 'csv', 'txt']);

  let apiBase = 'http://127.0.0.1:8790';
  let apiToken = '';
  let modalEl = null;
  let open = false;
  let pollTimer = null;
  let busy = false;
  let backendInfo = { available: false, backend: 'none', state: null };
  let inlineResults = [];
  let selectedJobId = null;
  let selectedPage = 1;
  let pageImageCache = new Map();

  async function resolveApiConfig() {
    try {
      if (window.modestyDesktop && typeof window.modestyDesktop.getConfig === 'function') {
        const cfg = await window.modestyDesktop.getConfig();
        if (cfg?.apiBase) apiBase = String(cfg.apiBase).replace(/\/+$/, '');
        if (cfg?.apiToken) apiToken = String(cfg.apiToken);
      }
    } catch {}
  }

  async function apiFetch(path, opts = {}) {
    const headers = Object.assign({}, opts.headers || {});
    if (apiToken) headers['Authorization'] = `Bearer ${apiToken}`;
    const res = await fetch(`${apiBase}${path}`, Object.assign({}, opts, { headers }));
    const data = await res.json().catch(() => ({}));
    if (!res.ok) {
      throw new Error(data.error || `HTTP ${res.status}`);
    }
    return data;
  }

  function fileExt(name) {
    const m = String(name || '').toLowerCase().match(/\.([a-z0-9]+)$/);
    return m ? m[1] : '';
  }

  function fileToBase64(file) {
    return new Promise((resolve, reject) => {
      const reader = new FileReader();
      reader.onload = () => {
        const str = String(reader.result || '');
        const idx = str.indexOf(',');
        resolve(idx >= 0 ? str.slice(idx + 1) : str);
      };
      reader.onerror = () => reject(new Error(`Failed to read ${file.name}`));
      reader.readAsDataURL(file);
    });
  }

  function injectStyles() {
    if (document.getElementById('modesty-doc-reader-styles')) return;
    const style = document.createElement('style');
    style.id = 'modesty-doc-reader-styles';
    style.textContent = `
      .dr-overlay {
        position: fixed; inset: 0; z-index: 9200;
        background: rgba(8, 10, 16, 0.72); backdrop-filter: blur(8px);
        display: flex; align-items: center; justify-content: center; padding: 24px;
      }
      .dr-overlay.hidden { display: none; }
      .dr-modal {
        width: min(1080px, 94vw); height: min(760px, 88vh);
        background: var(--bg-panel, #181a22); color: var(--text, #eef0f6);
        border: 1px solid var(--border, rgba(255,255,255,0.12));
        border-radius: 14px; display: flex; flex-direction: column; overflow: hidden;
        box-shadow: 0 24px 64px rgba(0,0,0,0.48);
      }
      .dr-head {
        display: flex; align-items: center; gap: 10px; padding: 12px 16px;
        border-bottom: 1px solid var(--border, rgba(255,255,255,0.1));
      }
      .dr-title { font-weight: 650; font-size: 14px; }
      .dr-badge {
        font-size: 11px; padding: 2px 8px; border-radius: 999px;
        background: rgba(120, 190, 160, 0.16); color: var(--accent, #7dd3c0);
        border: 1px solid rgba(120, 190, 160, 0.35);
      }
      .dr-badge.offline {
        background: rgba(235, 110, 110, 0.14); color: #f08a8a;
        border-color: rgba(235, 110, 110, 0.32);
      }
      .dr-spacer { flex: 1; }
      .dr-btn {
        border: 1px solid var(--border, rgba(255,255,255,0.14));
        background: var(--bg-elev, rgba(255,255,255,0.06));
        color: var(--text, #eef0f6); border-radius: 7px;
        padding: 5px 11px; font-size: 12px; cursor: pointer;
      }
      .dr-btn:hover { filter: brightness(1.12); }
      .dr-btn.primary {
        background: var(--accent, #5b8def); color: #fff; border-color: transparent;
      }
      .dr-dropbar {
        display: flex; align-items: center; gap: 10px; padding: 10px 16px;
        border-bottom: 1px solid var(--border, rgba(255,255,255,0.1));
        font-size: 12px; color: var(--text-muted, #9aa0b2);
      }
      .dr-dropbar.dragover {
        background: rgba(91, 141, 239, 0.14); color: var(--text, #fff);
      }
      .dr-body {
        display: grid; grid-template-columns: 240px 1fr; flex: 1; min-height: 0;
      }
      .dr-list {
        border-right: 1px solid var(--border, rgba(255,255,255,0.1));
        overflow-y: auto; padding: 8px;
      }
      .dr-item {
        width: 100%; text-align: left; border: 1px solid transparent;
        background: transparent; color: var(--text, #eef0f6);
        padding: 8px 10px; border-radius: 8px; cursor: pointer;
        display: flex; flex-direction: column; gap: 3px; margin-bottom: 4px;
      }
      .dr-item:hover { background: rgba(255,255,255,0.05); }
      .dr-item.active {
        background: rgba(91, 141, 239, 0.16);
        border-color: rgba(91, 141, 239, 0.42);
      }
      .dr-item-name {
        font-size: 12px; font-weight: 600; white-space: nowrap;
        overflow: hidden; text-overflow: ellipsis;
      }
      .dr-item-meta { font-size: 11px; color: var(--text-muted, #9aa0b2); }
      .dr-viewer {
        display: flex; flex-direction: column; min-width: 0; min-height: 0;
      }
      .dr-viewer-bar {
        display: flex; align-items: center; gap: 8px; padding: 8px 12px;
        border-bottom: 1px solid var(--border, rgba(255,255,255,0.1));
        font-size: 12px;
      }
      .dr-split {
        display: grid; grid-template-columns: 1fr 1fr; flex: 1; min-height: 0;
      }
      .dr-split.text-only { grid-template-columns: 1fr; }
      .dr-pane {
        overflow: auto; padding: 14px; min-height: 0;
      }
      .dr-pane + .dr-pane {
        border-left: 1px solid var(--border, rgba(255,255,255,0.1));
      }
      .dr-pre {
        margin: 0; white-space: pre-wrap; overflow-wrap: anywhere;
        font-family: var(--font-mono, Consolas, monospace);
        font-size: 12.5px; line-height: 1.55; user-select: text;
      }
      .dr-page-img { width: 100%; display: block; border-radius: 6px; }
      .dr-empty {
        padding: 36px 20px; text-align: center; color: var(--text-muted, #9aa0b2);
        font-size: 13px;
      }
    `;
    document.head.appendChild(style);
  }

  function buildModal() {
    if (modalEl) return modalEl;
    injectStyles();
    const overlay = document.createElement('div');
    overlay.id = 'doc-reader-overlay';
    overlay.className = 'dr-overlay hidden';
    overlay.setAttribute('role', 'dialog');
    overlay.setAttribute('aria-label', 'Document Reader');

    const modal = document.createElement('div');
    modal.className = 'dr-modal';

    const head = document.createElement('div');
    head.className = 'dr-head';
    const title = document.createElement('span');
    title.className = 'dr-title';
    title.textContent = 'Document Reader';
    const badge = document.createElement('span');
    badge.className = 'dr-badge';
    badge.id = 'dr-backend-badge';
    badge.textContent = 'Checking...';
    const spacer = document.createElement('span');
    spacer.className = 'dr-spacer';

    const fileInput = document.createElement('input');
    fileInput.type = 'file';
    fileInput.multiple = true;
    fileInput.accept = ACCEPT;
    fileInput.style.display = 'none';
    fileInput.id = 'dr-file-input';

    const scanBtn = document.createElement('button');
    scanBtn.type = 'button';
    scanBtn.className = 'dr-btn primary';
    scanBtn.id = 'dr-scan-btn';
    scanBtn.textContent = 'Scan documents';
    scanBtn.addEventListener('click', () => fileInput.click());

    const refreshBtn = document.createElement('button');
    refreshBtn.type = 'button';
    refreshBtn.className = 'dr-btn';
    refreshBtn.textContent = 'Refresh';
    refreshBtn.addEventListener('click', () => refreshStatus());

    const closeBtn = document.createElement('button');
    closeBtn.type = 'button';
    closeBtn.className = 'dr-btn';
    closeBtn.textContent = 'Close';
    closeBtn.addEventListener('click', closeModal);

    head.append(title, badge, spacer, fileInput, scanBtn, refreshBtn, closeBtn);

    const dropbar = document.createElement('div');
    dropbar.className = 'dr-dropbar';
    dropbar.id = 'dr-dropbar';
    dropbar.textContent = 'Drop PDF, PNG, JPEG, TIFF, DOCX, XLSX, CSV, or TXT files here (up to 10 files, 25 MiB each). Select extracted text to use Word Peek.';

    const body = document.createElement('div');
    body.className = 'dr-body';
    const list = document.createElement('div');
    list.className = 'dr-list';
    list.id = 'dr-list';
    const viewer = document.createElement('div');
    viewer.className = 'dr-viewer';
    viewer.id = 'dr-viewer';
    body.append(list, viewer);

    modal.append(head, dropbar, body);
    overlay.append(modal);
    document.body.append(overlay);

    overlay.addEventListener('click', (e) => {
      if (e.target === overlay) closeModal();
    });
    fileInput.addEventListener('change', () => {
      if (fileInput.files?.length) {
        handleUploadFiles([...fileInput.files]);
        fileInput.value = '';
      }
    });
    modal.addEventListener('dragover', (e) => {
      e.preventDefault();
      dropbar.classList.add('dragover');
    });
    modal.addEventListener('dragleave', () => dropbar.classList.remove('dragover'));
    modal.addEventListener('drop', (e) => {
      e.preventDefault();
      dropbar.classList.remove('dragover');
      const files = [...(e.dataTransfer?.files || [])];
      if (files.length) handleUploadFiles(files);
    });

    modalEl = overlay;
    return overlay;
  }

  function setStatusMessage(msg) {
    const bar = document.getElementById('dr-dropbar');
    if (bar) bar.textContent = msg;
  }

  async function handleUploadFiles(files) {
    if (busy) return;
    if (files.length > MAX_FILES) {
      setStatusMessage(`Choose at most ${MAX_FILES} files at once.`);
      return;
    }
    for (const f of files) {
      const ext = fileExt(f.name);
      if (!ALLOWED_EXTS.has(ext)) {
        setStatusMessage(`Unsupported file type: ${f.name}`);
        return;
      }
      if (f.size <= 0 || f.size > MAX_BYTES) {
        setStatusMessage(`${f.name} must be between 1 byte and 25 MiB.`);
        return;
      }
    }
    busy = true;
    setStatusMessage(`Scanning ${files.length} file(s)...`);
    try {
      for (const f of files) {
        const b64 = await fileToBase64(f);
        const res = await apiFetch('/api/doc-reader/upload', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({
            filename: f.name,
            content_type: f.type || 'application/octet-stream',
            data_base64: b64,
            use_ocr: true,
          }),
        });
        if (typeof res.text === 'string') {
          const id = `inline-${Date.now()}-${Math.random().toString(36).slice(2, 7)}`;
          inlineResults.unshift({
            id,
            filename: res.filename || f.name,
            backend: res.backend || 'anydoc-mcp',
            text: res.text,
            ts: new Date().toLocaleTimeString(),
          });
          selectedJobId = id;
        }
      }
      setStatusMessage(`Processed ${files.length} file(s).`);
      await refreshStatus();
    } catch (err) {
      setStatusMessage(`Scan error: ${err.message || err}`);
    } finally {
      busy = false;
    }
  }

  async function refreshStatus() {
    try {
      backendInfo = await apiFetch('/api/doc-reader/status');
    } catch (err) {
      backendInfo = { available: false, backend: 'none', message: err.message };
    }
    render();
  }

  function allItems() {
    const items = [];
    const localJobs = Array.isArray(backendInfo?.state?.jobs) ? backendInfo.state.jobs : [];
    for (const j of localJobs) {
      items.push({ kind: 'local', id: String(j.id || j.job_id), job: j });
    }
    for (const r of inlineResults) {
      items.push({ kind: 'inline', id: r.id, item: r });
    }
    return items;
  }

  function insertIntoChat(filename, text) {
    const promptEl = document.getElementById('prompt');
    if (!promptEl) return;
    const clipped = text.length > 16000 ? `${text.slice(0, 16000)}\n...[truncated]` : text;
    const snippet = `\n[Document Reader: ${filename}]\n${clipped}\n`;
    promptEl.value = (promptEl.value || '') + snippet;
    promptEl.dispatchEvent(new Event('input', { bubbles: true }));
    closeModal();
    promptEl.focus();
  }

  async function loadPageImage(jobId, pageNum, imgEl) {
    const key = `${jobId}:${pageNum}`;
    if (pageImageCache.has(key)) {
      imgEl.src = pageImageCache.get(key);
      return;
    }
    try {
      const data = await apiFetch(`/api/doc-reader/asset/${encodeURIComponent(jobId)}/page_${pageNum}.jpg`);
      if (data?.data) {
        const src = `data:${data.content_type || 'image/jpeg'};base64,${data.data}`;
        pageImageCache.set(key, src);
        imgEl.src = src;
      }
    } catch {}
  }

  function render() {
    if (!modalEl) return;
    const badge = document.getElementById('dr-backend-badge');
    if (badge) {
      const b = backendInfo.backend || 'none';
      badge.className = 'dr-badge' + (backendInfo.available ? '' : ' offline');
      badge.textContent =
        b === 'local-ocr' ? 'Local OCR' : b === 'anydoc-mcp' ? 'AnyDoc MCP' : 'Offline';
    }

    const listEl = document.getElementById('dr-list');
    const viewerEl = document.getElementById('dr-viewer');
    if (!listEl || !viewerEl) return;

    const items = allItems();
    if (!selectedJobId && items.length) selectedJobId = items[0].id;
    const active = items.find((i) => i.id === selectedJobId) || items[0] || null;
    if (active) selectedJobId = active.id;

    listEl.textContent = '';
    if (!items.length) {
      const empty = document.createElement('div');
      empty.className = 'dr-empty';
      empty.textContent = backendInfo.available
        ? 'No documents scanned yet. Click Scan documents or drop files here.'
        : 'No OCR backend detected. Enable anydoc-mcp or start the local Document Reader service.';
      listEl.append(empty);
    } else {
      for (const it of items) {
        const btn = document.createElement('button');
        btn.type = 'button';
        btn.className = 'dr-item' + (active && it.id === active.id ? ' active' : '');
        const name = document.createElement('div');
        name.className = 'dr-item-name';
        const meta = document.createElement('div');
        meta.className = 'dr-item-meta';
        if (it.kind === 'inline') {
          name.textContent = it.item.filename;
          meta.textContent = `${it.item.backend} · ${it.item.ts}`;
        } else {
          name.textContent = it.job.filename || it.job.source_name || it.id;
          meta.textContent = String(it.job.state || 'ready');
        }
        btn.append(name, meta);
        btn.addEventListener('click', () => {
          selectedJobId = it.id;
          selectedPage = 1;
          render();
        });
        listEl.append(btn);
      }
    }

    viewerEl.textContent = '';
    if (!active) {
      const empty = document.createElement('div');
      empty.className = 'dr-empty';
      empty.textContent = 'Select or drop a document to view recognized text and page previews.';
      viewerEl.append(empty);
      return;
    }

    if (active.kind === 'inline') {
      const bar = document.createElement('div');
      bar.className = 'dr-viewer-bar';
      const lbl = document.createElement('strong');
      lbl.textContent = active.item.filename;
      const sp = document.createElement('span');
      sp.className = 'dr-spacer';
      const copyBtn = document.createElement('button');
      copyBtn.type = 'button';
      copyBtn.className = 'dr-btn';
      copyBtn.textContent = 'Copy text';
      copyBtn.addEventListener('click', () => navigator.clipboard?.writeText(active.item.text));
      const insBtn = document.createElement('button');
      insBtn.type = 'button';
      insBtn.className = 'dr-btn primary';
      insBtn.textContent = 'Insert into chat';
      insBtn.addEventListener('click', () => insertIntoChat(active.item.filename, active.item.text));
      bar.append(lbl, sp, copyBtn, insBtn);

      const split = document.createElement('div');
      split.className = 'dr-split text-only';
      const pane = document.createElement('div');
      pane.className = 'dr-pane';
      const pre = document.createElement('pre');
      pre.className = 'dr-pre';
      pre.textContent = active.item.text;
      pane.append(pre);
      split.append(pane);
      viewerEl.append(bar, split);
      return;
    }

    // Local OCR job with page preview + recognized text
    const job = active.job;
    const pages = Array.isArray(job.pages) ? job.pages : [];
    const totalPages = Math.max(1, pages.length || Number(job.page_count || 1));
    selectedPage = Math.min(Math.max(1, selectedPage), totalPages);
    const pageObj = pages[selectedPage - 1] || {};
    const pageText = String(pageObj.text || job.text || 'Waiting for OCR text...');

    const bar = document.createElement('div');
    bar.className = 'dr-viewer-bar';
    const lbl = document.createElement('strong');
    lbl.textContent = `${job.filename || active.id} (Page ${selectedPage}/${totalPages})`;
    const prevBtn = document.createElement('button');
    prevBtn.type = 'button';
    prevBtn.className = 'dr-btn';
    prevBtn.textContent = 'Prev';
    prevBtn.disabled = selectedPage <= 1;
    prevBtn.addEventListener('click', () => {
      selectedPage = Math.max(1, selectedPage - 1);
      render();
    });
    const nextBtn = document.createElement('button');
    nextBtn.type = 'button';
    nextBtn.className = 'dr-btn';
    nextBtn.textContent = 'Next';
    nextBtn.disabled = selectedPage >= totalPages;
    nextBtn.addEventListener('click', () => {
      selectedPage = Math.min(totalPages, selectedPage + 1);
      render();
    });
    const sp = document.createElement('span');
    sp.className = 'dr-spacer';
    const insBtn = document.createElement('button');
    insBtn.type = 'button';
    insBtn.className = 'dr-btn primary';
    insBtn.textContent = 'Insert into chat';
    insBtn.addEventListener('click', () => insertIntoChat(job.filename || active.id, pageText));
    bar.append(lbl, prevBtn, nextBtn, sp, insBtn);

    const split = document.createElement('div');
    split.className = 'dr-split';
    const imgPane = document.createElement('div');
    imgPane.className = 'dr-pane';
    const img = document.createElement('img');
    img.className = 'dr-page-img';
    img.alt = `Page ${selectedPage}`;
    imgPane.append(img);
    loadPageImage(active.id, selectedPage, img);

    const txtPane = document.createElement('div');
    txtPane.className = 'dr-pane';
    const pre = document.createElement('pre');
    pre.className = 'dr-pre';
    pre.textContent = pageText;
    txtPane.append(pre);

    split.append(imgPane, txtPane);
    viewerEl.append(bar, split);
  }

  function openModal() {
    buildModal();
    open = true;
    modalEl.classList.remove('hidden');
    refreshStatus();
    if (!pollTimer) {
      pollTimer = window.setInterval(() => {
        if (open && backendInfo.backend === 'local-ocr') refreshStatus();
      }, 2500);
    }
  }

  function closeModal() {
    open = false;
    if (modalEl) modalEl.classList.add('hidden');
    if (pollTimer) {
      window.clearInterval(pollTimer);
      pollTimer = null;
    }
  }

  function mountNavButton() {
    const nav = document.querySelector('nav.nav-sleek');
    if (!nav || document.getElementById('nav-doc-reader-btn')) return;
    const btn = document.createElement('button');
    btn.type = 'button';
    btn.className = 'nav-item';
    btn.id = 'nav-doc-reader-btn';
    btn.title = 'Document Reader (Ctrl+Shift+D)';
    btn.innerHTML =
      '<svg viewBox="0 0 16 16" width="14" height="14" aria-hidden="true"><path d="M4 2h5.5L13 5.5V14H4V2z" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linejoin="round"/><path d="M9.5 2v3.5H13M6 8.5h5M6 11h3.5" fill="none" stroke="currentColor" stroke-width="1.3" stroke-linecap="round"/></svg>' +
      '<span class="nav-lbl">Docs</span>';
    btn.addEventListener('click', openModal);
    nav.append(btn);
  }

  async function init() {
    await resolveApiConfig();
    mountNavButton();
    document.addEventListener('keydown', (e) => {
      if ((e.ctrlKey || e.metaKey) && e.shiftKey && e.key.toLowerCase() === 'd') {
        e.preventDefault();
        if (open) closeModal();
        else openModal();
      } else if (e.key === 'Escape' && open) {
        closeModal();
      }
    });
    window.ModestyDocReader = { open: openModal, close: closeModal };
  }

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', init);
  } else {
    init();
  }
})();
