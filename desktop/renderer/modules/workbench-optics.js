/* Modesty Workbench Optics — Ideas 1, 2, 3 & 4 (Zero-Build, XSS-Safe)
 *  1. Tufte Workbench: Notebook chapter prompts + wide-screen right-margin sidenotes (Ctrl+Shift+W)
 *  2. Cognitive Seismograph: live inline TIR/tool micro-bar oscilloscope inside .tir-activity
 *  3. KV-Cache Tape Head: vertical context minimap showing KV-hot vs folded turns, effects & rollbacks
 *  4. Membrane Ledger + Effects Only Lens: tactile outer-membrane receipts + chronological changelog filter (Ctrl+Shift+E)
 */
(function () {
  'use strict';

  window.StudioModules = window.StudioModules || {};

  const WORKBENCH_PREF_KEY = 'modesty_workbench_mode_v1';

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

  function barDimensions(cls, ms) {
    const lat = Math.max(0.5, Number(ms || 1));
    // Logarithmic width (3px..11px) so sub-ms hops and 80ms sandbox tests both stay legible
    const w = Math.max(3, Math.min(11, Math.round(3 + Math.log10(lat + 1) * 3.6)));
    const heights = {
      read: 48,
      tir: 56,
      calc: 68,
      sandbox: 82,
      fold: 42,
      rollback: 90,
      effect: 96,
      err: 100,
    };
    return { w, h: heights[cls] || 56 };
  }

  function init(host) {
    const esc = (s) => host.escHtml(String(s ?? ''));

    let workbenchMode = localStorage.getItem(WORKBENCH_PREF_KEY) !== '0';
    let effectsOnly = false;
    let tapeTooltipEl = null;

    function ensureOpticsBar() {
      const chatPane = document.getElementById('chat-pane');
      if (!chatPane) return null;
      let bar = document.getElementById('workbench-optics-bar');
      if (!bar) {
        bar = document.createElement('div');
        bar.id = 'workbench-optics-bar';
        bar.className = 'workbench-optics-bar hidden';
        bar.innerHTML = `
          <button type="button" class="optics-pill" id="workbench-mode-btn" title="Toggle Tufte Workbench / Notebook layout (Ctrl+Shift+W)">
            <span class="optics-dot"></span>
            <span id="workbench-mode-lbl">Notebook</span>
          </button>
          <button type="button" class="optics-pill" id="effects-lens-btn" title="Show only outer-membrane file/command mutations (Ctrl+Shift+E)">
            <span>Effects Only</span>
            <span class="optics-count hidden" id="effects-lens-count">0</span>
          </button>
        `;
        chatPane.insertBefore(bar, chatPane.firstChild);

        bar.querySelector('#workbench-mode-btn')?.addEventListener('click', () => {
          setWorkbenchMode(!workbenchMode);
        });
        bar.querySelector('#effects-lens-btn')?.addEventListener('click', () => {
          setEffectsOnly(!effectsOnly);
        });
      }
      return bar;
    }

    function ensureTapeRail() {
      const chatPane = document.getElementById('chat-pane');
      if (!chatPane) return null;
      let rail = document.getElementById('kv-tape-rail');
      if (!rail) {
        rail = document.createElement('aside');
        rail.id = 'kv-tape-rail';
        rail.className = 'kv-tape-rail hidden';
        rail.setAttribute('aria-label', 'KV Context Tape Head');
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

    function setWorkbenchMode(on) {
      workbenchMode = Boolean(on);
      try { localStorage.setItem(WORKBENCH_PREF_KEY, workbenchMode ? '1' : '0'); } catch {}
      document.body.classList.toggle('workbench-mode', workbenchMode);
      const btn = document.getElementById('workbench-mode-btn');
      const lbl = document.getElementById('workbench-mode-lbl');
      if (btn) btn.classList.toggle('active', workbenchMode);
      if (lbl) lbl.textContent = workbenchMode ? 'Notebook' : 'Bubbles';
      syncChat();
    }

    function setEffectsOnly(on) {
      effectsOnly = Boolean(on);
      const chat = document.getElementById('chat');
      const btn = document.getElementById('effects-lens-btn');
      if (chat) chat.classList.toggle('effects-only-lens', effectsOnly);
      if (btn) btn.classList.toggle('active', effectsOnly);
      if (effectsOnly) {
        const count = chat ? chat.querySelectorAll('.msg-row.has-effect, .approval-card').length : 0;
        if (count === 0) {
          host.showToast('No outer-membrane mutations recorded in this thread yet.', 'info');
        }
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
      let track = head.querySelector('.seismo-track');
      if (!track) {
        track = document.createElement('div');
        track.className = 'seismo-track';
        track.setAttribute('aria-label', 'Cognitive Seismograph');
        const splitBtn = head.querySelector('.tir-split-link');
        if (splitBtn) head.insertBefore(track, splitBtn);
        else head.appendChild(track);
      }
      return track;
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
        ? '<span class="side-kv hot" title="Active verbatim prefix in GPU KV cache">KV HOT</span>'
        : '<span class="side-kv folded" title="Completed turn subject to Outer KV-Fold">FOLDED</span>';

      const stats = [];
      if (hopCount > 0) stats.push(`${hopCount} TIR`);
      if (meta.effects > 0) stats.push(`${meta.effects} effect${meta.effects === 1 ? '' : 's'}`);
      if (meta.rollbacks > 0) stats.push(`${meta.rollbacks} rollback`);
      if (meta.tokS != null && Number(meta.tokS) > 0) stats.push(`${Math.round(meta.tokS)} t/s`);

      const miniBars = meta.hops.slice(-24).map((h) => {
        const { w, h: pct } = barDimensions(h.cls, h.ms);
        return `<span class="seismo-bar cls-${h.cls}" style="width:${Math.max(2, Math.round(w * 0.7))}px;height:${pct}%" title="${esc(h.tip)}"></span>`;
      }).join('');

      note.innerHTML = `
        <div class="side-head">
          ${kvBadge}
          ${meta.elapsedSec ? `<span class="side-sec">${esc(meta.elapsedSec)}s</span>` : ''}
        </div>
        ${miniBars ? `<div class="side-seismo">${miniBars}</div>` : ''}
        ${stats.length ? `<div class="side-meta">${esc(stats.join(' · '))}</div>` : ''}
      `;
    }

    function recordHop(row, info) {
      if (!row) return;
      const meta = ensureRowMeta(row);
      const cls = classifyHop(info.kind, info.tool, info.ok);
      const ms = Number(info.ms || 0);
      const tip = info.kind === 'kv_rollback'
        ? `KV rollback (-${info.tokens || 0} tok)`
        : info.kind === 'kv_fold'
          ? `KV fold (-${info.tokens || 0} tok)`
          : `${info.tool || 'tir'} · ${ms.toFixed(1)}ms${info.summary ? ` — ${info.summary}` : ''}`;

      meta.hops.push({ cls, ms, tip });
      if (info.kind === 'kv_rollback') meta.rollbacks += 1;
      if (info.kind === 'kv_fold') meta.folds += 1;

      const track = ensureSeismograph(row);
      if (track) {
        // Keep last 48 bars in the inline oscilloscope so huge 100-hop turns stay crisp
        if (track.children.length >= 48) {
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
      verb.textContent = `⛨ ${info.tool || 'effect'}`;

      const badge = document.createElement('span');
      badge.className = 'membrane-seal ' + (info.ok === false ? 'err' : 'ok');
      badge.textContent = info.ok === false ? '✗ FAILED' : `✓ ${(info.status || 'APPLIED').toUpperCase()}`;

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

      if (!hasMessages || assistantRows.length === 0) {
        rail.classList.add('hidden');
        rail.innerHTML = '';
        if (tapeTooltipEl) tapeTooltipEl.classList.add('hidden');
        return;
      }

      rail.classList.remove('hidden');
      rail.innerHTML = '';

      // Group rows into turns (each assistant row represents a turn anchor; latest 2 are KV-hot)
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

        // Proportional weight based on text length (clamped for visual balance)
        const textLen = (aRow.querySelector('.bubble')?.textContent || '').length;
        seg.style.flexGrow = String(Math.max(1, Math.min(6, Math.ceil(textLen / 350))));

        const prevRow = aRow.previousElementSibling;
        const promptPreview = prevRow?.classList.contains('user')
          ? (prevRow.querySelector('.bubble')?.textContent || '').trim().slice(0, 52)
          : '';
        const summaryParts = [
          `Turn ${idx + 1}`,
          kvHot ? 'KV Hot' : 'KV Folded',
        ];
        if (meta.hops.length) summaryParts.push(`${meta.hops.length} TIR`);
        if (meta.effects) summaryParts.push(`${meta.effects} effect${meta.effects === 1 ? '' : 's'}`);
        if (meta.rollbacks) summaryParts.push(`${meta.rollbacks} rollback`);
        const label = summaryParts.join(' · ') + (promptPreview ? `\n${promptPreview}` : '');

        seg.setAttribute('aria-label', label);
        seg.onmouseenter = () => {
          if (!tapeTooltipEl) return;
          tapeTooltipEl.textContent = label;
          const paneRect = document.getElementById('chat-pane')?.getBoundingClientRect();
          const segRect = seg.getBoundingClientRect();
          if (paneRect) {
            const top = Math.max(46, Math.min(paneRect.height - 64, segRect.top - paneRect.top));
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
      if (chat && !chat.querySelector('.msg-row') && effectsOnly) {
        setEffectsOnly(false);
      }
      refreshTapeRail();
    }

    document.addEventListener('keydown', (e) => {
      if ((e.ctrlKey || e.metaKey) && e.shiftKey) {
        const k = e.key.toLowerCase();
        if (k === 'w') {
          e.preventDefault();
          setWorkbenchMode(!workbenchMode);
          host.showToast(workbenchMode ? 'Notebook Workbench layout enabled.' : 'Classic Bubbles layout enabled.', 'info');
        } else if (k === 'e') {
          e.preventDefault();
          setEffectsOnly(!effectsOnly);
        }
      }
    });

    ensureOpticsBar();
    ensureTapeRail();
    setWorkbenchMode(workbenchMode);

    return {
      recordHop,
      recordEffect,
      onTurnComplete,
      syncChat,
      setWorkbenchMode,
      setEffectsOnly,
      isWorkbenchMode: () => workbenchMode,
      isEffectsOnly: () => effectsOnly,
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
  };
})();
