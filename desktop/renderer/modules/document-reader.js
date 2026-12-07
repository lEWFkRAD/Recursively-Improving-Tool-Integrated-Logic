/* Modesty Desktop — Document Reader Module (Zero-Build, XSS-Safe)
 * - Native composer keycap next to Attach (+) + Ctrl+Shift+O shortcut + Ctrl+K Omnibox entry
 * - Built on Modesty's native .nocturne-modal frame so all 15 themes (Rack M-01, Paper, etc.) match
 * - Supports local Document Reader OCR daemon (live page previews + text + history)
 *   and transparent fallback to SHATNER anydoc-mcp / inline text extraction
 * - Drag-and-drop or pick PDF/PNG/JPEG/TIFF/BMP/DOCX/XLSX/CSV/TXT files (up to 10 files, 25 MiB each)
 * - Copy extracted text or insert directly into the Modesty chat composer (#msg)
 */
(() => {
  'use strict';

  window.StudioModules = window.StudioModules || {};

  const MAX_FILES = 10;
  const MAX_BYTES = 25 * 1024 * 1024;
  const ACCEPT = '.pdf,.png,.jpg,.jpeg,.tiff,.tif,.bmp,.docx,.xlsx,.csv,.txt';
  const ALLOWED_EXTS = new Set(['pdf', 'png', 'jpg', 'jpeg', 'tiff', 'tif', 'bmp', 'docx', 'xlsx', 'csv', 'txt']);

  let apiBase = 'http://127.0.0.1:8790';
  let apiToken = '';
  let modalEl = null;
  let triggerBtn = null;
  let open = false;
  let pollTimer = null;
  let busy = false;
  let dragDepth = 0;
  let statusBanner = '';
  let statusTone = 'muted'; // muted | ok | err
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

  function formatCompactStats(text) {
    const str = String(text || '');
    const chars = str.length;
    const lines = str ? str.split(/\r?\n/).length : 0;
    const words = str.trim() ? str.trim().split(/\s+/).length : 0;
    return `${words.toLocaleString()} words · ${lines.toLocaleString()} lines · ${chars.toLocaleString()} chars`;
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

  function setStatusMessage(msg, tone = 'muted') {
    statusBanner = msg || '';
    statusTone = tone;
    const el = document.getElementById('dr-status-note');
    if (el) {
      el.textContent = statusBanner;
      el.className = 'dr-status-note' + (statusBanner ? '' : ' hidden') + (tone !== 'muted' ? ` ${tone}` : '');
    }
  }

  function updateTriggerState() {
    if (!triggerBtn) return;
    triggerBtn.classList.toggle('active', open);
    triggerBtn.setAttribute('aria-pressed', open ? 'true' : 'false');
  }

  function buildModal() {
    if (modalEl) return modalEl;

    const backdrop = document.createElement('div');
    backdrop.id = 'doc-reader-overlay';
    backdrop.className = 'nocturne-modal-backdrop hidden';
    backdrop.setAttribute('role', 'dialog');
    backdrop.setAttribute('aria-modal', 'true');
    backdrop.setAttribute('aria-labelledby', 'dr-modal-title');

    const modal = document.createElement('div');
    modal.className = 'nocturne-modal wide doc-reader-modal';

    // Header (matches native .nocturne-modal-head)
    const head = document.createElement('div');
    head.className = 'nocturne-modal-head';

    const headCopy = document.createElement('div');
    headCopy.className = 'dr-head-copy';

    const titleRow = document.createElement('div');
    titleRow.className = 'dr-title-row';

    const title = document.createElement('h3');
    title.id = 'dr-modal-title';
    title.textContent = 'Document Reader';

    const badge = document.createElement('span');
    badge.className = 'state-pill dr-backend-pill';
    badge.id = 'dr-backend-badge';
    badge.textContent = 'Checking…';

    titleRow.append(title, badge);

    const sub = document.createElement('div');
    sub.className = 'nocturne-modal-sub';
    sub.innerHTML = 'Scan &amp; OCR PDFs, images, and Office files via AnyDoc · select text for Word Peek (<code>Alt+P</code>) · <code>Ctrl+Shift+O</code>';

    headCopy.append(titleRow, sub);

    const headActions = document.createElement('div');
    headActions.className = 'dr-head-actions';

    const fileInput = document.createElement('input');
    fileInput.type = 'file';
    fileInput.multiple = true;
    fileInput.accept = ACCEPT;
    fileInput.className = 'hidden';
    fileInput.id = 'dr-file-input';

    const scanBtn = document.createElement('button');
    scanBtn.type = 'button';
    scanBtn.className = 'btn-primary dr-scan-cta';
    scanBtn.id = 'dr-scan-btn';
    scanBtn.textContent = 'Scan files';
    scanBtn.addEventListener('click', () => fileInput.click());

    const refreshBtn = document.createElement('button');
    refreshBtn.type = 'button';
    refreshBtn.className = 'nocturne-mini-btn';
    refreshBtn.id = 'dr-refresh-btn';
    refreshBtn.textContent = '↻ Refresh';
    refreshBtn.addEventListener('click', () => refreshStatus());

    const closeBtn = document.createElement('button');
    closeBtn.type = 'button';
    closeBtn.className = 'icon-btn';
    closeBtn.id = 'dr-close-btn';
    closeBtn.setAttribute('aria-label', 'Close Document Reader');
    closeBtn.title = 'Close (Esc)';
    closeBtn.textContent = '×';
    closeBtn.addEventListener('click', closeModal);

    headActions.append(fileInput, scanBtn, refreshBtn, closeBtn);
    head.append(headCopy, headActions);

    // Body (2-column workbench matching .jobs-layout / .subagents-modal-body)
    const body = document.createElement('div');
    body.className = 'dr-body';

    const rail = document.createElement('aside');
    rail.className = 'dr-rail';

    const dropzone = document.createElement('button');
    dropzone.type = 'button';
    dropzone.className = 'dr-dropzone';
    dropzone.id = 'dr-dropzone';
    dropzone.innerHTML =
      '<span class="dr-drop-ico" aria-hidden="true">' +
        '<svg viewBox="0 0 16 16" width="16" height="16">' +
          '<path d="M8 10.5V3.5M5.2 6.2L8 3.4l2.8 2.8" fill="none" stroke="currentColor" stroke-width="1.45" stroke-linecap="round" stroke-linejoin="round"/>' +
          '<path d="M3 11.5v1a1 1 0 001 1h8a1 1 0 001-1v-1" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round"/>' +
        '</svg>' +
      '</span>' +
      '<span class="dr-drop-title" id="dr-drop-title">Drop files or browse</span>' +
      '<span class="dr-drop-hint">PDF · PNG · JPG · DOCX · XLSX · CSV · TXT</span>';
    dropzone.addEventListener('click', () => fileInput.click());

    const statusNote = document.createElement('div');
    statusNote.className = 'dr-status-note hidden';
    statusNote.id = 'dr-status-note';
    statusNote.setAttribute('aria-live', 'polite');

    const listHead = document.createElement('div');
    listHead.className = 'dr-list-head';
    const listLabel = document.createElement('span');
    listLabel.textContent = 'Documents';
    const listCount = document.createElement('span');
    listCount.className = 'dr-list-count';
    listCount.id = 'dr-list-count';
    listCount.textContent = '0';
    listHead.append(listLabel, listCount);

    const list = document.createElement('div');
    list.className = 'dr-list';
    list.id = 'dr-list';

    rail.append(dropzone, statusNote, listHead, list);

    const viewer = document.createElement('section');
    viewer.className = 'dr-viewer';
    viewer.id = 'dr-viewer';

    body.append(rail, viewer);
    modal.append(head, body);
    backdrop.append(modal);
    document.body.append(backdrop);

    backdrop.addEventListener('click', (e) => {
      if (e.target === backdrop) closeModal();
    });
    fileInput.addEventListener('change', () => {
      if (fileInput.files?.length) {
        handleUploadFiles([...fileInput.files]);
        fileInput.value = '';
      }
    });
    modal.addEventListener('dragenter', (e) => {
      e.preventDefault();
      dragDepth++;
      dropzone.classList.add('dragover');
      modal.classList.add('dragover');
    });
    modal.addEventListener('dragover', (e) => {
      e.preventDefault();
    });
    modal.addEventListener('dragleave', (e) => {
      e.preventDefault();
      dragDepth = Math.max(0, dragDepth - 1);
      if (dragDepth === 0) {
        dropzone.classList.remove('dragover');
        modal.classList.remove('dragover');
      }
    });
    modal.addEventListener('drop', (e) => {
      e.preventDefault();
      dragDepth = 0;
      dropzone.classList.remove('dragover');
      modal.classList.remove('dragover');
      const files = [...(e.dataTransfer?.files || [])];
      if (files.length) handleUploadFiles(files);
    });

    modalEl = backdrop;
    return backdrop;
  }

  function setBusyUi(isBusy, label) {
    busy = isBusy;
    const scanBtn = document.getElementById('dr-scan-btn');
    const dropTitle = document.getElementById('dr-drop-title');
    const dropzone = document.getElementById('dr-dropzone');
    if (scanBtn) {
      scanBtn.disabled = isBusy;
      scanBtn.textContent = isBusy ? 'Scanning…' : 'Scan files';
    }
    if (dropTitle) {
      dropTitle.textContent = isBusy ? (label || 'Scanning…') : 'Drop files or browse';
    }
    if (dropzone) {
      dropzone.classList.toggle('is-busy', isBusy);
      dropzone.disabled = isBusy;
    }
  }

  async function handleUploadFiles(files) {
    if (busy) return;
    if (files.length > MAX_FILES) {
      setStatusMessage(`Choose at most ${MAX_FILES} files at once.`, 'err');
      return;
    }
    for (const f of files) {
      const ext = fileExt(f.name);
      if (!ALLOWED_EXTS.has(ext)) {
        setStatusMessage(`Unsupported file type: ${f.name}`, 'err');
        return;
      }
      if (f.size <= 0 || f.size > MAX_BYTES) {
        setStatusMessage(`${f.name} must be between 1 byte and 25 MiB.`, 'err');
        return;
      }
    }
    setBusyUi(true, `Scanning ${files.length} file${files.length === 1 ? '' : 's'}…`);
    setStatusMessage(`Scanning ${files.length} file${files.length === 1 ? '' : 's'}…`, 'muted');
    try {
      for (let idx = 0; idx < files.length; idx++) {
        const f = files[idx];
        if (files.length > 1) {
          setBusyUi(true, `Scanning ${idx + 1}/${files.length}…`);
        }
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
            ts: new Date().toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' }),
          });
          selectedJobId = id;
          selectedPage = 1;
        }
      }
      setStatusMessage(`Scanned ${files.length} file${files.length === 1 ? '' : 's'}.`, 'ok');
      await refreshStatus();
    } catch (err) {
      setStatusMessage(`Scan error: ${err.message || err}`, 'err');
    } finally {
      setBusyUi(false);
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
    const promptEl = document.getElementById('msg') || document.getElementById('prompt');
    if (!promptEl) return;
    const clipped = text.length > 16000 ? `${text.slice(0, 16000)}\n...[truncated]` : text;
    const prefix = promptEl.value && !promptEl.value.endsWith('\n') ? '\n\n' : '';
    const snippet = `${prefix}[Document Reader: ${filename}]\n${clipped}\n`;
    promptEl.value = (promptEl.value || '') + snippet;
    promptEl.dispatchEvent(new Event('input', { bubbles: true }));
    closeModal();
    promptEl.focus();
  }

  async function copyWithFeedback(text, btn) {
    try {
      await navigator.clipboard?.writeText(text);
      const prev = btn.textContent;
      btn.textContent = 'Copied ✓';
      btn.classList.add('dr-copied');
      window.setTimeout(() => {
        btn.textContent = prev;
        btn.classList.remove('dr-copied');
      }, 1400);
    } catch {
      setStatusMessage('Clipboard write was blocked.', 'err');
    }
  }

  async function loadPageImage(jobId, pageNum, imgEl, fallbackEl) {
    const key = `${jobId}:${pageNum}`;
    const showImg = (src) => {
      imgEl.onload = () => {
        imgEl.classList.remove('hidden');
        if (fallbackEl) fallbackEl.classList.add('hidden');
      };
      imgEl.onerror = () => {
        imgEl.classList.add('hidden');
        if (fallbackEl) {
          fallbackEl.textContent = 'Page preview unavailable';
          fallbackEl.classList.remove('hidden');
        }
      };
      imgEl.src = src;
    };
    if (pageImageCache.has(key)) {
      showImg(pageImageCache.get(key));
      return;
    }
    try {
      const data = await apiFetch(`/api/doc-reader/asset/${encodeURIComponent(jobId)}/page_${pageNum}.jpg`);
      if (data?.data) {
        const src = `data:${data.content_type || 'image/jpeg'};base64,${data.data}`;
        pageImageCache.set(key, src);
        showImg(src);
        return;
      }
    } catch {}
    imgEl.classList.add('hidden');
    if (fallbackEl) {
      fallbackEl.textContent = 'Page preview unavailable';
      fallbackEl.classList.remove('hidden');
    }
  }

  function render() {
    if (!modalEl) return;
    const badge = document.getElementById('dr-backend-badge');
    if (badge) {
      const b = backendInfo.backend || 'none';
      const label = b === 'local-ocr' ? 'Local OCR' : b === 'anydoc-mcp' ? 'AnyDoc MCP' : 'Offline';
      badge.className = 'state-pill dr-backend-pill' + (backendInfo.available ? ' live' : ' offline');
      badge.textContent = label;
    }

    const listEl = document.getElementById('dr-list');
    const listCount = document.getElementById('dr-list-count');
    const viewerEl = document.getElementById('dr-viewer');
    if (!listEl || !viewerEl) return;

    const items = allItems();
    if (listCount) listCount.textContent = String(items.length);
    if (!selectedJobId && items.length) selectedJobId = items[0].id;
    const active = items.find((i) => i.id === selectedJobId) || items[0] || null;
    if (active) selectedJobId = active.id;
    else selectedJobId = null;

    listEl.textContent = '';
    if (!items.length) {
      const empty = document.createElement('div');
      empty.className = 'dr-rail-empty';
      empty.textContent = backendInfo.available
        ? 'No documents yet. Drop a file above or click Scan files.'
        : 'No OCR backend detected. Enable anydoc-mcp in Keys & Plugins or start local OCR.';
      listEl.append(empty);
    } else {
      for (const it of items) {
        const row = document.createElement('div');
        row.className = 'dr-item-row' + (active && it.id === active.id ? ' active' : '');

        const btn = document.createElement('button');
        btn.type = 'button';
        btn.className = 'dr-item';
        const fname = it.kind === 'inline' ? it.item.filename : (it.job.filename || it.job.source_name || it.id);
        const ext = (fileExt(fname) || 'doc').toUpperCase();

        const top = document.createElement('div');
        top.className = 'dr-item-top';
        const extChip = document.createElement('span');
        extChip.className = 'dr-ext-chip';
        extChip.textContent = ext;
        const name = document.createElement('span');
        name.className = 'dr-item-name';
        name.textContent = fname;
        top.append(extChip, name);

        const meta = document.createElement('div');
        meta.className = 'dr-item-meta';
        if (it.kind === 'inline') {
          const bk = it.item.backend === 'anydoc-mcp' ? 'AnyDoc' : it.item.backend;
          meta.textContent = `${bk} · ${it.item.ts}`;
        } else {
          const pc = Array.isArray(it.job.pages) ? it.job.pages.length : Number(it.job.page_count || 0);
          meta.textContent = `${String(it.job.state || 'ready')}${pc > 0 ? ` · ${pc}p` : ''}`;
        }

        btn.append(top, meta);
        btn.addEventListener('click', () => {
          selectedJobId = it.id;
          selectedPage = 1;
          render();
        });
        row.append(btn);

        if (it.kind === 'inline') {
          const del = document.createElement('button');
          del.type = 'button';
          del.className = 'dr-item-del';
          del.title = 'Remove from list';
          del.setAttribute('aria-label', `Remove ${fname}`);
          del.textContent = '×';
          del.addEventListener('click', (e) => {
            e.stopPropagation();
            inlineResults = inlineResults.filter((r) => r.id !== it.id);
            if (selectedJobId === it.id) selectedJobId = null;
            render();
          });
          row.append(del);
        }

        listEl.append(row);
      }
    }

    viewerEl.textContent = '';
    if (!active) {
      const empty = document.createElement('div');
      empty.className = 'dr-empty-stage';
      empty.innerHTML =
        '<div class="dr-empty-ico" aria-hidden="true">' +
          '<svg viewBox="0 0 24 24" width="28" height="28">' +
            '<path d="M6 3h8l5 5v13H6V3z" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linejoin="round"/>' +
            '<path d="M14 3v5h5M9 12h6M9 15.5h4" fill="none" stroke="currentColor" stroke-width="1.35" stroke-linecap="round"/>' +
          '</svg>' +
        '</div>' +
        '<div class="dr-empty-title">Ready to read documents</div>' +
        '<div class="dr-empty-sub">Drop a PDF, scan, image, DOCX, XLSX, or CSV anywhere in this window to extract clean text and insert it into chat.</div>';
      const emptyCta = document.createElement('button');
      emptyCta.type = 'button';
      emptyCta.className = 'btn-ghost';
      emptyCta.textContent = 'Choose files to scan…';
      emptyCta.addEventListener('click', () => document.getElementById('dr-file-input')?.click());
      empty.append(emptyCta);
      viewerEl.append(empty);
      return;
    }

    if (active.kind === 'inline') {
      const bar = document.createElement('div');
      bar.className = 'dr-viewer-bar';

      const titleWrap = document.createElement('div');
      titleWrap.className = 'dr-viewer-title-wrap';
      const lbl = document.createElement('div');
      lbl.className = 'dr-viewer-title';
      lbl.textContent = active.item.filename;
      const stats = document.createElement('div');
      stats.className = 'dr-viewer-stats';
      stats.textContent = formatCompactStats(active.item.text);
      titleWrap.append(lbl, stats);

      const acts = document.createElement('div');
      acts.className = 'dr-viewer-actions';
      const copyBtn = document.createElement('button');
      copyBtn.type = 'button';
      copyBtn.className = 'nocturne-mini-btn';
      copyBtn.textContent = 'Copy text';
      copyBtn.addEventListener('click', () => copyWithFeedback(active.item.text, copyBtn));

      const insBtn = document.createElement('button');
      insBtn.type = 'button';
      insBtn.className = 'btn-primary dr-insert-btn';
      insBtn.textContent = 'Insert into chat';
      insBtn.addEventListener('click', () => insertIntoChat(active.item.filename, active.item.text));

      acts.append(copyBtn, insBtn);
      bar.append(titleWrap, acts);

      const split = document.createElement('div');
      split.className = 'dr-split text-only';
      const pane = document.createElement('div');
      pane.className = 'dr-pane dr-text-pane';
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
    const pageText = String(pageObj.text || job.text || 'Waiting for OCR text…');

    const bar = document.createElement('div');
    bar.className = 'dr-viewer-bar';

    const titleWrap = document.createElement('div');
    titleWrap.className = 'dr-viewer-title-wrap';
    const lbl = document.createElement('div');
    lbl.className = 'dr-viewer-title';
    lbl.textContent = job.filename || active.id;
    const stats = document.createElement('div');
    stats.className = 'dr-viewer-stats';
    stats.textContent = formatCompactStats(pageText);
    titleWrap.append(lbl, stats);

    const acts = document.createElement('div');
    acts.className = 'dr-viewer-actions';

    if (totalPages > 1) {
      const pager = document.createElement('div');
      pager.className = 'dr-pager';
      const prevBtn = document.createElement('button');
      prevBtn.type = 'button';
      prevBtn.className = 'nocturne-mini-btn';
      prevBtn.textContent = '←';
      prevBtn.title = 'Previous page';
      prevBtn.disabled = selectedPage <= 1;
      prevBtn.addEventListener('click', () => {
        selectedPage = Math.max(1, selectedPage - 1);
        render();
      });
      const pageReadout = document.createElement('span');
      pageReadout.className = 'dr-page-readout';
      pageReadout.textContent = `${selectedPage} / ${totalPages}`;
      const nextBtn = document.createElement('button');
      nextBtn.type = 'button';
      nextBtn.className = 'nocturne-mini-btn';
      nextBtn.textContent = '→';
      nextBtn.title = 'Next page';
      nextBtn.disabled = selectedPage >= totalPages;
      nextBtn.addEventListener('click', () => {
        selectedPage = Math.min(totalPages, selectedPage + 1);
        render();
      });
      pager.append(prevBtn, pageReadout, nextBtn);
      acts.append(pager);
    }

    const copyBtn = document.createElement('button');
    copyBtn.type = 'button';
    copyBtn.className = 'nocturne-mini-btn';
    copyBtn.textContent = 'Copy text';
    copyBtn.addEventListener('click', () => copyWithFeedback(pageText, copyBtn));

    const insBtn = document.createElement('button');
    insBtn.type = 'button';
    insBtn.className = 'btn-primary dr-insert-btn';
    insBtn.textContent = 'Insert into chat';
    insBtn.addEventListener('click', () => insertIntoChat(job.filename || active.id, pageText));

    acts.append(copyBtn, insBtn);
    bar.append(titleWrap, acts);

    const split = document.createElement('div');
    split.className = 'dr-split';
    const imgPane = document.createElement('div');
    imgPane.className = 'dr-pane dr-img-pane';
    const imgFallback = document.createElement('div');
    imgFallback.className = 'dr-img-placeholder';
    imgFallback.textContent = `Loading page ${selectedPage} preview…`;
    const img = document.createElement('img');
    img.className = 'dr-page-img hidden';
    img.alt = `Page ${selectedPage}`;
    imgPane.append(imgFallback, img);
    loadPageImage(active.id, selectedPage, img, imgFallback);

    const txtPane = document.createElement('div');
    txtPane.className = 'dr-pane dr-text-pane';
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
    window.StudioModules?.ModalManager?.open?.(modalEl, closeModal, { initialFocus: '#dr-scan-btn' });
    updateTriggerState();
    refreshStatus();
    if (!pollTimer) {
      pollTimer = window.setInterval(() => {
        if (open && backendInfo.backend === 'local-ocr') refreshStatus();
      }, 2500);
    }
  }

  function closeModal() {
    open = false;
    if (modalEl) {
      modalEl.classList.add('hidden');
      window.StudioModules?.ModalManager?.close?.(modalEl);
    }
    updateTriggerState();
    if (pollTimer) {
      window.clearInterval(pollTimer);
      pollTimer = null;
    }
  }

  function toggleModal() {
    if (open) closeModal();
    else openModal();
  }

  function mountComposerButton() {
    // Clean up legacy sidebar button if an older state injected it
    document.getElementById('nav-doc-reader-btn')?.remove();

    const left = document.querySelector('.composer-left');
    const attachBtn = document.getElementById('attach-btn');
    if (!left || document.getElementById('doc-reader-btn')) return;

    const btn = document.createElement('button');
    btn.type = 'button';
    btn.id = 'doc-reader-btn';
    btn.className = 'attach-btn doc-reader-trigger-btn';
    btn.title = 'Document Reader / AnyDoc OCR (Ctrl+Shift+O)';
    btn.setAttribute('aria-label', 'Open Document Reader');
    btn.setAttribute('aria-pressed', 'false');
    btn.innerHTML =
      '<svg viewBox="0 0 16 16" width="14" height="14" aria-hidden="true">' +
        '<path d="M4 2.2h5.2L12.8 5.8V13.8H4V2.2z" fill="none" stroke="currentColor" stroke-width="1.35" stroke-linejoin="round"/>' +
        '<path d="M9.2 2.2v3.6h3.6M6 8.5h4.8M6 11h3.2" fill="none" stroke="currentColor" stroke-width="1.3" stroke-linecap="round"/>' +
      '</svg>';
    btn.addEventListener('click', toggleModal);

    if (attachBtn) {
      attachBtn.insertAdjacentElement('afterend', btn);
    } else {
      left.prepend(btn);
    }
    triggerBtn = btn;
  }

  async function init() {
    await resolveApiConfig();
    mountComposerButton();
    document.addEventListener('keydown', (e) => {
      if ((e.ctrlKey || e.metaKey) && e.shiftKey && e.key.toLowerCase() === 'o') {
        e.preventDefault();
        e.stopImmediatePropagation();
        toggleModal();
      } else if (e.key === 'Escape' && open && !window.StudioModules?.ModalManager) {
        e.preventDefault();
        e.stopImmediatePropagation();
        closeModal();
      }
    });
    const api = { open: openModal, close: closeModal, toggle: toggleModal };
    window.ModestyDocReader = api;
    window.StudioModules.DocumentReader = api;
  }

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', init);
  } else {
    init();
  }
})();
