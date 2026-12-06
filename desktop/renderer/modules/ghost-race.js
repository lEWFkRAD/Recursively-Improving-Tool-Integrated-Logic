/* ==========================================================================
   Sovereign Studio — Speculative K=4 Ghost Tournament Strip (Pillar 2)
   Zero-build classic script module (file:// & http:// compatible)
   ========================================================================== */
(function () {
  'use strict';

  window.StudioModules = window.StudioModules || {};

  const LANE_IDS = ['A', 'B', 'C', 'D'];
  const DEFAULT_STRATEGIES = [
    'Direct hunk fix',
    'Structured refactor',
    'Conservative guard',
    'Alternative hypothesis',
  ];

  function createGhostRace() {
    let host = null;
    let specEnabled = false;
    let running = false;
    let activeAbort = null;
    let lanes = [];
    let winnerId = null;
    let kvHitPct = null;
    let startedAt = 0;
    let timerHandle = null;
    let lastPrompt = '';
    let lastError = '';

    const $ = (sel) => document.querySelector(sel);

    function resetLanes() {
      lanes = LANE_IDS.map((id, idx) => ({
        id,
        branch: `whatif-b${idx}`,
        strategy: DEFAULT_STRATEGIES[idx],
        temperature: [0.0, 0.35, 0.65, 0.85][idx],
        status: 'testing', // testing | pass | folded | winner
        tok_s: 0,
        tir_hops: 0,
        verify_ms: null,
        summary: 'Queued on Basalt slot…',
        counterexample: '',
        reasoning: '',
        content: '',
        diff: '',
      }));
      winnerId = null;
      kvHitPct = null;
      lastError = '';
    }

    function isEnabled() {
      return specEnabled;
    }

    function isRunning() {
      return running;
    }

    function setEnabled(next) {
      specEnabled = Boolean(next);
      localStorage.setItem('modesty_spec_mode', specEnabled ? '1' : '0');
      renderToggle();
      host?.emit('spec:toggled', specEnabled);
    }

    function toggle() {
      setEnabled(!specEnabled);
      host?.showToast(
        specEnabled
          ? 'Spec ×4 active — next prompt races 4 parallel Basalt branches in bwrap.'
          : 'Switched back to Single branch mode.',
        'info'
      );
    }

    function renderToggle() {
      const seg = $('#spec-mode-toggle');
      if (!seg) return;
      seg.querySelectorAll('[data-spec-mode]').forEach((btn) => {
        const want = btn.dataset.specMode === 'spec4';
        btn.classList.toggle('active', want === specEnabled);
      });
      const card = $('#composer-card');
      if (card) card.classList.toggle('spec-active', specEnabled);
    }

    function findLane(ev) {
      if (ev.lane != null) {
        const byIdx = typeof ev.lane === 'number' ? lanes[ev.lane] : lanes.find((l) => l.id === String(ev.lane).toUpperCase());
        if (byIdx) return byIdx;
      }
      if (ev.lane_id != null) {
        const found = lanes.find((l) => l.id === String(ev.lane_id).toUpperCase());
        if (found) return found;
      }
      if (ev.branch) {
        const byBranch = lanes.find((l) => l.branch === ev.branch);
        if (byBranch) return byBranch;
      }
      if (ev.index != null && lanes[Number(ev.index)]) {
        return lanes[Number(ev.index)];
      }
      return null;
    }

    function showStrip() {
      $('#ghost-race-strip')?.classList.remove('hidden');
    }

    function hideStrip() {
      if (running && activeAbort) {
        activeAbort.abort();
      }
      $('#ghost-race-strip')?.classList.add('hidden');
    }

    function renderStrip() {
      const strip = $('#ghost-race-strip');
      if (!strip) return;
      const esc = host.escHtml;
      const escA = host.escAttr;

      const elapsed = startedAt ? ((performance.now() - startedAt) / 1000).toFixed(1) : '0.0';
      const kvText = kvHitPct != null ? ` · Shared prefix cached (${Math.round(kvHitPct)}% KV hit)` : '';
      const headPrefix = running
        ? `Speculating across 4 GPU slots${kvText} · `
        : (winnerId
          ? `Winner promoted: Ghost ${winnerId}${kvText} · `
          : (lastError ? 'Speculative run unavailable' : `Tournament complete${kvText} · `));
      const showElapsed = Boolean(running || winnerId || !lastError);

      const cardsHtml = lanes.map((lane) => {
        const isWinner = lane.status === 'winner' || lane.id === winnerId;
        const isPass = lane.status === 'pass' || isWinner;
        const isFolded = lane.status === 'folded';
        const statusClass = isWinner ? 'winner' : isPass ? 'pass' : isFolded ? 'folded' : 'testing';

        let badgeHtml = '<span class="ghost-badge testing"><span class="ghost-pulse-dot"></span>Testing</span>';
        if (isWinner) {
          badgeHtml = '<span class="ghost-badge winner">★ WIN</span>';
        } else if (isPass) {
          badgeHtml = '<span class="ghost-badge pass">✓ PASS</span>';
        } else if (isFolded) {
          badgeHtml = '<span class="ghost-badge folded">Folded</span>';
        }

        const verifyLine = isPass
          ? `✓ bwrap PASS${lane.verify_ms != null ? ` ${Math.round(lane.verify_ms)}ms` : ''}`
          : isFolded
            ? `✗ ${lane.counterexample || lane.summary || 'verification failed'}`
            : `⟳ ${lane.summary || 'running in bwrap…'}`;

        const metricsLine = `${lane.tir_hops} hop${lane.tir_hops === 1 ? '' : 's'} · ${lane.tok_s > 0 ? Math.round(lane.tok_s) + ' t/s' : '— t/s'}`;

        return `
          <button type="button" class="ghost-lane ${statusClass}" data-ghost-lane="${escA(lane.id)}" title="${escA(`Click to inspect Ghost ${lane.id} in Inspector`)}">
            <div class="ghost-lane-top">
              <span class="ghost-lane-name">Ghost ${esc(lane.id)}</span>
              ${badgeHtml}
            </div>
            <div class="ghost-lane-strat">${esc(lane.strategy)}</div>
            <div class="ghost-lane-verify">${esc(verifyLine)}</div>
            <div class="ghost-lane-meta">${esc(metricsLine)}</div>
          </button>
        `;
      }).join('');

      const winner = lanes.find((l) => l.id === winnerId) || lanes.find((l) => l.status === 'pass');
      const hasDiff = Boolean(winner && winner.diff && winner.diff.trim());

      const errHtml = lastError
        ? `<div class="ghost-honest-note">${esc(lastError)}</div>`
        : '';

      const actionsHtml = !running && !lastError ? `
        <div class="ghost-race-actions" id="ghost-race-actions">
          <span class="ghost-action-summary">
            ${winner
              ? `Ghost ${esc(winner.id)} verified in bwrap${winner.verify_ms != null ? ` (${Math.round(winner.verify_ms)}ms)` : ''}`
              : 'No branch passed deterministic verification — click any lane to inspect counterexamples.'}
          </span>
          <div class="ghost-action-btns">
            ${winner ? `<button type="button" class="btn-primary btn-xs ${hasDiff ? '' : 'btn-locked'}" id="ghost-apply-diff-btn" title="${escA(hasDiff ? 'Queue verified diff for safe application' : 'This branch returned prose without a unified patch diff')}">${hasDiff ? 'Apply Verified Diff' : '🔒 Apply Verified Diff'}</button>` : ''}
            <button type="button" class="btn-ghost btn-xs" id="ghost-compare-btn">Compare in Inspector</button>
            <button type="button" class="btn-ghost btn-xs" id="ghost-open-melange-btn">Open in Melange</button>
          </div>
        </div>
      ` : '';

      strip.innerHTML = `
        <div class="ghost-race-head">
          <div class="ghost-race-title">
            <span class="ghost-spark">⚡</span>
            <span>${esc(headPrefix)}${showElapsed ? `<span data-ghost-elapsed>${esc(elapsed)}s</span>` : ''}</span>
          </div>
          <div class="ghost-race-head-btns">
            ${running ? '<button type="button" class="btn-ghost btn-xs" id="ghost-abort-btn">Stop</button>' : ''}
            <button type="button" class="icon-btn-xs" id="ghost-close-btn" title="Dismiss Ghost Race strip" aria-label="Close">×</button>
          </div>
        </div>
        ${errHtml}
        <div class="ghost-lanes-grid">${cardsHtml}</div>
        ${actionsHtml}
      `;

      strip.querySelectorAll('[data-ghost-lane]').forEach((btn) => {
        btn.onclick = () => inspectLane(btn.dataset.ghostLane);
      });

      const closeBtn = $('#ghost-close-btn');
      if (closeBtn) closeBtn.onclick = hideStrip;

      const abortBtn = $('#ghost-abort-btn');
      if (abortBtn) abortBtn.onclick = () => activeAbort?.abort();

      const applyBtn = $('#ghost-apply-diff-btn');
      if (applyBtn && winner) {
        applyBtn.onclick = () => applyWinnerDiff(winner);
      }

      const compareBtn = $('#ghost-compare-btn');
      if (compareBtn) compareBtn.onclick = () => openCompareInSplit();

      const melBtn = $('#ghost-open-melange-btn');
      if (melBtn) {
        melBtn.onclick = () => {
          window.StudioModules.MelangeRibbon?.open(true);
        };
      }
    }

    function extractHtmlDocument(text) {
      if (!text) return '';
      const fence = text.match(/```html\s*\n([\s\S]*?)```/i);
      if (fence && fence[1] && fence[1].trim()) return fence[1].trim();
      const rawDoc = text.match(/(<!doctype\s+html[\s\S]*<\/html>|<html[\s\S]*<\/html>)/i);
      if (rawDoc && rawDoc[1]) return rawDoc[1].trim();
      return '';
    }

    function inspectLane(id) {
      const lane = lanes.find((l) => l.id === id);
      if (!lane) return;
      const htmlDoc = extractHtmlDocument(lane.content);
      host.openSplitCanvas({
        tab: 'screen',
        title: `Ghost ${lane.id} · ${lane.strategy}`,
        subtitle: `Branch ${lane.branch} · ${lane.tir_hops} step${lane.tir_hops === 1 ? '' : 's'} · ${lane.tok_s > 0 ? Math.round(lane.tok_s) + ' t/s · ' : ''}${lane.status.toUpperCase()}`,
        kind: lane.diff ? 'diff' : (htmlDoc ? 'html' : 'markdown'),
        diff: lane.diff || '',
        html: htmlDoc || '',
        markdown: lane.content || lane.reasoning || `**Status:** ${lane.status}\n\n${lane.counterexample || lane.summary}`,
        onApplyDiff: lane.diff ? () => applyWinnerDiff(lane) : null,
      });
    }

    function openCompareInSplit() {
      const winner = lanes.find((l) => l.id === winnerId) || lanes[0];
      const runner = lanes.find((l) => l.id !== winner?.id && (l.diff || l.counterexample || l.content)) || lanes[1];
      if (!winner || !runner) return;
      host.openSplitCanvas({
        tab: 'screen',
        title: `Compare Ghost ${winner.id} vs Ghost ${runner.id}`,
        subtitle: 'Verified winner alongside counterfactual branch',
        kind: 'compare',
        compareA: {
          label: `Ghost ${winner.id} (${winner.status.toUpperCase()})`,
          summary: winner.summary || winner.strategy,
          diff: winner.diff || winner.content || '(No patch output recorded)',
          passed: winner.status === 'winner' || winner.status === 'pass',
        },
        compareB: {
          label: `Ghost ${runner.id} (${runner.status.toUpperCase()})`,
          summary: runner.counterexample || runner.summary || runner.strategy,
          diff: runner.diff || runner.content || runner.counterexample || '(Folded before diff)',
          passed: runner.status === 'winner' || runner.status === 'pass',
        },
        onApplyDiff: winner.diff ? () => applyWinnerDiff(winner) : null,
      });
    }

    async function applyWinnerDiff(winner) {
      if (!winner.diff || !winner.diff.trim()) {
        host.showToast('This winning branch produced prose only — there is no unified patch diff to apply.', 'warn');
        return;
      }
      try {
        const activeScope = host.getActiveScope?.();
        const scopeName = typeof activeScope === 'string' ? activeScope : (activeScope?.name || 'code');
        const verifiedPass = winner?.verified_pass != null
          ? Boolean(winner.verified_pass)
          : Boolean(winner?.passed ?? (winner?.status !== 'folded'));
        const res = await host.apiFetch('/api/speculate/apply', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({
            session_id: host.getSessionId(),
            branch: winner.branch,
            lane: winner.id,
            diff: winner.diff,
            verified_pass: verifiedPass,
            scope: scopeName,
          }),
        });
        const d = await res.json().catch(() => ({}));
        if (!res.ok || d.ok === false) {
          const reason = d.locked_reason || d.error || d.message
            || (res.status === 404
              ? 'Backend /api/speculate/apply is not available on this gateway yet. Inspect the diff in Inspector or approve via Approvals.'
              : `Backend did not auto-apply (HTTP ${res.status}). Inspect the diff in Inspector or approve via Approvals.`);
          host.showToast(reason, 'warn');
        } else {
          host.showToast(d.message || `Verified diff from Ghost ${winner.id} applied safely with backup.`, 'ok');
          host.pollStatus();
        }
      } catch {
        host.showToast('Could not reach /api/speculate/apply — inspect the verified diff in Inspector.', 'warn');
      }
    }

    function applyLaneRecord(target, raw) {
      if (!target || !raw) return;
      if (raw.branch) target.branch = raw.branch;
      if (raw.label && !raw.strategy && !raw.note) target.strategy = raw.label;
      if (raw.strategy || raw.note) target.strategy = raw.strategy || raw.note;
      if (raw.temperature != null) target.temperature = Number(raw.temperature);
      if (raw.tir_hops != null) target.tir_hops = Number(raw.tir_hops);
      if (raw.tok_s != null || raw.decode_tok_s != null) {
        target.tok_s = Number(raw.tok_s ?? raw.decode_tok_s);
      }
      if (raw.verify_ms != null || raw.latency_ms != null || raw.elapsed_ms != null) {
        target.verify_ms = Number(raw.verify_ms ?? raw.latency_ms ?? raw.elapsed_ms);
      }
      if (raw.summary || raw.reason || raw.delta_preview) {
        target.summary = raw.summary || raw.reason || raw.delta_preview;
      }
      if (raw.counterexample || raw.error) target.counterexample = raw.counterexample || raw.error;
      if (raw.diff || raw.unified_diff || raw.diff_preview) {
        target.diff = raw.diff || raw.unified_diff || raw.diff_preview;
      }
      if (raw.content != null && raw.content !== '') target.content = raw.content;
      if (raw.reasoning != null && raw.reasoning !== '') target.reasoning = raw.reasoning;

      const st = String(raw.status || '').toLowerCase();
      if (st === 'winner') target.status = 'winner';
      else if (st === 'passed' || st === 'pass' || st === 'ok' || st === 'done') {
        if (target.status !== 'winner') target.status = 'pass';
      } else if (st === 'folded' || st === 'fail' || st === 'failed' || st === 'error') {
        target.status = 'folded';
        if (!target.counterexample) target.counterexample = raw.reason || raw.summary || 'branch failed';
      } else if (st === 'running' || st === 'testing' || st === 'decoding') {
        target.status = 'testing';
      }
      if (raw.verified === true || raw.verified_pass === true) {
        if (target.status !== 'winner') target.status = 'pass';
      } else if (raw.verified === false && target.status === 'testing') {
        target.status = 'folded';
      }
    }

    function handleEvent(ev) {
      const kind = ev.event || ev.type || '';
      if (ev.kv_hit_pct != null) kvHitPct = Number(ev.kv_hit_pct);
      const lane = findLane(ev);

      if (kind === 'lane_start' || kind === 'branch_start') {
        if (lane) {
          applyLaneRecord(lane, ev);
          lane.status = 'testing';
          lane.summary = ev.summary || 'Decoding on Basalt slot…';
        }
      } else if (kind === 'lane_update') {
        if (lane) {
          applyLaneRecord(lane, ev);
        }
      } else if (kind === 'lane_hop' || kind === 'lane_progress' || kind === 'lane_delta') {
        if (lane) {
          if (ev.tir_hops != null) lane.tir_hops = Number(ev.tir_hops);
          else if (kind === 'lane_hop') lane.tir_hops += 1;
          if (ev.tok_s != null || ev.decode_tok_s != null) lane.tok_s = Number(ev.tok_s ?? ev.decode_tok_s);
          if (ev.summary || ev.tool) lane.summary = ev.summary || `TIR: ${ev.tool}`;
          if (ev.text) lane.content += ev.text;
          if (ev.reasoning) lane.reasoning += ev.reasoning;
        }
      } else if (kind === 'lane_verify' || kind === 'lane_testing') {
        if (lane) {
          lane.status = ev.passed === true ? 'pass' : (ev.passed === false ? 'folded' : 'testing');
          applyLaneRecord(lane, ev);
        }
      } else if (kind === 'lane_folded' || kind === 'lane_fail') {
        if (lane) {
          lane.status = 'folded';
          lane.counterexample = ev.counterexample || ev.reason || ev.error || ev.summary || 'test failed';
          applyLaneRecord(lane, ev);
        }
      } else if (kind === 'lane_pass' || kind === 'lane_winner') {
        if (lane) {
          applyLaneRecord(lane, ev);
          lane.status = kind === 'lane_winner' ? 'winner' : 'pass';
          if (kind === 'lane_winner') winnerId = lane.id;
        }
      } else if (kind === 'done' || kind === 'speculate_done') {
        if (ev.session_id) host.setSessionId(ev.session_id);
        if (Array.isArray(ev.lanes)) {
          ev.lanes.forEach((raw, idx) => {
            const target = findLane(raw) || lanes[idx];
            applyLaneRecord(target, raw);
          });
        }
        if (ev.winner_lane != null && lanes[Number(ev.winner_lane)]) {
          const w = lanes[Number(ev.winner_lane)];
          if (ev.winner && typeof ev.winner === 'object') applyLaneRecord(w, ev.winner);
          w.status = 'winner';
          winnerId = w.id;
        } else if (ev.winner && typeof ev.winner === 'object') {
          const w = findLane(ev.winner) || lanes[0];
          if (w) {
            applyLaneRecord(w, ev.winner);
            w.status = 'winner';
            winnerId = w.id;
          }
        } else if (ev.winner && !winnerId) {
          const w = lanes.find((l) => l.id === String(ev.winner).toUpperCase() || l.branch === ev.winner);
          if (w) {
            w.status = 'winner';
            winnerId = w.id;
          }
        }
      } else if (kind === 'error') {
        lastError = ev.message || 'Speculative run returned an error.';
      }

      renderStrip();
    }

    async function run(promptText) {
      lastPrompt = promptText;
      resetLanes();
      running = true;
      startedAt = performance.now();
      activeAbort = new AbortController();
      showStrip();
      renderStrip();

      clearInterval(timerHandle);
      timerHandle = setInterval(() => {
        if (!running || document.hidden) return;
        const el = document.querySelector('#ghost-race-strip [data-ghost-elapsed]');
        if (el) {
          const elapsedNow = startedAt ? ((performance.now() - startedAt) / 1000).toFixed(1) : '0.0';
          el.textContent = `${elapsedNow}s`;
        }
      }, 250);

      host.addMessage('user', promptText);

      try {
        const res = await host.apiFetch('/api/speculate', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({
            session_id: host.getSessionId(),
            message: promptText,
            model: host.getModel(),
            thinking_level: host.getThinkingLevel(),
            scope: host.getActiveScope()?.name || 'code',
            k: 4,
          }),
          signal: activeAbort.signal,
        });

        if (!res.ok) {
          throw new Error(
            res.status === 404 || res.status === 501
              ? 'Speculative K=4 endpoint (/api/speculate) is not active on this gateway yet. Switch to Single mode or upgrade the gateway.'
              : `Speculate request failed (HTTP ${res.status}).`
          );
        }

        const ctype = (res.headers.get('content-type') || '').toLowerCase();
        if (ctype.includes('application/json')) {
          const data = await res.json();
          handleEvent({ event: 'done', ...data });
        } else if (res.body) {
          const reader = res.body.getReader();
          const dec = new TextDecoder();
          let buf = '';
          const parseFrame = (frame) => {
            const lines = frame.split('\n');
            const evLine = lines.find((l) => l.startsWith('event:'));
            const dataLines = lines.filter((l) => l.startsWith('data:')).map((l) => l.slice(5).trim());
            if (!dataLines.length) return;
            let ev;
            try { ev = JSON.parse(dataLines.join('\n')); } catch { return; }
            if (evLine && !ev.event && !ev.type) {
              ev.event = evLine.slice(6).trim();
            }
            handleEvent(ev);
          };
          while (true) {
            const { done, value } = await reader.read();
            if (done) {
              buf += dec.decode();
              break;
            }
            buf += dec.decode(value, { stream: true }).replace(/\r\n/g, '\n');
            let start = 0;
            let idx;
            while ((idx = buf.indexOf('\n\n', start)) !== -1) {
              parseFrame(buf.slice(start, idx));
              start = idx + 2;
            }
            if (start > 0) buf = buf.slice(start);
          }
          if (buf.trim()) parseFrame(buf);
        }

        // Stream winner summary into the main conversation cleanly
        const winner = lanes.find((l) => l.id === winnerId) || lanes.find((l) => l.status === 'pass');
        if (winner) {
          const parts = [];
          if (winner.content && winner.content.trim()) {
            parts.push(winner.content.trim());
          } else {
            parts.push(`**Ghost ${winner.id} won the speculative tournament** (${winner.strategy}${winner.verify_ms != null ? `, bwrap PASS in ${Math.round(winner.verify_ms)}ms` : ''}).`);
          }
          if (winner.diff && winner.diff.trim() && !parts[0].includes('```diff')) {
            parts.push('```diff\n' + winner.diff.trim() + '\n```');
          }
          host.addMessage('assistant', parts.join('\n\n'));
        } else if (!lastError) {
          const foldedNotes = lanes
            .filter((l) => l.counterexample)
            .map((l) => `- **Ghost ${l.id}:** ${l.counterexample}`)
            .join('\n');
          host.addMessage(
            'assistant',
            `All 4 speculative branches folded during verification.\n\n${foldedNotes || 'Click any lane in the Ghost Race strip to inspect its trace.'}`
          );
        }
      } catch (err) {
        if (err.name !== 'AbortError') {
          lastError = err.message || 'Could not connect to /api/speculate.';
          lanes.forEach((l) => {
            if (l.status === 'testing') {
              l.status = 'folded';
              l.counterexample = 'backend unavailable';
            }
          });
          host.addMessage('assistant', `> **Spec ×4 unavailable:** ${lastError}`);
        }
      } finally {
        running = false;
        activeAbort = null;
        clearInterval(timerHandle);
        timerHandle = null;
        renderStrip();
        host.refreshSessions();
        host.pollStatus();
      }
    }

    function init(studioHost) {
      host = studioHost;
      specEnabled = localStorage.getItem('modesty_spec_mode') === '1';

      const seg = $('#spec-mode-toggle');
      if (seg) {
        seg.querySelectorAll('[data-spec-mode]').forEach((btn) => {
          btn.addEventListener('click', () => {
            setEnabled(btn.dataset.specMode === 'spec4');
          });
        });
      }

      renderToggle();
    }

    return {
      init,
      isEnabled,
      isRunning,
      setEnabled,
      toggle,
      run,
      hideStrip,
      abort: () => activeAbort?.abort(),
    };
  }

  window.StudioModules.GhostRace = createGhostRace();
})();
