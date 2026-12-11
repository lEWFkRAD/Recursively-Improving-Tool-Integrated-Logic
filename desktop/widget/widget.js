(() => {
  const THEMES = ['rack', 'instrument', 'fireside', 'matcha', 'twilight'];
  const MAX_SSE_BUFFER_CHARS = 4 * 1024 * 1024;
  const STREAM_FRAME_MS = 33; // ~30 Hz markdown render cadence

  const $ = (id) => document.getElementById(id);

  let apiBase = 'http://127.0.0.1:8790';
  let apiToken = '';
  let clientOrigin = '';
  let shortcutAccel = 'CommandOrControl+Shift+M';
  let hostPlatform = 'linux';
  let prefs = {
    theme: 'rack',
    compact: false,
    pinned: true,
    allWorkspaces: true,
    sessionId: null,
  };
  let currentSession = null;
  let sessionEpoch = 0;
  let activeModel = null;
  let thinkingLevel = 'high';
  let activeAbort = null;
  let isStreaming = false;
  let widgetVisible = true;
  let pollTimer = null;
  let pollInFlight = false;
  let pollFailCount = 0;
  let feedPinnedToBottom = true;
  const unsubscribers = [];

  function reportWidgetError(source, errOrMsg, detail) {
    const msg = errOrMsg instanceof Error ? errOrMsg.message : String(errOrMsg || 'unknown error');
    const stack = errOrMsg instanceof Error ? (errOrMsg.stack || '') : String(detail || '');
    try {
      console.error(`[modesty-widget:${source}] ${msg}`, stack || '');
    } catch {}
    try {
      window.modestyWidget?.logError?.(source, msg, stack);
    } catch {}
  }

  window.addEventListener('error', (event) => {
    reportWidgetError(
      'window.error',
      event.error || event.message || 'Uncaught widget error',
      event.filename ? `${event.filename}:${event.lineno}:${event.colno}` : ''
    );
  });

  window.addEventListener('unhandledrejection', (event) => {
    reportWidgetError('unhandledrejection', event.reason || 'Unhandled promise rejection');
  });

  function formatShortcutLabel(accel, platform) {
    const isMac = platform === 'darwin';
    return String(accel || 'CommandOrControl+Shift+M')
      .replace(/CommandOrControl/gi, isMac ? 'CMD' : 'CTRL')
      .replace(/Command/gi, 'CMD')
      .replace(/Control/gi, 'CTRL')
      .toUpperCase();
  }

  function formatGatewayLabel(urlStr) {
    try {
      const u = new URL(String(urlStr || 'http://127.0.0.1:8790'));
      const isLocal = u.hostname === '127.0.0.1' || u.hostname === 'localhost' || u.hostname === '[::1]';
      const port = u.port || (u.protocol === 'https:' ? '443' : '80');
      return isLocal ? `LOCAL DAEMON :${port}` : u.host.toUpperCase();
    } catch {
      return 'GATEWAY';
    }
  }

  function syncRuntimeLabels() {
    const gwLabel = formatGatewayLabel(apiBase);
    const scLabel = formatShortcutLabel(shortcutAccel, hostPlatform);
    const gwHint = $('gateway-hint');
    if (gwHint) gwHint.textContent = `LINKED TO ${gwLabel}`;
    const scKbd = $('shortcut-kbd');
    if (scKbd) scKbd.textContent = scLabel;
    const hideBtn = $('btn-hide');
    if (hideBtn) hideBtn.title = `Stow to tray (${scLabel})`;
  }

  function apiHeaders(extra = {}) {
    const h = { ...extra };
    if (apiToken) h.Authorization = `Bearer ${apiToken}`;
    if (clientOrigin && /^[\x20-\x7e]+$/.test(clientOrigin) && !h['X-Modesty-Client']) {
      h['X-Modesty-Client'] = clientOrigin;
    }
    return h;
  }

  async function apiFetch(route, opts = {}) {
    const url = `${apiBase.replace(/\/+$/, '')}${route}`;
    const headers = apiHeaders(opts.headers || {});
    return fetch(url, { ...opts, headers });
  }

  function escHtml(s) {
    return String(s ?? '')
      .replace(/&/g, '&amp;')
      .replace(/</g, '&lt;')
      .replace(/>/g, '&gt;')
      .replace(/"/g, '&quot;')
      .replace(/'/g, '&#39;');
  }

  function formatInline(raw) {
    const clean = String(raw ?? '').replace(/\u0001/g, '');
    const codeSlots = [];
    const withSlots = clean.replace(/`([^`\n]+)`/g, (_m, inner) => {
      const idx = codeSlots.length;
      codeSlots.push(`<code>${escHtml(inner)}</code>`);
      return `\u0001CODE_${idx}\u0001`;
    });
    let s = escHtml(withSlots);
    s = s.replace(/\*\*([^*]+)\*\*/g, '<strong>$1</strong>');
    s = s.replace(/\*([^*]+)\*/g, '<em>$1</em>');
    return s.replace(/\u0001CODE_(\d+)\u0001/g, (_m, idx) => codeSlots[Number(idx)] || '');
  }

  function renderSimpleMarkdown(md) {
    const text = String(md || '').replace(/\u0000/g, '').trim();
    if (!text) return '';

    const blocks = [];
    let fenced = text.replace(/```([a-zA-Z0-9_+-]*)\n([\s\S]*?)```/g, (_m, _lang, code) => {
      const idx = blocks.length;
      blocks.push(`<pre><code>${escHtml(code.replace(/\n$/, ''))}</code></pre>`);
      return `\n\n\u0000BLOCK_${idx}\u0000\n\n`;
    });
    const openFence = fenced.match(/```([a-zA-Z0-9_+-]*)\n([\s\S]*)$/);
    if (openFence) {
      const idx = blocks.length;
      blocks.push(`<pre><code>${escHtml(openFence[2].replace(/\n$/, ''))}</code></pre>`);
      fenced = fenced.slice(0, openFence.index) + `\n\n\u0000BLOCK_${idx}\u0000\n\n`;
    }

    const parts = fenced.split(/\n{2,}/).map((para) => {
      const trimmed = para.trim();
      if (!trimmed) return '';
      if (/^\u0000BLOCK_\d+\u0000$/.test(trimmed)) return trimmed;

      const lines = trimmed.split('\n');
      if (lines.every((l) => /^\s*[-*]\s+/.test(l))) {
        const items = lines
          .map((l) => `<li>${formatInline(l.replace(/^\s*[-*]\s+/, ''))}</li>`)
          .join('');
        return `<ul>${items}</ul>`;
      }
      return `<p>${lines.map(formatInline).join('<br />')}</p>`;
    });

    let html = parts.filter(Boolean).join('');
    html = html.replace(/\u0000BLOCK_(\d+)\u0000/g, (_m, idx) => blocks[Number(idx)] || '');
    return html;
  }

  function parseSseDataPayload(frame) {
    const dataLines = [];
    for (const line of frame.split('\n')) {
      if (!line || line.startsWith(':')) continue;
      if (line === 'data' || line.startsWith('data:')) {
        let val = line.length > 5 ? line.slice(5) : '';
        if (val.startsWith(' ')) val = val.slice(1);
        dataLines.push(val);
      }
    }
    return dataLines.length ? dataLines.join('\n') : null;
  }

  function applyPrefsToUi(nextPrefs) {
    prefs = { ...prefs, ...nextPrefs };
    const theme = THEMES.includes(prefs.theme) ? prefs.theme : 'rack';
    document.documentElement.setAttribute('data-theme', theme);
    document.body.setAttribute('data-theme', theme);
    document.body.classList.toggle('compact', Boolean(prefs.compact));

    const pinBtn = $('btn-pin');
    if (pinBtn) {
      pinBtn.classList.toggle('active', Boolean(prefs.pinned));
      pinBtn.setAttribute('aria-pressed', prefs.pinned ? 'true' : 'false');
    }

    const compactBtn = $('btn-compact');
    if (compactBtn) {
      compactBtn.setAttribute('aria-pressed', prefs.compact ? 'true' : 'false');
    }

    const compactPath = $('compact-icon-path');
    if (compactPath) {
      compactPath.setAttribute('d', prefs.compact ? 'M3.5 6L8 10.5L12.5 6' : 'M3.5 10L8 5.5L12.5 10');
    }

    if (prefs.sessionId && !currentSession) {
      currentSession = prefs.sessionId;
    }
    updateSessionBadge();
  }

  function updateSessionBadge() {
    const el = $('session-badge');
    if (!el) return;
    if (currentSession) {
      el.textContent = `TAPE·${String(currentSession).slice(0, 6).toUpperCase()}`;
    } else {
      el.textContent = 'TAPE·NEW';
    }
  }

  function shortModelName(modelId) {
    if (!modelId) return 'offline';
    const raw = String(modelId);
    const tail = raw.includes('/') ? raw.split('/').pop() : raw;
    return tail.length > 18 ? tail.slice(0, 17) + '…' : tail;
  }

  function setDotState(state) {
    const dot = $('status-dot');
    if (!dot) return;
    dot.classList.remove('online', 'busy', 'offline');
    if (state) dot.classList.add(state);
  }

  function nextPollDelay(fails) {
    if (fails <= 0) return 6000;
    const exp = Math.min(60000, 6000 * Math.pow(2, Math.min(fails, 4)));
    return Math.round(exp * (0.5 + Math.random() * 0.5));
  }

  function scheduleTelemetryPoll() {
    if (pollTimer) {
      clearTimeout(pollTimer);
      pollTimer = null;
    }
    if (document.hidden || !widgetVisible) return;
    pollTimer = setTimeout(async () => {
      pollTimer = null;
      if (document.hidden || !widgetVisible) return;
      const ok = await pollTelemetry();
      pollFailCount = ok ? 0 : pollFailCount + 1;
      scheduleTelemetryPoll();
    }, nextPollDelay(pollFailCount));
  }

  async function pollTelemetry() {
    if (pollInFlight) return true;
    pollInFlight = true;
    try {
      const timeoutOpt = typeof AbortSignal !== 'undefined' && typeof AbortSignal.timeout === 'function'
        ? { signal: AbortSignal.timeout(5000) }
        : {};
      const [healthRes, jobsRes] = await Promise.all([
        apiFetch('/api/health', timeoutOpt),
        apiFetch('/api/jobs', timeoutOpt).catch(() => null),
      ]);
      if (!healthRes.ok) throw new Error(`HTTP ${healthRes.status}`);
      const health = await healthRes.json();

      activeModel = health.model || activeModel;
      thinkingLevel = health.thinking_level || thinkingLevel;

      const modelPill = $('model-pill');
      if (modelPill) {
        modelPill.textContent = shortModelName(health.model);
        modelPill.title = health.model || 'Active model';
      }

      const basalt = health.basalt || {};
      const vramUsedGb = Number(basalt.vram_used_mib || 0) / 1024;
      const vramTotalGb = Number(basalt.vram_total_mib || 0) / 1024;
      const vramPct = vramTotalGb > 0 ? Math.min(100, (vramUsedGb / vramTotalGb) * 100) : 0;

      const statVram = $('stat-vram');
      if (statVram) {
        statVram.textContent =
          vramTotalGb > 0 ? `${vramUsedGb.toFixed(0)}/${vramTotalGb.toFixed(0)}G` : '--';
      }
      const vramFill = $('vram-fill');
      if (vramFill) vramFill.style.width = `${vramPct.toFixed(1)}%`;

      const statTemp = $('stat-temp');
      if (statTemp) {
        statTemp.textContent =
          typeof basalt.temp_c === 'number' ? `${Math.round(basalt.temp_c)}°C` : '--';
      }

      let activeJobs = 0;
      if (jobsRes && jobsRes.ok) {
        const jData = await jobsRes.json().catch(() => ({}));
        if (jData && jData.summary && typeof jData.summary === 'object') {
          activeJobs =
            Number(jData.summary.running || 0) +
            Number(jData.summary.awaiting_approval || 0) +
            Number(jData.summary.pending || 0);
        } else {
          const list = Array.isArray(jData.jobs) ? jData.jobs : [];
          activeJobs = list.filter((j) =>
            ['running', 'pending', 'awaiting_approval', 'awaiting_handoff', 'awaiting_verification'].includes(
              String(j.status || '').toLowerCase()
            )
          ).length;
        }
      }

      const pendingApprovals = Number(health.pending_approvals || 0);
      const activeSubagents = Number(health.active_subagents || 0);
      window.ObsidianMouseHologram?.setEnvironment?.({
        gpuTempC: Number.isFinite(Number(health.basalt?.temp_c)) && Number(health.basalt?.temp_c) > 0 ? Number(health.basalt.temp_c) : null,
        gpuUtil: Number.isFinite(Number(health.basalt?.util_pct)) ? Number(health.basalt.util_pct) : 0,
        subagents: activeSubagents,
      });
      if (document.body && document.body.dataset) {
        if (pendingApprovals > 0) document.body.dataset.workMode = 'alert';
        else if (activeSubagents > 0) document.body.dataset.workMode = 'swarm';
        else if (isStreaming || activeJobs > 0) document.body.dataset.workMode = 'coding';
        else document.body.dataset.workMode = 'idle';
      }
      const statWork = $('stat-work');
      if (statWork) {
        if (pendingApprovals > 0) {
          statWork.textContent = `${pendingApprovals} wait`;
        } else if (activeJobs > 0) {
          statWork.textContent = `${activeJobs} job${activeJobs === 1 ? '' : 's'}`;
        } else {
          statWork.textContent = 'ready';
        }
      }

      const banner = $('approval-banner');
      const approvalText = $('approval-text');
      if (banner && approvalText) {
        if (pendingApprovals > 0) {
          banner.classList.remove('hidden');
          approvalText.textContent = `${pendingApprovals} pending approval${
            pendingApprovals === 1 ? '' : 's'
          }`;
        } else {
          banner.classList.add('hidden');
        }
      }

      const statusLine = $('status-line');
      if (statusLine && !isStreaming) {
        const reactorLabel = basalt.reachable ? (basalt.model || 'REACTOR LIVE') : 'STANDBY';
        const hs = health.hindsight?.healthy ? 'MEM OK' : 'MEM OFF';
        statusLine.textContent = `${reactorLabel} · ${hs}`.toUpperCase();
      }

      if (!isStreaming) setDotState('online');
      return true;
    } catch {
      const modelPill = $('model-pill');
      if (modelPill) modelPill.textContent = 'OFFLINE';
      const statusLine = $('status-line');
      if (statusLine && !isStreaming) statusLine.textContent = `NO LINK · ${formatGatewayLabel(apiBase)}`;
      setDotState('offline');
      return false;
    } finally {
      pollInFlight = false;
    }
  }

  function hideEmptyState() {
    const empty = $('empty-state');
    if (empty) empty.classList.add('hidden');
  }

  function showEmptyState() {
    const empty = $('empty-state');
    if (empty) empty.classList.remove('hidden');
  }

  function scrollFeed(force = false) {
    const feed = $('chat-feed');
    if (!feed) return;
    if (force) feedPinnedToBottom = true;
    if (force || feedPinnedToBottom) {
      feed.scrollTop = feed.scrollHeight;
    }
  }

  function appendMessage(role, content, opts = {}) {
    hideEmptyState();
    const feed = $('chat-feed');
    const el = document.createElement('div');
    el.className = `msg ${role}${opts.error ? ' error' : ''}`;

    if (opts.thinking) {
      const think = document.createElement('div');
      think.className = 'msg-thinking';
      think.textContent = opts.thinking;
      el.appendChild(think);
    }

    const body = document.createElement('div');
    body.className = 'msg-body';
    body.innerHTML = role === 'user' ? `<p>${escHtml(content)}</p>` : renderSimpleMarkdown(content);
    el.appendChild(body);
    feed.appendChild(el);
    scrollFeed(role === 'user');
    return el;
  }

  function appendErrorBanner(assistantEl, bodyEl, rawMarkdown, errMsg) {
    assistantEl.classList.add('error');
    const msgText = String(errMsg || 'Connection error');
    if (rawMarkdown && rawMarkdown.trim()) {
      const banner = document.createElement('div');
      banner.className = 'msg-error-banner';
      banner.textContent = `Error: ${msgText}`;
      assistantEl.appendChild(banner);
    } else {
      bodyEl.innerHTML = `<p>${escHtml(msgText)}</p>`;
    }
    scrollFeed(false);
  }

  async function ensureSession(expectedEpoch, signal) {
    if (expectedEpoch !== sessionEpoch) {
      throw new DOMException('Session reset', 'AbortError');
    }
    if (currentSession) return currentSession;
    const reqInit = clientOrigin
      ? {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ origin: clientOrigin }),
          signal,
        }
      : { method: 'POST', signal };
    const res = await apiFetch('/api/sessions', reqInit);
    if (expectedEpoch !== sessionEpoch) {
      throw new DOMException('Session reset', 'AbortError');
    }
    if (!res.ok) throw new Error(`Could not create session (${res.status})`);
    const data = await res.json();
    if (expectedEpoch !== sessionEpoch) {
      throw new DOMException('Session reset', 'AbortError');
    }
    currentSession = data.id || data.session_id;
    await window.modestyWidget.setPrefs({ sessionId: currentSession });
    updateSessionBadge();
    return currentSession;
  }

  async function restoreSessionHistory() {
    if (!currentSession) return;
    const expectedEpoch = sessionEpoch;
    try {
      const res = await apiFetch(`/api/sessions/${encodeURIComponent(currentSession)}/messages`);
      if (expectedEpoch !== sessionEpoch) return;
      if (!res.ok) {
        currentSession = null;
        await window.modestyWidget.setPrefs({ sessionId: null });
        updateSessionBadge();
        return;
      }
      const data = await res.json();
      if (expectedEpoch !== sessionEpoch) return;
      const msgs = Array.isArray(data.messages) ? data.messages : Array.isArray(data) ? data : [];
      const recent = msgs.filter((m) => m.role === 'user' || m.role === 'assistant').slice(-8);
      if (!recent.length) return;
      for (const m of recent) {
        if (m.content) appendMessage(m.role, m.content);
      }
      scrollFeed(true);
    } catch {}
  }

  function setStreaming(active) {
    const wasStreaming = isStreaming;
    isStreaming = active;
    if (document.body && document.body.dataset) {
      document.body.dataset.sysState = active ? 'busy' : 'idle';
      document.body.dataset.workMode = active ? 'coding' : 'idle';
    }
    if (wasStreaming && !active) {
      window.ObsidianMouseHologram?.celebrate?.();
    }
    const sendBtn = $('btn-send');
    const compactSend = $('compact-send');
    const stopBtn = $('btn-stop');
    if (sendBtn) sendBtn.disabled = active;
    if (compactSend) compactSend.disabled = active;
    if (stopBtn) stopBtn.classList.toggle('hidden', !active);
    setDotState(active ? 'busy' : 'online');
    const statusLine = $('status-line');
    if (statusLine && active) statusLine.textContent = 'PROCESSING STREAM...';
  }

  async function sendMessage(rawText) {
    const text = String(rawText || '').trim();
    if (!text || isStreaming) return false;

    const myEpoch = sessionEpoch;
    const myAbort = new AbortController();
    activeAbort = myAbort;
    setStreaming(true);

    // If user sends from compact pill mode, expand smoothly so they see the answer.
    if (prefs.compact) {
      const next = await window.modestyWidget.setPrefs({ compact: false });
      applyPrefsToUi(next);
    }

    feedPinnedToBottom = true;
    appendMessage('user', text);
    const assistantEl = appendMessage('assistant', '', { thinking: 'Thinking...' });
    const thinkEl = assistantEl.querySelector('.msg-thinking');
    const bodyEl = assistantEl.querySelector('.msg-body');

    let rawMarkdown = '';
    const startedAt = performance.now();
    let renderRaf = null;
    let renderTimer = null;
    let lastRenderTs = 0;
    let lastRenderedLen = 0;

    const paintMarkdown = () => {
      if (myEpoch !== sessionEpoch) return;
      if (thinkEl) thinkEl.classList.add('hidden');
      bodyEl.innerHTML = renderSimpleMarkdown(rawMarkdown);
      lastRenderedLen = rawMarkdown.length;
      scrollFeed(false);
    };

    const scheduleRender = () => {
      if (renderRaf || renderTimer) return;
      renderRaf = requestAnimationFrame((ts) => {
        renderRaf = null;
        if (rawMarkdown.length === lastRenderedLen) return;
        const elapsed = ts - lastRenderTs;
        if (elapsed < STREAM_FRAME_MS) {
          renderTimer = setTimeout(() => {
            renderTimer = null;
            scheduleRender();
          }, Math.max(8, STREAM_FRAME_MS - elapsed));
          return;
        }
        lastRenderTs = ts;
        paintMarkdown();
      });
    };

    const flushRender = () => {
      if (renderRaf) { cancelAnimationFrame(renderRaf); renderRaf = null; }
      if (renderTimer) { clearTimeout(renderTimer); renderTimer = null; }
      if (rawMarkdown && lastRenderedLen < rawMarkdown.length) {
        paintMarkdown();
      }
    };

    try {
      const sid = await ensureSession(myEpoch, myAbort.signal);
      const res = await apiFetch('/api/chat', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          session_id: sid,
          message: text,
          model: activeModel,
          thinking_level: thinkingLevel,
          scope: 'code',
          images: [],
          files: [],
        }),
        signal: myAbort.signal,
      });

      if (!res.ok || !res.body) {
        throw new Error(`Request failed (HTTP ${res.status})`);
      }

      const reader = res.body.getReader();
      const dec = new TextDecoder();
      let buf = '';
      let pendingCr = false;
      let firstChunk = true;
      let toolCount = 0;

      const dispatchFrame = (frame) => {
        if (myEpoch !== sessionEpoch) return;
        const payload = parseSseDataPayload(frame);
        if (payload === null) return;
        let ev;
        try {
          ev = JSON.parse(payload);
        } catch {
          return;
        }
        const kind = ev.event || ev.type;
        if (kind === 'content_delta' && ev.text) {
          rawMarkdown += ev.text;
          scheduleRender();
        } else if (kind === 'reasoning_delta') {
          const sec = ((performance.now() - startedAt) / 1000).toFixed(1);
          if (thinkEl && !rawMarkdown) {
            thinkEl.textContent = `Thinking · ${sec}s`;
          }
        } else if (kind === 'tool_call_progress' || kind === 'tir_hop' || kind === 'tool_start') {
          toolCount += 1;
          if (thinkEl && !rawMarkdown) {
            const name = ev.tool || 'tool';
            thinkEl.textContent = `Using ${name} (${toolCount})...`;
          }
        } else if (kind === 'error') {
          throw new Error(ev.message || ev.error || 'Stream error');
        }
      };

      const appendAndDrain = (rawChunk, isEof) => {
        let chunk = rawChunk || '';
        if (firstChunk && chunk.length > 0) {
          firstChunk = false;
          if (chunk.charCodeAt(0) === 0xfeff) chunk = chunk.slice(1);
        }
        if (pendingCr) {
          chunk = '\r' + chunk;
          pendingCr = false;
        }
        if (!isEof && chunk.endsWith('\r')) {
          pendingCr = true;
          chunk = chunk.slice(0, -1);
        }
        buf += chunk.replace(/\r\n/g, '\n').replace(/\r/g, '\n');
        if (buf.length > MAX_SSE_BUFFER_CHARS) {
          throw new Error('SSE buffer exceeded maximum size limit');
        }
        let start = 0;
        let idx;
        while ((idx = buf.indexOf('\n\n', start)) !== -1) {
          const frame = buf.slice(start, idx);
          start = idx + 2;
          dispatchFrame(frame);
        }
        if (start > 0) buf = buf.slice(start);
        if (isEof && buf.trim()) {
          for (const tailFrame of buf.split('\n\n')) {
            if (tailFrame.trim()) dispatchFrame(tailFrame);
          }
          buf = '';
        }
      };

      while (true) {
        const { done, value } = await reader.read();
        if (done) {
          const tail = dec.decode(new Uint8Array(0), { stream: false });
          appendAndDrain(tail, true);
          break;
        }
        const chunk = dec.decode(value, { stream: true });
        appendAndDrain(chunk, false);
        if (myEpoch !== sessionEpoch) {
          try { await reader.cancel(); } catch {}
          break;
        }
      }

      flushRender();

      if (myEpoch === sessionEpoch && !rawMarkdown.trim()) {
        if (thinkEl) thinkEl.classList.add('hidden');
        bodyEl.innerHTML = '<p>(Done)</p>';
      }
    } catch (err) {
      flushRender();
      if (myEpoch === sessionEpoch) {
        if (err.name === 'AbortError') {
          if (thinkEl) thinkEl.textContent = 'Stopped';
        } else {
          if (thinkEl) thinkEl.classList.add('hidden');
          appendErrorBanner(assistantEl, bodyEl, rawMarkdown, err.message || 'Connection error');
        }
      }
    } finally {
      if (renderRaf) { cancelAnimationFrame(renderRaf); renderRaf = null; }
      if (renderTimer) { clearTimeout(renderTimer); renderTimer = null; }
      if (activeAbort === myAbort) {
        activeAbort = null;
        setStreaming(false);
      }
      pollTelemetry().then((ok) => {
        pollFailCount = ok ? 0 : pollFailCount + 1;
        scheduleTelemetryPoll();
      });
      const input = $('chat-input');
      if (input && !prefs.compact) input.focus();
    }
    return true;
  }

  function autoResizeTextarea(ta) {
    ta.style.height = 'auto';
    ta.style.height = Math.min(88, ta.scrollHeight) + 'px';
  }

  function submitChatInput(chatInput) {
    if (isStreaming) return;
    const val = chatInput.value;
    if (!val.trim()) return;
    chatInput.value = '';
    autoResizeTextarea(chatInput);
    sendMessage(val);
  }

  function submitCompactInput(compactInput) {
    if (isStreaming) return;
    const val = compactInput.value;
    if (!val.trim()) return;
    compactInput.value = '';
    sendMessage(val);
  }

  function wireEvents() {
    const feed = $('chat-feed');
    if (feed) {
      feed.addEventListener(
        'wheel',
        (e) => {
          if (e.deltaY < 0) feedPinnedToBottom = false;
        },
        { passive: true }
      );
      feed.addEventListener(
        'scroll',
        () => {
          const dist = feed.scrollHeight - feed.scrollTop - feed.clientHeight;
          if (dist <= 24) feedPinnedToBottom = true;
        },
        { passive: true }
      );
    }

    $('btn-theme').addEventListener('click', async () => {
      const idx = THEMES.indexOf(prefs.theme);
      const nextTheme = THEMES[(idx + 1) % THEMES.length];
      const next = await window.modestyWidget.setPrefs({ theme: nextTheme });
      applyPrefsToUi(next);
    });

    $('btn-pin').addEventListener('click', async () => {
      const next = await window.modestyWidget.setPrefs({ pinned: !prefs.pinned });
      applyPrefsToUi(next);
    });

    $('btn-compact').addEventListener('click', async () => {
      const next = await window.modestyWidget.setPrefs({ compact: !prefs.compact });
      applyPrefsToUi(next);
      if (next.compact) {
        $('compact-input')?.focus();
      } else {
        $('chat-input')?.focus();
      }
    });

    $('btn-open-full').addEventListener('click', () => {
      window.modestyWidget.openFullApp();
    });

    $('btn-open-approvals').addEventListener('click', () => {
      window.modestyWidget.openFullApp();
    });

    $('btn-hide').addEventListener('click', () => {
      window.modestyWidget.hide();
    });

    $('btn-new-chat').addEventListener('click', async () => {
      sessionEpoch++;
      if (isStreaming && activeAbort) activeAbort.abort();
      currentSession = null;
      await window.modestyWidget.setPrefs({ sessionId: null });
      const chatFeed = $('chat-feed');
      Array.from(chatFeed.querySelectorAll('.msg')).forEach((n) => n.remove());
      showEmptyState();
      updateSessionBadge();
      $('chat-input')?.focus();
    });

    $('btn-stop').addEventListener('click', () => {
      if (currentSession) {
        apiFetch(`/api/sessions/${encodeURIComponent(currentSession)}/cancel`, { method: 'POST' }).catch(() => {});
      }
      if (activeAbort) activeAbort.abort();
    });

    const chatInput = $('chat-input');
    chatInput.addEventListener('input', () => autoResizeTextarea(chatInput));
    chatInput.addEventListener('keydown', (e) => {
      if (e.key === 'Enter' && !e.shiftKey) {
        e.preventDefault();
        submitChatInput(chatInput);
      } else if (e.key === 'Escape') {
        window.modestyWidget.hide();
      }
    });

    $('btn-send').addEventListener('click', () => {
      submitChatInput(chatInput);
    });

    const compactInput = $('compact-input');
    compactInput.addEventListener('keydown', (e) => {
      if (e.key === 'Enter') {
        e.preventDefault();
        submitCompactInput(compactInput);
      } else if (e.key === 'Escape') {
        window.modestyWidget.hide();
      }
    });

    $('compact-send').addEventListener('click', () => {
      submitCompactInput(compactInput);
    });

    document.querySelectorAll('.pad-key').forEach((btn) => {
      btn.addEventListener('click', () => {
        if (isStreaming) return;
        const prompt = btn.getAttribute('data-prompt');
        if (prompt) sendMessage(prompt);
      });
    });

    const unsubPrefs = window.modestyWidget.onPrefs((next) => applyPrefsToUi(next));
    if (typeof unsubPrefs === 'function') unsubscribers.push(unsubPrefs);

    const unsubShown = window.modestyWidget.onShown(() => {
      widgetVisible = true;
      pollFailCount = 0;
      pollTelemetry().then((ok) => {
        pollFailCount = ok ? 0 : 1;
        scheduleTelemetryPoll();
      });
      if (prefs.compact) {
        $('compact-input')?.focus();
      } else {
        $('chat-input')?.focus();
      }
    });
    if (typeof unsubShown === 'function') unsubscribers.push(unsubShown);

    if (typeof window.modestyWidget.onHidden === 'function') {
      const unsubHidden = window.modestyWidget.onHidden(() => {
        widgetVisible = false;
        if (pollTimer) {
          clearTimeout(pollTimer);
          pollTimer = null;
        }
      });
      if (typeof unsubHidden === 'function') unsubscribers.push(unsubHidden);
    }

    document.addEventListener('visibilitychange', () => {
      if (document.hidden) {
        if (pollTimer) {
          clearTimeout(pollTimer);
          pollTimer = null;
        }
        return;
      }
      widgetVisible = true;
      pollFailCount = 0;
      pollTelemetry().then((ok) => {
        pollFailCount = ok ? 0 : 1;
        scheduleTelemetryPoll();
      });
    });
  }

  function initWidgetHologram() {
    const H = window.ObsidianMouseHologram;
    if (!H) return;
    const LS_KEY = 'modesty_widget_hologram_companion';
    let showComp = true;
    try {
      const saved = localStorage.getItem(LS_KEY);
      if (saved === 'off') showComp = false;
    } catch {}

    const heroBtn = $('widget-hologram-hero');
    const heroCanvas = $('widget-hologram-hero-canvas');
    if (heroCanvas) {
      const heroMount = H.mount(heroCanvas, { compact: false, size: 104, interactive: true });
      if (heroBtn) heroBtn.addEventListener('click', () => heroMount?.triggerPulse(1.0));
    }

    const compEl = $('widget-hologram-companion');
    const compCanvas = $('widget-hologram-companion-canvas');
    const toggleBtn = $('btn-hologram');
    const applyComp = () => {
      if (compEl) compEl.classList.toggle('hidden', !showComp);
      if (toggleBtn) toggleBtn.setAttribute('aria-pressed', showComp ? 'true' : 'false');
    };

    if (compEl && compCanvas) {
      H.wireFloatingCompanion(compEl, compCanvas, {
        size: 84,
        storageKey: 'modesty_widget_hologram_pos',
      });
      const closeBtn = compEl.querySelector('.holo-companion-close');
      if (closeBtn) {
        closeBtn.addEventListener('click', (e) => {
          e.stopPropagation();
          showComp = false;
          try { localStorage.setItem(LS_KEY, 'off'); } catch {}
          applyComp();
        });
      }
    }
    if (toggleBtn) {
      toggleBtn.addEventListener('click', () => {
        showComp = !showComp;
        try { localStorage.setItem(LS_KEY, showComp ? 'on' : 'off'); } catch {}
        applyComp();
        if (showComp) H.pulse(0.9);
      });
    }
    applyComp();
  }

  async function init() {
    initWidgetHologram();
    const cfg = await window.modestyWidget.getConfig();
    if (cfg?.apiBase) apiBase = String(cfg.apiBase).replace(/\/+$/, '');
    if (cfg?.apiToken) apiToken = cfg.apiToken;
    if (cfg?.clientOrigin) clientOrigin = String(cfg.clientOrigin).trim();
    if (cfg?.shortcut) shortcutAccel = cfg.shortcut;
    if (cfg?.platform) hostPlatform = cfg.platform;
    if (cfg?.prefs) applyPrefsToUi(cfg.prefs);

    syncRuntimeLabels();
    wireEvents();
    const [ok] = await Promise.all([pollTelemetry(), restoreSessionHistory()]);
    pollFailCount = ok ? 0 : 1;
    scheduleTelemetryPoll();
    if (prefs.compact) {
      $('compact-input')?.focus();
    } else {
      $('chat-input')?.focus();
    }
  }

  window.addEventListener('beforeunload', () => {
    if (pollTimer) {
      clearTimeout(pollTimer);
      pollTimer = null;
    }
    while (unsubscribers.length) {
      const fn = unsubscribers.pop();
      try { fn(); } catch {}
    }
  });

  init();
})();
