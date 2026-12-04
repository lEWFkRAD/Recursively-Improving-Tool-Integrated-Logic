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
        layout: raw.layout === 'bubbles' ? 'bubbles' : 'page',
        showMargin: raw.showMargin !== false,
        showMinimap: raw.showMinimap !== false,
      };
    } catch {
      return { layout: 'page', showMargin: true, showMinimap: true };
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
    if (t === 'edit_file') return 'Edited file';
    if (t === 'write_file') return 'Wrote file';
    if (t === 'apply_verified_diff') return 'Applied verified diff';
    if (t === 'terminal' || t === 'exec') return 'Ran shell command';
    if (t === 'self_rebuild') return 'Rebuilt Modesty';
    if (t === 'job') return 'Updated durable job';
    if (t === 'file_attach') return 'Attached file';
    if (t.startsWith('mcp__')) return `Plugin · ${tool.slice(5).replace(/__/g, ' / ')}`;
    return tool || 'Action';
  }

  function barDimensions(cls, ms) {
    const lat = Math.max(0.5, Number(ms || 1));
    const w = Math.max(4, Math.min(12, Math.round(4 + Math.log10(lat + 1) * 3.5)));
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
      document.body.classList.toggle('workbench-mode', prefs.layout === 'page');
      document.body.classList.toggle('optics-hide-margin', !prefs.showMargin);
      document.body.classList.toggle('optics-hide-minimap', !prefs.showMinimap);
    }

    function ensureOpticsBar() {
      const chatPane = document.getElementById('chat-pane');
      if (!chatPane) return null;
      let bar = document.getElementById('workbench-optics-bar');
      if (!bar) {
        bar = document.createElement('div');
        bar.id = 'workbench-optics-bar';
        bar.className = 'workbench-optics-bar hidden';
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
                <div class="optics-menu-title">Layout</div>
                <div class="optics-seg" role="group" aria-label="Message layout">
                  <button type="button" class="optics-seg-btn" data-layout="page">
                    <strong>Page</strong>
                    <span>Document + notes</span>
                  </button>
                  <button type="button" class="optics-seg-btn" data-layout="bubbles">
                    <strong>Bubbles</strong>
                    <span>Classic chat</span>
                  </button>
                </div>
                <button type="button" class="optics-action-btn" id="opt-split-chat-btn">
                  <span>▥ Split Chat (Two Chats)</span>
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
                    <div class="optics-toggle-name">Margin telemetry</div>
                    <div class="optics-toggle-desc">Show speed &amp; memory state beside replies (wide screens)</div>
                  </div>
                  <input type="checkbox" id="opt-show-margin" />
                </label>
                <label class="optics-toggle-row">
                  <div>
                    <div class="optics-toggle-name">Thread map</div>
                    <div class="optics-toggle-desc">Right-edge jump rail showing active vs. compacted turns</div>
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
        chatPane.insertBefore(bar, chatPane.firstChild);

        const menuBtn = bar.querySelector('#view-menu-btn');
        const menuPop = bar.querySelector('#view-menu-popover');

        menuBtn?.addEventListener('click', (e) => {
          e.stopPropagation();
          setMenuOpen(!menuOpen);
        });

        bar.querySelector('#changes-only-banner')?.addEventListener('click', () => {
          setChangesOnly(false);
        });

        bar.querySelectorAll('[data-layout]').forEach((btn) => {
          btn.addEventListener('click', () => {
            setLayout(btn.dataset.layout);
          });
        });

        bar.querySelector('#opt-split-chat-btn')?.addEventListener('click', () => {
          setMenuOpen(false);
          window.StudioModules?.SplitChat?.toggle?.();
        });

        bar.querySelector('#opt-changes-only')?.addEventListener('change', (e) => {
          setChangesOnly(e.target.checked);
        });
        bar.querySelector('#opt-show-margin')?.addEventListener('change', (e) => {
          prefs.showMargin = e.target.checked;
          savePrefs(prefs);
          applyBodyClasses();
          syncMenuControls();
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
      document.querySelectorAll('#view-menu-popover [data-layout]').forEach((btn) => {
        btn.classList.toggle('active', btn.dataset.layout === prefs.layout);
      });
      const cOnly = document.getElementById('opt-changes-only');
      const sMarg = document.getElementById('opt-show-margin');
      const sMap = document.getElementById('opt-show-minimap');
      if (cOnly) cOnly.checked = changesOnly;
      if (sMarg) sMarg.checked = prefs.showMargin;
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

    function setLayout(mode) {
      prefs.layout = mode === 'bubbles' ? 'bubbles' : 'page';
      savePrefs(prefs);
      applyBodyClasses();
      syncMenuControls();
      syncChat();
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

    function renderSidenote(row, kvHot) {
      if (!row || !row.classList.contains('assistant')) return;
      const meta = ensureRowMeta(row);
      let note = row.querySelector(':scope > .margin-sidenote');
      if (!note) {
        note = document.createElement('aside');
        note.className = 'margin-sidenote';
        row.appendChild(note);
      }
      const hopCount = meta.hops.length;
      const kvBadge = kvHot
        ? '<span class="side-kv hot" title="Full turn is kept verbatim in active GPU memory">● In memory</span>'
        : '<span class="side-kv folded" title="Older tool logs are trimmed automatically to stay fast">○ Compacted</span>';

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
      const ms = Number(info.ms || 0);
      const tip = info.kind === 'kv_rollback'
        ? `Memory rollback (-${info.tokens || 0} tok)`
        : info.kind === 'kv_fold'
          ? `Compacted context (-${info.tokens || 0} tok)`
          : `${friendlyToolLabel(info.tool)} · ${ms.toFixed(1)}ms${info.summary ? ` — ${info.summary}` : ''}`;

      meta.hops.push({ cls, ms, tip });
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
      refreshTapeRail();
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

      const card = document.createElement('div');
      card.className = 'membrane-receipt ' + (info.ok === false ? 'err' : 'ok');

      const head = document.createElement('div');
      head.className = 'membrane-receipt-head';

      const verb = document.createElement('span');
      verb.className = 'membrane-verb';
      verb.textContent = `${friendlyToolLabel(info.tool)}`;

      const badge = document.createElement('span');
      badge.className = 'membrane-seal ' + (info.ok === false ? 'err' : 'ok');
      badge.textContent = info.ok === false ? '✗ Failed' : '✓ Done';

      head.appendChild(verb);
      head.appendChild(badge);
      card.appendChild(head);

      const rawOut = String(info.output || info.summary || '').trim();
      if (rawOut) {
        const preview = document.createElement('pre');
        preview.className = 'membrane-out';
        const clipped = rawOut.length > 260 ? rawOut.slice(0, 260) + '…' : rawOut;
        preview.textContent = clipped;
        if (rawOut.length > 260) {
          preview.title = 'Click to expand full output';
          preview.classList.add('expandable');
          preview.onclick = () => {
            const expanded = preview.classList.toggle('expanded');
            preview.textContent = expanded ? rawOut.slice(0, 4000) : clipped;
          };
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

    function refreshTapeRail() {
      const rail = ensureTapeRail();
      const chat = document.getElementById('chat');
      const bar = ensureOpticsBar();
      if (!rail || !chat) return;

      const rows = Array.from(chat.querySelectorAll(':scope > .msg-row'));
      const assistantRows = rows.filter((r) => r.classList.contains('assistant'));
      const hasMessages = rows.length > 0;

      if (bar) {
        bar.classList.toggle('hidden', !hasMessages);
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
      rail.innerHTML = '<div class="kv-tape-cap" title="Thread map: gold = in memory, gray = compacted, dot = file/command change">MAP</div>';

      const totalTurns = assistantRows.length;
      assistantRows.forEach((aRow, idx) => {
        const kvHot = idx >= Math.max(0, totalTurns - 2);
        const meta = ensureRowMeta(aRow);
        renderSidenote(aRow, kvHot);

        const seg = document.createElement('button');
        seg.type = 'button';
        seg.className = 'kv-tape-seg ' + (kvHot ? 'hot' : 'folded');
        if (meta.effects > 0 || aRow.classList.contains('has-effect')) seg.classList.add('has-effect');
        if (meta.rollbacks > 0) seg.classList.add('has-rollback');

        const textLen = (aRow.querySelector('.bubble')?.textContent || '').length;
        seg.style.flexGrow = String(Math.max(1, Math.min(6, Math.ceil(textLen / 350))));

        const prevRow = aRow.previousElementSibling;
        const promptPreview = prevRow?.classList.contains('user')
          ? (prevRow.querySelector('.bubble')?.textContent || '').trim().slice(0, 64)
          : '';
        const header = `Turn ${idx + 1} of ${totalTurns} · ${kvHot ? 'In active memory' : 'Compacted'}`;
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
      refreshTapeRail();
    }

    document.addEventListener('keydown', (e) => {
      if (e.key === 'Escape' && menuOpen) {
        setMenuOpen(false);
        return;
      }
      if ((e.ctrlKey || e.metaKey) && e.shiftKey) {
        const k = e.key.toLowerCase();
        if (k === 'w') {
          e.preventDefault();
          const next = prefs.layout === 'page' ? 'bubbles' : 'page';
          setLayout(next);
          host.showToast(next === 'page' ? 'Switched to Page layout (with margin notes).' : 'Switched to Classic Bubbles layout.', 'info');
        } else if (k === 'e') {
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
