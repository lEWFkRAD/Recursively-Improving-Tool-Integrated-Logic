/* Modesty Workbench Optics — Plain-English Visual Clarity Edition
 * - Single clean "View ▾" popover with descriptions, visual toggles & color key:
 *     * Layout: Page (document + margin notes) vs. Bubbles (classic chat)
 *     * Filter: Changes Only (show only file edits & commands run)
 *     * Visual Aids: Margin notes & Thread minimap toggles
 *     * Color Key: instant legend for Activity Timeline & Thread Map
 * - Live Activity Timeline (Cognitive Seismograph) with inline hover readout
 * - Thread Context Minimap with clear "In memory" vs "Compacted" turn cards
 * - Plain-English Change Receipts for real-world file/command mutations
 */
(function () {
  'use strict';

  window.StudioModules = window.StudioModules || {};

  const PREFS_KEY = 'modesty_workbench_prefs_v2';

  function loadPrefs() {
    try {
      const raw = JSON.parse(localStorage.getItem(PREFS_KEY) || '{}') || {};
      return {
        showMinimap: raw.showMinimap !== false,
      };
    } catch {
      return { showMinimap: true };
    }
  }

  function savePrefs(p) {
    try { localStorage.setItem(PREFS_KEY, JSON.stringify(p)); } catch {}
  }

  function classifyHop(kind, tool, ok) {
    const t = String(tool || '').toLowerCase();
    if (kind === 'kv_rollback') return 'rollback';
    if (kind === 'kv_fold') return 'fold';
    if (kind === 'outer_effect') return ok === false ? 'err' : 'effect';
    if (ok === false) return 'err';
    if (t.includes('sandbox') || t.includes('test')) return 'sandbox';
    if (t.includes('calc') || t.includes('python') || t.includes('math')) return 'calc';
    if (t.includes('fs_') || t.includes('kb_') || t.includes('sys_') || t.includes('read') || t.includes('search')) return 'read';
    return 'tir';
  }

  function friendlyToolLabel(tool) {
    const t = String(tool || 'action').toLowerCase();
    if (t === 'read_file' || t === 'fs_read') return 'Read file';
    if (t === 'search_files' || t === 'fs_search' || t === 'grep') return 'Searched files';
    if (t === 'list_dir' || t === 'fs_list') return 'Listed directory';
    if (t === 'edit_file') return 'Edited file';
    if (t === 'write_file' || t === 'create_file') return 'Wrote file';
    if (t === 'apply_verified_diff' || t === 'apply_patch') return 'Applied verified diff';
    if (t === 'terminal' || t === 'exec') return 'Ran shell command';
    if (t === 'bg_task') return 'Background command';
    if (t === 'web_search') return 'Web search';
    if (t === 'web_fetch') return 'Fetched URL';
    if (t === 'self_rebuild') return 'Rebuilt Modesty';
    if (t === 'job') return 'Updated durable job';
    if (t === 'file_attach') return 'Attached file';
    if (t === 'subagent') return 'Subagent task';
    if (t === 'memory_update') return 'Updated memory';
    if (t === 'hindsight_recall') return 'Recalled memory';
    if (t === 'hindsight_retain') return 'Stored memory';
    if (t === 'hindsight_reflect') return 'Reflected on memory';
    if (t === 'load_skill') return 'Loaded skill';
    if (t === 'plan_set' || t === 'plan_step') return 'Updated plan';
    if (t === 'goal_update') return 'Updated goal';
    if (t === 'session_stats') return 'Checked telemetry';
    if (t.startsWith('mcp__')) return `Plugin · ${tool.slice(5).replace(/__/g, ' / ')}`;
    return tool || 'Action';
  }

  function toolChannelMeta(tool) {
    const t = String(tool || 'action').toLowerCase();
    if (t === 'read_file' || t === 'search_files' || t === 'list_dir' || t.startsWith('fs_')) {
      return { kind: 'read', code: 'FS' };
    }
    if (t === 'edit_file' || t === 'write_file' || t === 'create_file' || t === 'apply_verified_diff' || t === 'apply_patch') {
      return { kind: 'write', code: 'WR' };
    }
    if (t === 'terminal' || t === 'exec' || t === 'bg_task') {
      return { kind: 'exec', code: 'SH' };
    }
    if (t === 'web_search' || t === 'web_fetch') {
      return { kind: 'net', code: 'NET' };
    }
    if (t.startsWith('mcp__')) {
      return { kind: 'plugin', code: 'MCP' };
    }
    if (t === 'subagent') {
      return { kind: 'agent', code: 'AGT' };
    }
    if (t === 'memory_update' || t.startsWith('hindsight_')) {
      return { kind: 'mem', code: 'MEM' };
    }
    return { kind: 'sys', code: 'SYS' };
  }

  function barDimensions(cls, ms) {
    const raw = Number(ms);
    const lat = Number.isFinite(raw) && raw > 0 ? raw : 0.5;
    const w = Math.max(4, Math.min(22, Math.round(4 + Math.min(18, Math.log10(lat + 1) * 3.7))));
    const heights = {
      read: 48,
      tir: 56,
      calc: 68,
      sandbox: 82,
      fold: 44,
      rollback: 90,
      effect: 96,
      err: 100,
    };
    return { w, h: heights[cls] || 56 };
  }

  function init(host) {
    const esc = (s) => host.escHtml(String(s ?? ''));
    const escA = (s) => (host.escAttr ? host.escAttr(String(s ?? '')) : esc(s).replace(/"/g, '&quot;').replace(/'/g, '&#39;'));

    const prefs = loadPrefs();
    let changesOnly = false;
    let menuOpen = false;
    let tapeTooltipEl = null;

    function applyBodyClasses() {
      document.body.classList.remove('workbench-mode');
      document.body.classList.add('optics-hide-margin');
      document.body.classList.toggle('optics-hide-minimap', !prefs.showMinimap);
    }

    function ensureOpticsBar() {
      const topbarRight = document.querySelector('.topbar-right');
      const hostEl = topbarRight || document.getElementById('chat-pane');
      if (!hostEl) return null;
      let bar = document.getElementById('workbench-optics-bar');
      if (!bar) {
        bar = document.createElement('div');
        bar.id = 'workbench-optics-bar';
        bar.className = 'workbench-optics-bar';
        bar.innerHTML = `
          <button type="button" class="optics-active-filter hidden" id="changes-only-banner" title="Click to show all messages again">
            <span id="changes-only-banner-txt">Showing changes only</span>
            <span class="optics-reset-x">Show all ×</span>
          </button>
          <div class="popover-anchor" id="view-menu-anchor">
            <button type="button" class="optics-pill" id="view-menu-btn" aria-haspopup="true" aria-expanded="false" title="Customize chat layout, change filter, and visual telemetry">
              <span class="optics-ico" aria-hidden="true">⊞</span>
              <span>View</span>
              <span class="optics-caret" aria-hidden="true">▾</span>
            </button>
            <div class="optics-menu hidden" id="view-menu-popover" role="dialog" aria-label="Chat view options">
              <div class="optics-menu-section">
                <button type="button" class="optics-action-btn" id="opt-split-chat-btn">
                  <span>▥ Add Split Chat (up to 4)</span>
                  <kbd>Ctrl+Shift+D</kbd>
                </button>
              </div>

              <div class="optics-menu-section">
                <div class="optics-menu-title">Filter &amp; Visuals</div>
                <label class="optics-toggle-row">
                  <div>
                    <div class="optics-toggle-name">Changes only <span class="optics-count hidden" id="effects-lens-count">0</span></div>
                    <div class="optics-toggle-desc">Hide prose; show only file edits &amp; commands</div>
                  </div>
                  <input type="checkbox" id="opt-changes-only" />
                </label>
                <label class="optics-toggle-row">
                  <div>
                    <div class="optics-toggle-name">Thread map</div>
                    <div class="optics-toggle-desc">Right-edge jump rail showing recent vs. earlier turns</div>
                  </div>
                  <input type="checkbox" id="opt-show-minimap" />
                </label>
              </div>

              <div class="optics-menu-section optics-legend-sec">
                <div class="optics-menu-title">Activity Color Key</div>
                <div class="optics-legend-grid">
                  <span><i class="lg-dot cls-read"></i>Read / Search</span>
                  <span><i class="lg-dot cls-sandbox"></i>Sandbox Test</span>
                  <span><i class="lg-dot cls-effect"></i>File / Command</span>
                  <span><i class="lg-dot cls-rollback"></i>Compacted / Rollback</span>
                </div>
              </div>
            </div>
          </div>
        `;
        hostEl.insertBefore(bar, hostEl.firstChild);

        const menuBtn = bar.querySelector('#view-menu-btn');
        const menuPop = bar.querySelector('#view-menu-popover');

        menuBtn?.addEventListener('click', (e) => {
          e.stopPropagation();
          setMenuOpen(!menuOpen);
        });

        bar.querySelector('#changes-only-banner')?.addEventListener('click', () => {
          setChangesOnly(false);
        });

        bar.querySelector('#opt-split-chat-btn')?.addEventListener('click', () => {
          setMenuOpen(false);
          window.StudioModules?.SplitChat?.toggle?.();
        });

        bar.querySelector('#opt-changes-only')?.addEventListener('change', (e) => {
          setChangesOnly(e.target.checked);
        });
        bar.querySelector('#opt-show-minimap')?.addEventListener('change', (e) => {
          prefs.showMinimap = e.target.checked;
          savePrefs(prefs);
          applyBodyClasses();
          syncMenuControls();
          refreshTapeRail();
        });

        document.addEventListener('click', (e) => {
          if (menuOpen && menuPop && !e.target.closest('#view-menu-anchor')) {
            setMenuOpen(false);
          }
        });
      }
      return bar;
    }

    function setMenuOpen(open) {
      menuOpen = Boolean(open);
      const pop = document.getElementById('view-menu-popover');
      const btn = document.getElementById('view-menu-btn');
      if (pop) pop.classList.toggle('hidden', !menuOpen);
      if (btn) {
        btn.classList.toggle('active', menuOpen);
        btn.setAttribute('aria-expanded', menuOpen ? 'true' : 'false');
      }
      if (menuOpen) syncMenuControls();
    }

    function syncMenuControls() {
      const cOnly = document.getElementById('opt-changes-only');
      const sMap = document.getElementById('opt-show-minimap');
      if (cOnly) cOnly.checked = changesOnly;
      if (sMap) sMap.checked = prefs.showMinimap;
    }

    function ensureTapeRail() {
      const chatPane = document.getElementById('chat-pane');
      if (!chatPane) return null;
      let rail = document.getElementById('kv-tape-rail');
      if (!rail) {
        rail = document.createElement('aside');
        rail.id = 'kv-tape-rail';
        rail.className = 'kv-tape-rail hidden';
        rail.setAttribute('aria-label', 'Thread context map');
        chatPane.appendChild(rail);
      }
      if (!tapeTooltipEl) {
        tapeTooltipEl = document.createElement('div');
        tapeTooltipEl.id = 'kv-tape-tooltip';
        tapeTooltipEl.className = 'kv-tape-tooltip hidden';
        chatPane.appendChild(tapeTooltipEl);
      }
      return rail;
    }

    function setLayout() {
      applyBodyClasses();
      syncMenuControls();
    }

    function setChangesOnly(on) {
      changesOnly = Boolean(on);
      const chat = document.getElementById('chat');
      const banner = document.getElementById('changes-only-banner');
      const bannerTxt = document.getElementById('changes-only-banner-txt');
      if (chat) chat.classList.toggle('effects-only-lens', changesOnly);
      const count = chat ? chat.querySelectorAll('.msg-row.has-effect, .approval-card').length : 0;
      if (banner) {
        banner.classList.toggle('hidden', !changesOnly);
        if (bannerTxt) {
          bannerTxt.textContent = count > 0
            ? `Showing ${count} ${count === 1 ? 'change' : 'changes'} only`
            : 'Changes only (none yet)';
        }
      }
      syncMenuControls();
      if (changesOnly && count === 0) {
        host.showToast('No files edited or commands run in this thread yet.', 'info');
      }
    }

    function ensureRowMeta(row) {
      if (!row._optics) {
        row._optics = {
          hops: [],
          effects: 0,
          rollbacks: 0,
          folds: 0,
          tokS: null,
          elapsedSec: null,
        };
      }
      return row._optics;
    }

    function ensureSeismograph(row) {
      const head = row.querySelector('.tir-activity-head');
      if (!head) return null;
      let wrap = head.querySelector('.seismo-wrap');
      if (!wrap) {
        wrap = document.createElement('div');
        wrap.className = 'seismo-wrap';

        const track = document.createElement('div');
        track.className = 'seismo-track';
        track.setAttribute('aria-label', 'Activity timeline');

        const readout = document.createElement('span');
        readout.className = 'seismo-live-tip';
        readout.textContent = '';

        wrap.appendChild(track);
        wrap.appendChild(readout);

        const splitBtn = head.querySelector('.tir-split-link');
        if (splitBtn) head.insertBefore(wrap, splitBtn);
        else head.appendChild(wrap);
      }
      return wrap;
    }

    function ensureExpandedLegend(row) {
      const tray = row.querySelector('.tir-chips-tray');
      if (!tray || tray.querySelector('.tir-tray-legend')) return;
      const leg = document.createElement('div');
      leg.className = 'tir-tray-legend';
      leg.innerHTML = `
        <span><i class="lg-dot cls-read"></i>Read</span>
        <span><i class="lg-dot cls-sandbox"></i>Test</span>
        <span><i class="lg-dot cls-effect"></i>Change</span>
        <span><i class="lg-dot cls-rollback"></i>Rollback</span>
      `;
      tray.appendChild(leg);
    }

    function renderSidenote(row, isRecent) {
      if (!row || !row.classList.contains('assistant')) return;
      if (document.body.classList.contains('optics-hide-margin')) return;
      const meta = ensureRowMeta(row);
      let note = row.querySelector(':scope > .margin-sidenote');
      if (!note) {
        note = document.createElement('aside');
        note.className = 'margin-sidenote';
        row.appendChild(note);
      }
      const hopCount = meta.hops.length;
      const isCompacted = meta.folds > 0 || meta.rollbacks > 0;
      const kvBadge = isCompacted
        ? '<span class="side-kv folded" title="Context folding or rollback recorded on this turn">○ Compacted</span>'
        : (isRecent
          ? '<span class="side-kv hot" title="Recent turn in this thread">● Recent</span>'
          : '<span class="side-kv folded" title="Earlier turn in this thread">○ Earlier</span>');

      const stats = [];
      if (hopCount > 0) stats.push(`${hopCount} step${hopCount === 1 ? '' : 's'}`);
      if (meta.effects > 0) stats.push(`${meta.effects} change${meta.effects === 1 ? '' : 's'}`);
      if (meta.tokS != null && Number(meta.tokS) > 0) stats.push(`${Math.round(meta.tokS)} tok/s`);

      const miniBars = meta.hops.slice(-24).map((h) => {
        const { w, h: pct } = barDimensions(h.cls, h.ms);
        return `<span class="seismo-bar cls-${h.cls}" style="width:${Math.max(2, Math.round(w * 0.7))}px;height:${pct}%" title="${escA(h.tip)}"></span>`;
      }).join('');

      note.innerHTML = `
        <div class="side-head">
          ${kvBadge}
          ${meta.elapsedSec ? `<span class="side-sec">${esc(meta.elapsedSec)}s</span>` : ''}
        </div>
        ${miniBars ? `<div class="side-seismo" title="Activity timeline: blue=read, green=test, orange=change">${miniBars}</div>` : ''}
        ${stats.length ? `<div class="side-meta">${esc(stats.join(' · '))}</div>` : ''}
      `;
    }

    function recordHop(row, info) {
      if (!row) return;
      const meta = ensureRowMeta(row);
      const cls = classifyHop(info.kind, info.tool, info.ok);
      const rawMs = Number(info.ms);
      const ms = Number.isFinite(rawMs) && rawMs >= 0 ? rawMs : 0;
      const tip = info.kind === 'kv_rollback'
        ? `Memory rollback (-${info.tokens || 0} tok)`
        : info.kind === 'kv_fold'
          ? `Compacted context (-${info.tokens || 0} tok)`
          : `${friendlyToolLabel(info.tool)} · ${ms.toFixed(1)}ms${info.summary ? ` — ${info.summary}` : ''}`;

      meta.hops.push({ cls, ms, tip });
      if (meta.hops.length > 40) meta.hops.splice(0, meta.hops.length - 40);
      if (info.kind === 'kv_rollback') meta.rollbacks += 1;
      if (info.kind === 'kv_fold') meta.folds += 1;

      ensureExpandedLegend(row);
      const wrap = ensureSeismograph(row);
      if (wrap) {
        const track = wrap.querySelector('.seismo-track');
        const readout = wrap.querySelector('.seismo-live-tip');
        if (track) {
          if (track.children.length >= 40) {
            track.firstElementChild?.remove();
          }
          const { w, h } = barDimensions(cls, ms);
          const bar = document.createElement('button');
          bar.type = 'button';
          bar.className = `seismo-bar cls-${cls}`;
          bar.style.width = `${w}px`;
          bar.style.height = `${h}%`;
          bar.title = tip;
          bar.setAttribute('aria-label', tip);
          bar.onmouseenter = () => {
            if (readout) readout.textContent = tip.length > 48 ? tip.slice(0, 48) + '…' : tip;
          };
          bar.onmouseleave = () => {
            if (readout) readout.textContent = '';
          };
          bar.onclick = (e) => {
            e.stopPropagation();
            const act = row.querySelector('.tir-activity');
            if (act) {
              act.classList.add('expanded');
              act.querySelector('.tir-summary-pill')?.setAttribute('aria-expanded', 'true');
            }
          };
          track.appendChild(bar);
        }
      }

      renderSidenote(row, true);
      scheduleRefreshTapeRail();
    }

    function recordEffect(row, info) {
      if (!row) return;
      const meta = ensureRowMeta(row);
      meta.effects += 1;
      row.classList.add('has-effect');

      recordHop(row, {
        kind: 'outer_effect',
        tool: info.tool || 'effect',
        ms: info.ms || 12,
        ok: info.ok !== false,
        summary: info.status || '',
      });

      let ledger = row.querySelector('.membrane-ledger');
      if (!ledger) {
        ledger = document.createElement('div');
        ledger.className = 'membrane-ledger';
        const bub = row.querySelector('.bubble');
        if (bub) row.insertBefore(ledger, bub);
        else row.appendChild(ledger);
      }

      const isErr = info.ok === false;
      const chanMeta = toolChannelMeta(info.tool);
      const rawOut = String(info.output || info.summary || '').trim();
      const hasOut = rawOut.length > 0;
      const isLongOut = rawOut.length > 260;

      const card = document.createElement('div');
      card.className = 'membrane-receipt ' + (isErr ? 'err' : 'ok') + (hasOut ? '' : ' no-out');
      card.dataset.toolKind = chanMeta.kind;

      const head = document.createElement('div');
      head.className = 'membrane-receipt-head';

      const leftEl = document.createElement(hasOut ? 'button' : 'div');
      leftEl.className = hasOut ? 'membrane-head-btn' : 'membrane-head-left';
      if (hasOut) {
        leftEl.type = 'button';
        leftEl.setAttribute('aria-expanded', 'true');
        leftEl.title = 'Toggle output well';
      }

      const led = document.createElement('span');
      led.className = 'membrane-led ' + (isErr ? 'err' : 'ok');
      led.setAttribute('aria-hidden', 'true');

      const chan = document.createElement('span');
      chan.className = 'membrane-chan';
      chan.textContent = chanMeta.code;

      const verb = document.createElement('span');
      verb.className = 'membrane-verb';
      verb.textContent = `${friendlyToolLabel(info.tool)}`;

      leftEl.appendChild(led);
      leftEl.appendChild(chan);
      leftEl.appendChild(verb);

      if (hasOut) {
        const chev = document.createElement('span');
        chev.className = 'membrane-chev';
        chev.setAttribute('aria-hidden', 'true');
        chev.textContent = '▾';
        leftEl.appendChild(chev);
      }

      const rightEl = document.createElement('div');
      rightEl.className = 'membrane-head-right';

      let expandBtn = null;
      if (isLongOut) {
        expandBtn = document.createElement('button');
        expandBtn.type = 'button';
        expandBtn.className = 'membrane-expand-btn';
        expandBtn.textContent = 'MORE';
        expandBtn.title = 'Expand full output';
        expandBtn.setAttribute('aria-expanded', 'false');
        rightEl.appendChild(expandBtn);
      }

      const badge = document.createElement('span');
      badge.className = 'membrane-seal ' + (isErr ? 'err' : 'ok');
      badge.textContent = isErr ? 'ERR' : 'OK';
      badge.title = isErr ? 'Failed' : 'Completed';
      badge.setAttribute('aria-label', isErr ? 'Failed' : 'Done');
      rightEl.appendChild(badge);

      head.appendChild(leftEl);
      head.appendChild(rightEl);
      card.appendChild(head);

      if (hasOut) {
        const preview = document.createElement('pre');
        preview.className = 'membrane-out';
        const clipped = isLongOut ? rawOut.slice(0, 260) + '…' : rawOut;
        preview.textContent = clipped;

        leftEl.onclick = () => {
          const collapsed = card.classList.toggle('collapsed');
          leftEl.setAttribute('aria-expanded', collapsed ? 'false' : 'true');
        };

        if (isLongOut) {
          preview.title = 'Click to expand full output';
          preview.classList.add('expandable');
          const toggleExpand = () => {
            if (card.classList.contains('collapsed')) {
              card.classList.remove('collapsed');
              leftEl.setAttribute('aria-expanded', 'true');
            }
            const expanded = preview.classList.toggle('expanded');
            preview.textContent = expanded ? rawOut.slice(0, 4000) : clipped;
            if (expandBtn) {
              expandBtn.textContent = expanded ? 'LESS' : 'MORE';
              expandBtn.title = expanded ? 'Collapse output' : 'Expand full output';
              expandBtn.setAttribute('aria-expanded', expanded ? 'true' : 'false');
            }
          };
          preview.onclick = toggleExpand;
          if (expandBtn) expandBtn.onclick = toggleExpand;
        }
        card.appendChild(preview);
      }

      ledger.appendChild(card);
      renderSidenote(row, true);
      syncChat();
    }

    function onTurnComplete(row, trace, elapsedSec) {
      if (!row) return;
      const meta = ensureRowMeta(row);
      meta.tokS = trace?.decode_tok_s ?? null;
      meta.elapsedSec = elapsedSec || null;
      syncChat();
    }

    let tapeRailRaf = null;
    function scheduleRefreshTapeRail() {
      if (tapeRailRaf) return;
      tapeRailRaf = requestAnimationFrame(() => {
        tapeRailRaf = null;
        refreshTapeRail();
      });
    }

    function refreshTapeRail() {
      const rail = ensureTapeRail();
      const chat = document.getElementById('chat');
      const bar = ensureOpticsBar();
      if (!rail || !chat) return;

      const rows = Array.from(chat.querySelectorAll(':scope > .msg-row'));
      const assistantRows = rows.filter((r) => r.classList.contains('assistant'));
      const hasMessages = rows.length > 0;

      if (bar) {
        const inChat = Boolean(document.getElementById('view-chat')?.classList.contains('active'));
        bar.classList.toggle('hidden', !inChat);
        const effCount = chat.querySelectorAll('.msg-row.has-effect, .approval-card').length;
        const badge = document.getElementById('effects-lens-count');
        if (badge) {
          badge.textContent = String(effCount);
          badge.classList.toggle('hidden', effCount === 0);
        }
      }

      if (!hasMessages || assistantRows.length === 0 || !prefs.showMinimap) {
        rail.classList.add('hidden');
        rail.innerHTML = '';
        if (tapeTooltipEl) tapeTooltipEl.classList.add('hidden');
        assistantRows.forEach((aRow, idx) => {
          renderSidenote(aRow, idx >= Math.max(0, assistantRows.length - 2));
        });
        return;
      }

      rail.classList.remove('hidden');
      rail.innerHTML = '<div class="kv-tape-cap" title="Thread map: gold = recent, gray = earlier/compacted, dot = file/command change">MAP</div>';

      const totalTurns = assistantRows.length;
      assistantRows.forEach((aRow, idx) => {
        const meta = ensureRowMeta(aRow);
        const isCompacted = meta.folds > 0 || meta.rollbacks > 0;
        const isRecent = idx >= Math.max(0, totalTurns - 2);
        renderSidenote(aRow, isRecent);

        const seg = document.createElement('button');
        seg.type = 'button';
        seg.className = 'kv-tape-seg ' + (!isCompacted && isRecent ? 'hot' : 'folded');
        if (meta.effects > 0 || aRow.classList.contains('has-effect')) seg.classList.add('has-effect');
        if (meta.rollbacks > 0) seg.classList.add('has-rollback');

        const textLen = (aRow.querySelector('.bubble')?.textContent || '').length;
        seg.style.flexGrow = String(Math.max(1, Math.min(6, Math.ceil(textLen / 350))));

        const prevRow = aRow.previousElementSibling;
        const promptPreview = prevRow?.classList.contains('user')
          ? (prevRow.querySelector('.bubble')?.textContent || '').trim().slice(0, 64)
          : '';
        const turnStateLabel = isCompacted ? 'Compacted' : (isRecent ? 'Recent' : 'Earlier');
        const header = `Turn ${idx + 1} of ${totalTurns} · ${turnStateLabel}`;
        const extras = [];
        if (meta.hops.length) extras.push(`${meta.hops.length} step${meta.hops.length === 1 ? '' : 's'}`);
        if (meta.effects) extras.push(`${meta.effects} file/command change${meta.effects === 1 ? '' : 's'}`);
        if (meta.rollbacks) extras.push(`${meta.rollbacks} rollback`);
        const detailLine = extras.join(' · ');
        const fullTip = [header, detailLine, promptPreview ? `"${promptPreview}"` : ''].filter(Boolean).join('\n');

        seg.setAttribute('aria-label', fullTip);
        seg.onmouseenter = () => {
          if (!tapeTooltipEl) return;
          tapeTooltipEl.textContent = fullTip;
          const paneRect = document.getElementById('chat-pane')?.getBoundingClientRect();
          const segRect = seg.getBoundingClientRect();
          if (paneRect) {
            const top = Math.max(46, Math.min(paneRect.height - 84, segRect.top - paneRect.top));
            tapeTooltipEl.style.top = `${top}px`;
          }
          tapeTooltipEl.classList.remove('hidden');
        };
        seg.onmouseleave = () => {
          tapeTooltipEl?.classList.add('hidden');
        };
        seg.onclick = () => {
          const target = prevRow?.classList.contains('user') ? prevRow : aRow;
          target.scrollIntoView({ behavior: 'smooth', block: 'start' });
          target.classList.add('tape-flash');
          setTimeout(() => target.classList.remove('tape-flash'), 900);
        };
        rail.appendChild(seg);
      });
    }

    function syncChat() {
      const chat = document.getElementById('chat');
      if (chat && !chat.querySelector('.msg-row') && changesOnly) {
        setChangesOnly(false);
      }
      scheduleRefreshTapeRail();
    }

    document.addEventListener('keydown', (e) => {
      if (e.key === 'Escape' && menuOpen) {
        e.preventDefault();
        e.stopPropagation();
        e.stopImmediatePropagation();
        setMenuOpen(false);
        return;
      }
      if ((e.ctrlKey || e.metaKey) && e.shiftKey) {
        const k = e.key.toLowerCase();
        if (k === 'e') {
          e.preventDefault();
          setChangesOnly(!changesOnly);
        }
      }
    });

    ensureOpticsBar();
    ensureTapeRail();
    applyBodyClasses();
    syncMenuControls();

    return {
      recordHop,
      recordEffect,
      onTurnComplete,
      syncChat,
      setWorkbenchMode: (on) => setLayout(on ? 'page' : 'bubbles'),
      setEffectsOnly: (on) => setChangesOnly(on),
      isMenuOpen: () => menuOpen,
      closeMenu: () => setMenuOpen(false),
    };
  }

  window.StudioModules.WorkbenchOptics = {
    _api: null,
    init(host) {
      this._api = init(host);
      return this._api;
    },
    recordHop(row, info) { this._api?.recordHop?.(row, info); },
    recordEffect(row, info) { this._api?.recordEffect?.(row, info); },
    onTurnComplete(row, trace, elapsedSec) { this._api?.onTurnComplete?.(row, trace, elapsedSec); },
    syncChat() { this._api?.syncChat?.(); },
    setWorkbenchMode(on) { this._api?.setWorkbenchMode?.(on); },
    setEffectsOnly(on) { this._api?.setEffectsOnly?.(on); },
    isMenuOpen() { return Boolean(this._api?.isMenuOpen?.()); },
    closeMenu() { this._api?.closeMenu?.(); },
  };
})();
