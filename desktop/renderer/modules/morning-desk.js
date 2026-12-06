/* ==========================================================================
   Sovereign Studio — Morning Desk & Co-Evolution 3-Lane Triage (Pillars 1 & 4)
   Zero-build classic script module (file:// & http:// compatible)
   ========================================================================== */
(function () {
  'use strict';

  window.StudioModules = window.StudioModules || {};

  function createMorningDesk() {
    let host = null;
    let deskData = null;
    let journalOpen = false;
    let loaded = false;

    const $ = (sel) => document.querySelector(sel);

    function gateTone(val, threshold, unit) {
      if (val == null || val === '') return 'neutral';
      const n = Number(val);
      if (Number.isNaN(n)) {
        const s = String(val).toLowerCase();
        if (s.includes('pass') || s.includes('ok')) return 'pass';
        if (s.includes('fail') || s.includes('regress')) return 'fail';
        return 'neutral';
      }
      if (threshold == null) return 'pass';
      if (n >= threshold) return 'pass';
      if (n >= threshold * 0.94) return 'warn';
      return 'fail';
    }

    function toFiniteNum(v) {
      if (v == null || v === '') return null;
      const n = Number(v);
      return Number.isFinite(n) ? n : null;
    }

    function renderSparkline(points) {
      const arr = Array.isArray(points)
        ? points.map(Number).filter((v) => Number.isFinite(v))
        : [];
      if (arr.length < 2) {
        return '<div class="drafter-spark-empty">No recent drafter trend samples yet.</div>';
      }
      const w = 220;
      const h = 44;
      const min = Math.min(...arr);
      const max = Math.max(...arr);
      const span = max - min || 1;
      const coords = arr.map((v, i) => {
        const x = (i / (arr.length - 1)) * (w - 8) + 4;
        const y = h - 6 - ((v - min) / span) * (h - 12);
        return `${x.toFixed(1)},${y.toFixed(1)}`;
      }).join(' ');
      return `
        <svg class="drafter-spark" viewBox="0 0 ${w} ${h}" width="100%" height="${h}" aria-hidden="true">
          <polyline fill="none" stroke="var(--accent)" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" points="${coords}" />
        </svg>
      `;
    }

    function updateNavBadge() {
      const badge = $('#morning-nav-badge');
      if (!badge) return;
      if (!deskData) {
        badge.classList.add('hidden');
        return;
      }
      const staged = deskData.latest_brief?.staged_pack ? 1 : 0;
      const proposals = (deskData.harness_proposals || []).filter((p) => p.status !== 'applied').length;
      const total = staged + proposals;
      badge.textContent = String(total);
      badge.classList.toggle('hidden', total === 0);
    }

    function cleanBriefSummary(raw) {
      return String(raw || '')
        .replace(/^\s*[-*•]\s+/, '')
        .replace(/\*\*(.+?)\*\*/g, '$1')
        .replace(/__(.+?)__/g, '$1')
        .replace(/`([^`]+)`/g, '$1')
        .replace(/\s+/g, ' ')
        .trim();
    }

    function renderHomeBanner() {
      const banner = $('#morning-brief-banner');
      if (!banner) return;
      const brief = deskData?.latest_brief;
      if (!brief || (!brief.staged_pack && !brief.summary && !brief.consolidated_at)) {
        banner.classList.add('hidden');
        banner.innerHTML = '';
        return;
      }

      const briefId = String(brief.id || brief.date || brief.consolidated_at || brief.summary || '').slice(0, 64);
      if (briefId && localStorage.getItem('modesty_dismissed_brief') === briefId) {
        banner.classList.add('hidden');
        return;
      }

      const esc = host.escHtml;
      const hasPack = Boolean(brief.staged_pack);
      const title = hasPack ? 'Morning Briefing · Update Ready' : 'Morning Briefing';
      const rawSummary = brief.summary || 'Overnight review completed.';
      const cleanSummary = cleanBriefSummary(rawSummary);

      banner.innerHTML = `
        <div class="morning-banner-inner">
          <div class="morning-banner-ico">${hasPack ? '✦' : '☀'}</div>
          <div class="morning-banner-copy">
            <div class="morning-banner-title">${esc(title)}</div>
            <div class="morning-banner-sub">${esc(cleanSummary)}</div>
          </div>
          <div class="morning-banner-actions">
            <button type="button" class="${hasPack ? 'btn-primary' : 'btn-ghost'} btn-xs" id="morning-banner-open">Open Briefing</button>
            <button type="button" class="icon-btn-xs" id="morning-banner-dismiss" title="Dismiss banner" aria-label="Dismiss">×</button>
          </div>
        </div>
      `;
      banner.classList.remove('hidden');

      $('#morning-banner-open').onclick = () => host.switchView('rsi');
      $('#morning-banner-dismiss').onclick = () => {
        if (briefId) localStorage.setItem('modesty_dismissed_brief', briefId);
        banner.classList.add('hidden');
      };
    }

    function renderHero() {
      const el = $('#morning-hero');
      if (!el) return;
      const esc = host.escHtml;

      const brief = deskData?.latest_brief || null;
      const staged = brief?.staged_pack || deskData?.staged_pack || null;
      const gates = Object.assign(
        {},
        deskData?.gates || {},
        brief?.gates || {},
        staged?.gates || {}
      );
      const journal = deskData?.dream_journal || brief?.journal || '';

      const tirVal = gates.tir_v41 ?? gates.tir_pass ?? gates.tir
        ?? staged?.tir_v41 ?? staged?.tir_pass ?? staged?.tir ?? null;
      const bfclVal = gates.bfcl_600 ?? gates.bfcl
        ?? staged?.bfcl_600 ?? staged?.bfcl ?? null;
      const blindVal = gates.blind192 ?? gates.blind
        ?? staged?.blind192 ?? staged?.blind ?? null;
      const draftVal = gates.draft_tok_s ?? gates.decode_tok_s
        ?? staged?.draft_tok_s ?? staged?.decode_tok_s
        ?? deskData?.drafter?.decode_tok_s ?? null;

      const fmtGatePct = (raw) => {
        const n = toFiniteNum(raw);
        if (n != null) return `${n.toFixed(1)}%`;
        return (typeof raw === 'string' && raw.trim()) ? raw.trim() : '—';
      };
      const fmtGateInt = (raw) => {
        const n = toFiniteNum(raw);
        if (n != null) return `${Math.round(n)}`;
        return (typeof raw === 'string' && raw.trim()) ? raw.trim() : '—';
      };

      const gateCards = [
        {
          name: 'TIR-v4.1',
          val: fmtGatePct(tirVal),
          sub: 'Target ≥ baseline',
          tone: gateTone(tirVal, 95),
        },
        {
          name: 'BFCL-600',
          val: fmtGatePct(bfclVal),
          sub: 'Gate ≥ 92%',
          tone: gateTone(bfclVal, 92),
        },
        {
          name: 'Blind192',
          val: fmtGatePct(blindVal),
          sub: 'Gate ≥ 94% · 0% rep',
          tone: gateTone(blindVal, 94),
        },
        {
          name: 'Draft tok/s',
          val: fmtGateInt(draftVal),
          sub: 'Basalt local decode',
          tone: gateTone(draftVal, 450),
        },
      ];

      const summaryText = brief?.summary
        ? cleanBriefSummary(brief.summary)
        : (deskData
          ? 'No overnight update is staged yet. Complete more sessions to generate a briefing.'
          : 'Connecting to briefing service…');

      const promoteLocked = !staged;
      const promoteReason = 'No passing update package is currently staged for live promotion.';

      el.innerHTML = `
        <div class="morning-hero-card">
          <div class="card-head">
            <div>
              <div class="morning-eyebrow">Morning Briefing ${brief?.date ? `· ${esc(brief.date)}` : ''}</div>
              <h3>${staged ? `Staged Update: ${esc(staged.name || staged.id || 'pack')}` : 'Overnight Summary'}</h3>
              <div class="card-sub">${esc(summaryText)}</div>
            </div>
            <span class="state-pill ${staged ? 'live' : ''}">${staged ? 'Ready to Apply' : 'Resting'}</span>
          </div>

          <div class="gate-strip">
            ${gateCards.map((g) => `
              <div class="gate-card tone-${g.tone}">
                <div class="gate-top">
                  <span class="gate-light"></span>
                  <span class="gate-name">${esc(g.name)}</span>
                </div>
                <div class="gate-val">${esc(g.val)}</div>
                <div class="gate-sub">${esc(g.sub)}</div>
              </div>
            `).join('')}
          </div>

          <div class="card-actions">
            <button type="button" class="btn-primary ${promoteLocked ? 'btn-locked' : ''}" id="morning-promote-btn" title="${host.escAttr(promoteLocked ? promoteReason : 'Promote staged update to live with instant rollback')}">
              ${promoteLocked ? '🔒 Promote Update' : 'Promote Update'}
            </button>
            <button type="button" class="btn-ghost" id="morning-journal-btn">
              ${journalOpen ? 'Hide Journal' : 'Read Journal'}
            </button>
            <span class="inline-msg" id="morning-hero-msg"></span>
          </div>

          <div class="dream-journal-drawer ${journalOpen ? '' : 'hidden'}" id="dream-journal-drawer">
            ${journal
              ? `<div class="md">${host.renderMarkdown(journal, false)}</div>`
              : '<div class="muted">No entries in ~/.modesty/dream-journal.md yet.</div>'}
          </div>
        </div>
      `;

      $('#morning-promote-btn').onclick = () => {
        if (promoteLocked) {
          host.showToast(promoteReason, 'info');
          return;
        }
        promotePack(staged);
      };

      $('#morning-journal-btn').onclick = () => {
        journalOpen = !journalOpen;
        renderHero();
      };
    }

    async function promotePack(staged) {
      const msg = $('#morning-hero-msg');
      const btn = $('#morning-promote-btn');
      if (btn) btn.disabled = true;
      if (msg) msg.textContent = 'Requesting candidate promotion…';
      try {
        const res = await host.apiFetch('/api/morning-desk/promote', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ pack: staged.id || staged.name || staged.path }),
        });
        const d = await res.json().catch(() => ({}));
        if (!res.ok || d.ok === false) {
          const reason = d.locked_reason || d.error || d.message || `HTTP ${res.status}`;
          if (msg) msg.textContent = reason;
          host.showToast(reason, 'warn');
          if (btn) btn.disabled = false;
          return;
        }
        if (msg) msg.textContent = d.message || 'Candidate pack promoted cleanly.';
        host.showToast(d.message || 'Staged pack promotion submitted.', 'ok');
        loadMorningDesk();
      } catch (err) {
        const reason = `Could not promote pack: ${err.message}`;
        if (msg) msg.textContent = reason;
        host.showToast(reason, 'warn');
        if (btn) btn.disabled = false;
      }
    }

    function renderTriageBoard() {
      const el = $('#morning-triage');
      if (!el) return;
      const esc = host.escHtml;

      const proposals = deskData?.harness_proposals || [];
      const queue = deskData?.model_queue || [];
      const drafter = deskData?.drafter || {};

      // Lane 1: Harness & TIR Fixes
      const lane1Html = proposals.length
        ? proposals.map((p, idx) => {
            const pid = p.id || `prop_${idx}`;
            return `
              <div class="triage-item">
                <div class="triage-item-top">
                  <strong>${esc(p.title || p.cluster || 'TIR / Harness Fix')}</strong>
                  <span class="triage-chip ok">${esc(p.tests || p.status || 'Shadow verified')}</span>
                </div>
                <div class="triage-item-sub">${esc(p.summary || p.description || '')}</div>
                <div class="triage-item-actions">
                  <button type="button" class="btn-ghost btn-xs" data-inspect-patch="${host.escAttr(pid)}">Inspect Patch</button>
                </div>
              </div>
            `;
          }).join('')
        : '<div class="triage-empty">No tool or workflow fixes queued.</div>';

      // Lane 2: Model Learning Queue
      const lane2Html = queue.length
        ? queue.map((item, idx) => {
            const qid = String(item.id || `q_${idx}`);
            const included = item.included !== false;
            return `
              <div class="triage-item ${included ? '' : 'excluded'}">
                <div class="triage-item-top">
                  <strong>${esc(item.title || item.domain || `Pair #${idx + 1}`)}</strong>
                  <span class="triage-chip">${esc(item.source || 'Counterfactual')}</span>
                </div>
                <div class="triage-item-sub">${esc(item.summary || item.prompt_preview || 'Anonymized (Original Failed, Verified Ghost) pair')}</div>
                <div class="triage-item-actions">
                  <button type="button" class="btn-xs ${included ? 'btn-primary' : 'btn-ghost'}" data-toggle-queue="${host.escAttr(qid)}" data-next-inc="${included ? '0' : '1'}">
                    ${included ? '✓ Included' : 'Excluded · Include'}
                  </button>
                </div>
              </div>
            `;
          }).join('')
        : '<div class="triage-empty">No learning pairs staged for tonight yet.</div>';

      // Lane 3: Drafter & Speed
      const avgDl = toFiniteNum(drafter.avg_dl ?? drafter.dl);
      const hitRate = toFiniteNum(drafter.bng_hit_pct ?? drafter.hit_rate_pct);
      const freshness = drafter.bng_freshness || drafter.updated_at || 'Not refreshed recently';
      const sparkPoints = drafter.history || drafter.dl_history || null;

      el.innerHTML = `
        <div class="triage-grid">
          <div class="triage-lane">
            <div class="triage-lane-head">
              <div>
                <h4>1. Tool &amp; Workflow Fixes</h4>
                <div class="triage-lane-sub">Automated fixes · verified before apply</div>
              </div>
              <span class="triage-count">${proposals.length}</span>
            </div>
            <div class="triage-list">${lane1Html}</div>
          </div>

          <div class="triage-lane">
            <div class="triage-lane-head">
              <div>
                <h4>2. Learning Queue</h4>
                <div class="triage-lane-sub">Curated improvement examples</div>
              </div>
              <span class="triage-count">${queue.length}</span>
            </div>
            <div class="triage-list">${lane2Html}</div>
          </div>

          <div class="triage-lane">
            <div class="triage-lane-head">
              <div>
                <h4>3. Draft Speed</h4>
                <div class="triage-lane-sub">Local prediction cache &amp; acceptance</div>
              </div>
              <span class="triage-chip">${avgDl != null ? `dl ${Number(avgDl).toFixed(2)}` : 'Idle'}</span>
            </div>
            <div class="drafter-metrics">
              <div class="drafter-kv"><span>Avg accepted draft (dl)</span><strong>${avgDl != null ? Number(avgDl).toFixed(2) : '—'}</strong></div>
              <div class="drafter-kv"><span>Cache hit rate</span><strong>${hitRate != null ? `${Number(hitRate).toFixed(1)}%` : '—'}</strong></div>
              <div class="drafter-kv"><span>Cache freshness</span><span>${esc(freshness)}</span></div>
            </div>
            ${renderSparkline(sparkPoints)}
            <div class="triage-item-actions">
              <button type="button" class="btn-primary btn-xs" id="morning-refresh-bng">Refresh Cache Now</button>
              <span class="inline-msg" id="morning-bng-msg"></span>
            </div>
          </div>
        </div>
      `;

      el.querySelectorAll('[data-inspect-patch]').forEach((btn) => {
        btn.onclick = () => {
          const pid = btn.dataset.inspectPatch;
          const prop = proposals.find((p, i) => String(p.id || `prop_${i}`) === pid);
          if (!prop) return;
          host.switchView('chat');
          host.openSplitCanvas({
            tab: 'screen',
            title: `Harness Proposal · ${prop.title || prop.cluster || pid}`,
            subtitle: prop.tests || 'Shadow-verified proposal (requires human approval)',
            kind: prop.diff || prop.patch ? 'diff' : 'markdown',
            diff: prop.diff || prop.patch || '',
            markdown: prop.summary || prop.description || 'No patch diff attached to this proposal.',
          });
        };
      });

      el.querySelectorAll('[data-toggle-queue]').forEach((btn) => {
        btn.onclick = () => toggleQueueItem(btn.dataset.toggleQueue, btn.dataset.nextInc === '1', btn);
      });

      const bngBtn = $('#morning-refresh-bng');
      if (bngBtn) bngBtn.onclick = refreshBngNow;
    }

    async function toggleQueueItem(id, nextIncluded, btnEl) {
      if (btnEl) btnEl.disabled = true;
      try {
        let res = await host.apiFetch('/api/morning-desk/queue/toggle', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ id, included: nextIncluded }),
        });
        if (res.status === 404) {
          res = await host.apiFetch(`/api/morning-desk/queue/${encodeURIComponent(id)}/toggle`, {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ included: nextIncluded }),
          });
        }
        const d = await res.json().catch(() => ({}));
        if (!res.ok || d.ok === false) {
          throw new Error(d.locked_reason || d.error || `HTTP ${res.status}`);
        }
        const item = (deskData?.model_queue || []).find((x, i) => String(x.id || `q_${i}`) === id);
        if (item) item.included = nextIncluded;
        renderTriageBoard();
        host.showToast(
          nextIncluded ? 'Pair included in tonight’s sleep queue.' : 'Pair excluded from tonight’s sleep queue.',
          'info'
        );
      } catch (err) {
        if (btnEl) btnEl.disabled = false;
        host.showToast(`Could not toggle queue item (${err.message}).`, 'warn');
      }
    }

    async function refreshBngNow() {
      const btn = $('#morning-refresh-bng');
      const msg = $('#morning-bng-msg');
      if (btn) btn.disabled = true;
      if (msg) msg.textContent = 'Refreshing .bng corpus…';
      try {
        const res = await host.apiFetch('/api/morning-desk/refresh-bng', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({}),
        });
        const d = await res.json().catch(() => ({}));
        if (!res.ok || d.ok === false) {
          const reason = d.locked_reason || d.error || d.message || `HTTP ${res.status}`;
          if (msg) msg.textContent = reason;
          host.showToast(reason, 'warn');
          return;
        }
        if (msg) msg.textContent = d.message || 'Refreshed .bng corpus!';
        host.showToast(d.message || 'Corpus n-gram (.bng) refresh triggered.', 'ok');
        loadMorningDesk();
      } catch (err) {
        const reason = `Refresh unavailable: ${err.message}`;
        if (msg) msg.textContent = reason;
        host.showToast(reason, 'warn');
      } finally {
        if (btn) btn.disabled = false;
      }
    }

    function normalizeDeskData(raw) {
      if (!raw || typeof raw !== 'object') {
        return { latest_brief: null, harness_proposals: [], model_queue: [], drafter: {} };
      }
      const triage = raw.triage || {};
      const rawProposals = raw.harness_proposals || triage.harness_proposals || raw.proposals || [];
      const harness_proposals = rawProposals.map((p) => ({
        ...p,
        summary: p.summary || p.description || p.raw?.root_cause || '',
        tests: p.tests || (p.raw?.signal_count ? `${p.raw.signal_count}× signal` : (p.status || 'pending')),
      }));

      const rawQueue = raw.model_queue || triage.model_queue || raw.frontier_queue || [];
      const model_queue = rawQueue.map((q) => ({
        ...q,
        source: q.source || (Array.isArray(q.tags) && q.tags[0]) || q.raw?.signal || 'Frontier',
        summary: q.summary || q.prompt_preview || q.raw?.prompt_preview || 'Anonymized frontier trajectory',
      }));

      const dq = raw.drafter || triage.drafter || raw.drafter_queue || {};
      const rawHitPct = toFiniteNum(dq.bng_hit_pct ?? dq.hit_rate_pct);
      const drafter = {
        ...dq,
        decode_tok_s: dq.decode_tok_s ?? dq.avg_tok_s ?? dq.median_tok_s ?? null,
        avg_dl: dq.avg_dl ?? dq.dl ?? null,
        bng_hit_pct: rawHitPct != null ? Math.max(0, Math.min(100, rawHitPct)) : null,
        bng_freshness: dq.bng_freshness || (dq.needs_bng_refresh ? 'Refresh recommended' : (dq.updated_at ? 'Fresh' : 'Not refreshed recently')),
        reason: dq.reason || '',
      };

      let latest_brief = raw.latest_brief || null;
      const sp = raw.staged_pack || latest_brief?.staged_pack || null;
      const mergedGates = Object.assign(
        {},
        raw.gates || {},
        latest_brief?.gates || {},
        sp?.gates || {},
        sp ? {
          ...(sp.bfcl_600 != null ? { bfcl_600: sp.bfcl_600 } : {}),
          ...(sp.blind192 != null ? { blind192: sp.blind192 } : {}),
          ...(sp.tir_pass != null ? { tir_pass: sp.tir_pass } : {}),
          ...(sp.tir_v41 != null ? { tir_v41: sp.tir_v41 } : {}),
          ...(sp.draft_tok_s != null ? { draft_tok_s: sp.draft_tok_s } : {}),
        } : {}
      );
      if (!latest_brief && (sp || (Array.isArray(raw.dream_entries) && raw.dream_entries.length))) {
        const firstEntry = Array.isArray(raw.dream_entries) ? String(raw.dream_entries[0] || '') : '';
        const lines = firstEntry.split('\n').map((l) => l.trim()).filter(Boolean);
        const header = lines[0] ? lines[0].replace(/^#+\s*/, '') : 'Latest Dream Consolidation';
        const bodyLine = lines[1] || 'Overnight dream consolidation logged.';
        latest_brief = {
          id: header,
          date: header.replace(/^Dream\s+/i, ''),
          summary: sp?.summary || bodyLine,
          staged_pack: sp || null,
          gates: mergedGates,
        };
      } else if (latest_brief) {
        latest_brief = {
          ...latest_brief,
          staged_pack: sp || null,
          gates: mergedGates,
        };
      }

      return {
        ...raw,
        latest_brief,
        harness_proposals,
        model_queue,
        drafter,
      };
    }

    async function loadMorningDesk() {
      try {
        const res = await host.apiFetch('/api/morning-desk');
        if (res.ok) {
          deskData = normalizeDeskData(await res.json());
          loaded = true;
        } else if (!loaded) {
          deskData = normalizeDeskData(null);
        }
      } catch {
        if (!loaded) {
          deskData = normalizeDeskData(null);
        }
      }
      updateNavBadge();
      renderHomeBanner();
      renderHero();
      renderTriageBoard();
    }

    function init(studioHost) {
      host = studioHost;
      renderHero();
      renderTriageBoard();
      loadMorningDesk();
    }

    return {
      init,
      load: loadMorningDesk,
      refreshBngNow,
    };
  }

  window.StudioModules.MorningDesk = createMorningDesk();
})();
