/* Modesty Nocturne Upgrades:
 * - 30+ / Slash Commands live autocomplete + Custom Command modal
 * - Artifact Library (HTML/SVG live runner, Code, Saved Replies, file export)
 * - 42-prompt diverse empty-state starter cards with Shuffle
 * - 1-click Inference Router key setup (Nous API, OpenRouter, Google Gemini)
 */
(function () {
  'use strict';

  const CUSTOM_CMD_KEY = 'modesty_custom_slash_commands_v1';
  const SAVED_ART_KEY = 'modesty_saved_artifacts_v1';

  const BUILTIN_COMMANDS = [
    // Model & System
    { trigger: 'model', title: 'Switch Model & Favorites (Ctrl+M)', cat: 'System', summary: 'Open searchable model picker, or type /model <name> [effort]', special: 'models' },
    { trigger: 'effort', title: 'Set Thinking Effort', cat: 'System', summary: 'Switch reasoning effort: /effort off|low|medium|high|max', template: '/effort ' },
    { trigger: 'library', title: 'Open Artifact Library', cat: 'System', summary: 'Browse HTML apps, SVGs, and code blocks', special: 'artifacts' },
    // Create & Visuals
    { trigger: 'html', title: 'Interactive HTML App', cat: 'Create', summary: 'Self-contained HTML/CSS/JS app rendered inline', template: 'Build a clean, self-contained interactive HTML/CSS/JS mini-app in a single ```html code block (dark theme, zero external CDN dependencies) for: ' },
    { trigger: 'svg', title: 'SVG Diagram / Visual', cat: 'Create', summary: 'Crisp inline SVG diagram, architecture chart, or graphic', template: 'Create a crisp, clean vector graphic in a single ```svg code block with clear labels and generous padding for: ' },
    { trigger: 'dashboard', title: 'Interactive Dashboard', cat: 'Create', summary: 'Live interactive tracker, calculator, or visualizer', template: 'Build a sleek, interactive HTML dashboard with live controls and calculations inside a single ```html code block for: ' },
    { trigger: 'mockup', title: 'UI Prototype Mockup', cat: 'Create', summary: 'Clickable mobile or web UI prototype inline', template: 'Design a clickable, high-craft UI prototype rendered in a single ```html code block with realistic sample data for: ' },
    { trigger: 'chart', title: 'Visual Chart', cat: 'Create', summary: 'Turn data or ideas into an interactive chart', template: 'Visualize this data as a clean, interactive chart in a single ```html or ```svg code block: ' },
    { trigger: 'flashcards', title: 'Interactive Study Deck', cat: 'Create', summary: 'Flippable flashcards to master any topic', template: 'Build an interactive flippable flashcard study deck in a single ```html code block covering: ' },
    // Plan & Goals
    { trigger: 'plan', title: 'Bullet-Point Action Plan', cat: 'Plan', summary: 'Break a goal into concrete sequential steps', template: 'Turn this into a crisp, realistic step-by-step bullet plan with concrete milestones and immediate first action: ' },
    { trigger: 'today', title: "Today's Focus & Schedule", cat: 'Plan', summary: 'Prioritize top 3 outcomes and time-block today', template: "Help me organize today into a Top 3 priority list and a realistic time-blocked plan. Here's what's on my plate: " },
    { trigger: 'brief', title: 'Executive Briefing', cat: 'Plan', summary: 'What matters, what is blocked, and recommended next moves', template: 'Give me a crisp executive briefing covering what matters most right now, anything stuck or risky, and recommended next moves regarding: ' },
    { trigger: 'checklist', title: 'Pre-Flight Checklist', cat: 'Plan', summary: 'Thorough markdown checkbox list', template: 'Create a thorough markdown `- [ ]` pre-flight checklist with nothing important missed for: ' },
    { trigger: 'decide', title: 'Decision Matrix', cat: 'Plan', summary: 'Compare options in a table with trade-offs and clear call', template: 'Help me make a clean decision. Compare the options in a concise markdown table with trade-offs, hidden risks, and your clear recommendation for: ' },
    // Analyze & Research
    { trigger: 'tldr', title: '3-Bullet TL;DR', cat: 'Analyze', summary: '3 sharp bullets + 1 bottom-line takeaway', template: 'Give me a razor-sharp TL;DR in 3 bullets plus 1 bottom-line takeaway for: ' },
    { trigger: 'eli5', title: 'Explain Simply', cat: 'Analyze', summary: 'Plain-English explanation with a real-world analogy', template: 'Explain this simply from first principles using a concrete real-world analogy (no jargon): ' },
    { trigger: 'deepdive', title: 'Technical Deep Dive', cat: 'Analyze', summary: 'Mechanics, trade-offs, failure modes, and best practices', template: 'Give me an authoritative technical deep dive covering how it works under the hood, trade-offs, failure modes, and best practices for: ' },
    { trigger: 'compare', title: 'Side-by-Side Table', cat: 'Analyze', summary: 'Structured comparison table + winner by use case', template: 'Compare these side-by-side in a clean markdown table (cost, performance, trade-offs, best fit): ' },
    { trigger: 'critique', title: 'Adversarial Critique', cat: 'Analyze', summary: 'Find blind spots, weak assumptions, and edge cases', template: 'Give me a brutally honest, constructive adversarial review. Find weak assumptions, edge cases, and blind spots in: ' },
    { trigger: 'brainstorm', title: '10 Angles Brainstorm', cat: 'Analyze', summary: '10 creative angles from practical to wild', template: 'Brainstorm 10 distinct, non-obvious ideas (grouped from immediately practical to ambitious wildcards) for: ' },
    // Write
    { trigger: 'rewrite', title: 'Tighten & Polish', cat: 'Write', summary: 'Clearer, punchier, zero corporate fluff', template: "Rewrite this so it's tighter, clearer, and punchier while keeping my natural voice (zero corporate fluff): " },
    { trigger: 'email', title: 'Draft Crisp Email', cat: 'Write', summary: 'Short, direct human email with subject line', template: 'Draft a short, direct, natural-sounding email (with a crisp subject line) to: ' },
    { trigger: 'reply', title: '3 Reply Options', cat: 'Write', summary: 'Direct, warm, and diplomatic reply drafts', template: 'Draft 3 reply options (1: concise & direct, 2: warm & collaborative, 3: firm & diplomatic) to this message: ' },
    { trigger: 'outline', title: 'Structured Outline', cat: 'Write', summary: 'Logical skeleton before you start writing', template: 'Build a crisp, logical outline with section goals and key talking points for: ' },
    // Code & Ops
    { trigger: 'debug', title: 'Root-Cause Debug', cat: 'Code', summary: 'Top hypotheses, diagnostic commands, and clean fix', template: 'Help me diagnose the root cause systematically — list top hypotheses, exact checks to confirm, and the cleanest fix for: ' },
    { trigger: 'refactor', title: 'Clean Refactor', cat: 'Code', summary: 'Simplify code while preserving exact behavior', template: 'Refactor this code to be cleaner, simpler, and safer while preserving exact behavior — explain only the key improvements: ' },
    { trigger: 'arch', title: 'System Architecture', cat: 'Code', summary: 'Components, data flow, failure modes, and scaling', template: 'Design a clean system architecture covering components, data flow, storage, failure modes, and trade-offs for: ' },
    { trigger: 'sql', title: 'Write / Optimize SQL', cat: 'Code', summary: 'Clean indexed SQL query with edge cases', template: 'Write a clean, well-indexed SQL query (and briefly explain any edge cases) for: ' },
    { trigger: 'regex', title: 'Regex Builder & Tests', cat: 'Code', summary: 'Pattern with breakdown + passing/failing tests', template: 'Build a clean regular expression, break down each token, and give passing + failing edge-case test strings for: ' },
    { trigger: 'fleet', title: 'Fleet & System Check', cat: 'Code', summary: 'Check services, GPU, disk, and flag anything off', template: 'Check my system / fleet status, recent errors, disk/memory/GPU health, and flag anything that needs attention.' },
  ];

  const STARTER_POOL = [
    { cat: 'Visual', icon: '◈', text: 'Build an interactive HTML Pomodoro & focus timer' },
    { cat: 'Visual', icon: '◈', text: 'Create a sleek interactive HTML habit tracker for this week' },
    { cat: 'Visual', icon: '◈', text: 'Draw a clean SVG architecture diagram for my next project' },
    { cat: 'Visual', icon: '◈', text: 'Build an interactive HTML ROI / budget calculator' },
    { cat: 'Visual', icon: '◈', text: 'Make flippable HTML flashcards to quiz me on a topic' },
    { cat: 'Visual', icon: '◈', text: 'Mock up a sleek mobile UI concept in interactive HTML' },
    { cat: 'Plan', icon: '◎', text: 'Draft a focused Top-3 plan for today' },
    { cat: 'Plan', icon: '◎', text: 'Help me break a big hairy goal into 5 concrete steps' },
    { cat: 'Plan', icon: '◎', text: 'Give me a realistic timeline and milestones for a project' },
    { cat: 'Plan', icon: '◎', text: 'Brief me on what needs my attention right now' },
    { cat: 'Plan', icon: '◎', text: 'Build a pre-launch checklist so nothing slips through' },
    { cat: 'Plan', icon: '◎', text: 'Find anything stuck or waiting on me' },
    { cat: 'Tech', icon: '⌘', text: 'Check the fleet and flag anything off' },
    { cat: 'Tech', icon: '⌘', text: 'Walk me through debugging a stubborn bug step-by-step' },
    { cat: 'Tech', icon: '⌘', text: 'Pressure-test a system design before I write code' },
    { cat: 'Tech', icon: '⌘', text: 'Audit an idea for security and edge-case blind spots' },
    { cat: 'Tech', icon: '⌘', text: 'Write a clean shell one-liner or automation script' },
    { cat: 'Tech', icon: '⌘', text: 'Refactor a messy function into something clean' },
    { cat: 'Research', icon: '✦', text: 'Pull together a sharp 1-page research brief' },
    { cat: 'Research', icon: '✦', text: 'Explain a tricky concept from first principles with an analogy' },
    { cat: 'Research', icon: '✦', text: 'Compare two tools side-by-side with clear pros and cons' },
    { cat: 'Research', icon: '✦', text: 'Summarize my latest notes or files into 3 key takeaways' },
    { cat: 'Research', icon: '✦', text: 'Steelman the opposing view on a decision I am making' },
    { cat: 'Write', icon: '✎', text: 'Draft a short, human email without corporate fluff' },
    { cat: 'Write', icon: '✎', text: 'Brainstorm 10 unconventional angles on a problem' },
    { cat: 'Write', icon: '✎', text: 'Tighten and punch up a rough draft I am about to paste' },
    { cat: 'Write', icon: '✎', text: 'Prep me with sharp questions for an upcoming meeting' },
    { cat: 'Write', icon: '✎', text: 'Give me 3 reply options: direct, warm, and diplomatic' },
    { cat: 'Everyday', icon: '◇', text: 'Let us talk through an idea — ask me one question at a time' },
    { cat: 'Everyday', icon: '◇', text: 'Prep a crisp wrap-up and plan for tomorrow morning' },
  ];

  function loadCustomCommands() {
    try { return JSON.parse(localStorage.getItem(CUSTOM_CMD_KEY) || '[]'); } catch { return []; }
  }
  function saveCustomCommands(arr) {
    try { localStorage.setItem(CUSTOM_CMD_KEY, JSON.stringify(arr)); } catch {}
  }
  function allCommands() {
    return [...loadCustomCommands(), ...BUILTIN_COMMANDS];
  }

  function loadSavedArtifacts() {
    try { return JSON.parse(localStorage.getItem(SAVED_ART_KEY) || '[]'); } catch { return []; }
  }
  function saveSavedArtifacts(arr) {
    try { localStorage.setItem(SAVED_ART_KEY, JSON.stringify(arr)); } catch {}
  }
  function hashId(kind, content) {
    let h = 2166136261;
    const s = kind + '|' + content;
    for (let i = 0; i < s.length; i++) {
      h ^= s.charCodeAt(i);
      h = Math.imul(h, 16777619);
    }
    return kind + '-' + (h >>> 0).toString(16);
  }

  // ── 1. Diverse Empty-State Starter Prompts + Shuffle ──────────────────────
  function pickDiverseStarters() {
    const byCat = {};
    for (const item of STARTER_POOL) {
      (byCat[item.cat] = byCat[item.cat] || []).push(item);
    }
    const cats = Object.keys(byCat).sort(() => Math.random() - 0.5).slice(0, 4);
    return cats.map((c) => {
      const list = byCat[c];
      return list[Math.floor(Math.random() * list.length)];
    });
  }

  function mountStarterCards() {
    const slot = document.getElementById('empty-starters-slot') || document.getElementById('empty-state');
    if (!slot || document.getElementById('nocturne-starters')) return;

    const wrap = document.createElement('div');
    wrap.id = 'nocturne-starters';
    wrap.className = 'nocturne-starters';

    function render() {
      const picks = pickDiverseStarters();
      wrap.innerHTML = `
        <div class="nocturne-starters-head">
          <span>IDEAS TO START</span>
          <div class="nocturne-starters-actions">
            <button type="button" class="nocturne-mini-btn" id="nocturne-shuffle-btn">↻ Shuffle</button>
            <button type="button" class="nocturne-mini-btn" id="nocturne-open-cmds-btn">/ Commands</button>
          </div>
        </div>
        <div class="nocturne-starters-grid">
          ${picks.map((p) => `
            <button type="button" class="nocturne-starter-card" data-prompt="${escapeHtml(p.text)}">
              <span class="nocturne-starter-ico">${escapeHtml(p.icon)}</span>
              <span class="nocturne-starter-copy">
                <span class="nocturne-starter-cat">${escapeHtml(p.cat)}</span>
                <span class="nocturne-starter-txt">${escapeHtml(p.text)}</span>
              </span>
            </button>
          `).join('')}
        </div>
      `;
      wrap.querySelector('#nocturne-shuffle-btn')?.addEventListener('click', render);
      wrap.querySelector('#nocturne-open-cmds-btn')?.addEventListener('click', () => openSlashModal());
      wrap.querySelectorAll('.nocturne-starter-card').forEach((btn) => {
        btn.addEventListener('click', () => {
          const msg = document.getElementById('msg');
          if (!msg) return;
          msg.value = btn.dataset.prompt || '';
          msg.dispatchEvent(new Event('input', { bubbles: true }));
          document.getElementById('send')?.click();
        });
      });
    }

    slot.appendChild(wrap);
    render();
  }

  // ── 2. Slash Commands Autocomplete + Modal ────────────────────────────────
  let activeSlashIndex = 0;

  function applyCommand(cmd) {
    const msg = document.getElementById('msg');
    const tray = document.getElementById('slash-autocomplete-tray');
    if (tray) tray.classList.add('hidden');
    if (cmd.special === 'artifacts') {
      if (msg) msg.value = '';
      openArtifactModal();
      return;
    }
    if (cmd.special === 'models') {
      if (msg) msg.value = '';
      openModelModal();
      return;
    }
    if (cmd.special === 'switchModel' && cmd.modelId) {
      if (msg) msg.value = '';
      switchModelLive(cmd.modelId);
      return;
    }
    if (msg) {
      msg.value = cmd.template;
      msg.dispatchEvent(new Event('input', { bubbles: true }));
      msg.focus();
      msg.setSelectionRange(msg.value.length, msg.value.length);
    }
  }

  function mountSlashCommands() {
    const dock = document.querySelector('.composer-dock');
    const msg = document.getElementById('msg');
    if (!dock || !msg || document.getElementById('slash-autocomplete-tray')) return;

    const tray = document.createElement('div');
    tray.id = 'slash-autocomplete-tray';
    tray.className = 'slash-tray hidden';
    dock.insertBefore(tray, document.getElementById('composer-card'));

    // Add compact "/" button in composer-left
    const left = document.querySelector('.composer-left');
    const attachBtn = document.getElementById('attach-btn');
    if (left && attachBtn && !document.getElementById('slash-btn')) {
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.id = 'slash-btn';
      btn.className = 'slash-trigger-btn';
      btn.title = 'Slash Commands (type / or click)';
      btn.textContent = '/';
      btn.addEventListener('click', () => openSlashModal());
      attachBtn.insertAdjacentElement('afterend', btn);
    }

    function currentMatches() {
      const raw = msg.value.trimStart();
      if (!raw.startsWith('/') || raw.includes('\n')) return [];
      // Live inline /model <query> model autocomplete!
      const modelPrefix = raw.match(/^\/(?:model|models|m)\s+(.*)$/i);
      if (modelPrefix) {
        const q = (modelPrefix[1] || '').trim().toLowerCase();
        if (q.startsWith('fav') || q.startsWith('unfav') || q.startsWith('list') || q.startsWith('search')) {
          return [];
        }
        const favSet = new Set((modelState.favorites || []).map((f) => f.toLowerCase()));
        const list = (modelState.models || []).slice().sort((a, b) => {
          const af = favSet.has(a.id.toLowerCase()) ? 0 : 1;
          const bf = favSet.has(b.id.toLowerCase()) ? 0 : 1;
          return af - bf;
        });
        const hits = list.filter((m) => {
          if (!q) return true;
          return m.id.toLowerCase().includes(q) || (m.note || '').toLowerCase().includes(q);
        });
        return hits.slice(0, 8).map((m) => ({
          trigger: `model ${shortModelLabel(m.id)}`,
          title: `${favSet.has(m.id.toLowerCase()) ? '★ ' : ''}${shortModelLabel(m.id)}`,
          summary: `${m.note || m.id}${m.id === modelState.active ? ' · active' : ''}`,
          special: 'switchModel',
          modelId: m.id,
        }));
      }
      if (raw.includes(' ')) return [];
      const q = raw.slice(1).toLowerCase();
      return allCommands().filter((c) =>
        !q || c.trigger.toLowerCase().includes(q) || c.title.toLowerCase().includes(q) || c.summary.toLowerCase().includes(q)
      );
    }

    function renderTray() {
      const matches = currentMatches();
      if (!matches.length) {
        tray.classList.add('hidden');
        return;
      }
      if (activeSlashIndex >= matches.length) activeSlashIndex = 0;
      const shown = matches.slice(0, 8);
      tray.innerHTML = `
        <div class="slash-tray-head">
          <span>SLASH COMMANDS (${matches.length})</span>
          <button type="button" class="nocturne-mini-btn" id="slash-browse-all">Browse all + Custom ›</button>
        </div>
        <div class="slash-tray-list">
          ${shown.map((c, i) => `
            <button type="button" class="slash-tray-row ${i === activeSlashIndex ? 'active' : ''}" data-idx="${i}">
              <span class="slash-cmd-code">/${escapeHtml(c.trigger)}</span>
              <span class="slash-cmd-title">${escapeHtml(c.title)}</span>
              <span class="slash-cmd-sum">${escapeHtml(c.summary)}</span>
            </button>
          `).join('')}
        </div>
      `;
      tray.classList.remove('hidden');
      tray.querySelector('#slash-browse-all')?.addEventListener('click', () => {
        tray.classList.add('hidden');
        openSlashModal();
      });
      tray.querySelectorAll('.slash-tray-row').forEach((row) => {
        row.addEventListener('mousedown', (e) => {
          e.preventDefault();
          const idx = Number(row.dataset.idx);
          if (shown[idx]) applyCommand(shown[idx]);
        });
      });
    }

    msg.addEventListener('input', () => {
      activeSlashIndex = 0;
      renderTray();
    });

    msg.addEventListener('keydown', (e) => {
      // Refresh models/effort after user sends /model ... or /effort ... directly
      if (e.key === 'Enter' && !e.shiftKey && tray.classList.contains('hidden')) {
        const raw = msg.value.trim();
        if (/^\/(?:model|models|m)$/i.test(raw)) {
          e.preventDefault();
          e.stopImmediatePropagation();
          msg.value = '';
          openModelModal();
          return;
        }
        if (/^\/(?:model|models|m|effort|think|thinking)\b/i.test(raw)) {
          setTimeout(() => {
            refreshModelState(true);
            if (typeof window.loadModels === 'function') window.loadModels(true);
          }, 700);
        }
      }
      if (tray.classList.contains('hidden')) return;
      const matches = currentMatches().slice(0, 8);
      if (!matches.length) return;
      if (e.key === 'ArrowDown') {
        e.preventDefault();
        activeSlashIndex = (activeSlashIndex + 1) % matches.length;
        renderTray();
      } else if (e.key === 'ArrowUp') {
        e.preventDefault();
        activeSlashIndex = (activeSlashIndex - 1 + matches.length) % matches.length;
        renderTray();
      } else if (e.key === 'Tab' || (e.key === 'Enter' && !e.shiftKey)) {
        e.preventDefault();
        e.stopImmediatePropagation();
        applyCommand(matches[activeSlashIndex] || matches[0]);
      } else if (e.key === 'Escape') {
        e.preventDefault();
        e.stopPropagation();
        tray.classList.add('hidden');
      }
    }, true);
  }

  function openSlashModal() {
    let modal = document.getElementById('nocturne-slash-modal');
    if (!modal) {
      modal = document.createElement('div');
      modal.id = 'nocturne-slash-modal';
      modal.className = 'nocturne-modal-backdrop';
      document.body.appendChild(modal);
    }

    let filterQ = '';
    let filterCat = 'All';

    function renderModal(preserveFocus = false) {
      const selStart = preserveFocus ? document.getElementById('slash-modal-search')?.selectionStart : null;
      const cmds = allCommands();
      const cats = ['All', 'System', 'Create', 'Plan', 'Analyze', 'Write', 'Code', 'Custom'];
      const filtered = cmds.filter((c) => {
        if (filterCat !== 'All' && c.cat !== filterCat) return false;
        if (!filterQ) return true;
        const q = filterQ.toLowerCase();
        return c.trigger.toLowerCase().includes(q) || c.title.toLowerCase().includes(q) || c.summary.toLowerCase().includes(q);
      });

      modal.innerHTML = `
        <div class="nocturne-modal">
          <div class="nocturne-modal-head">
            <div>
              <h3>Slash Commands</h3>
              <div class="nocturne-modal-sub">${cmds.length} built-in &amp; custom prompts — type <code>/</code> in chat anytime.</div>
            </div>
            <button type="button" class="icon-btn" id="slash-modal-close">✕</button>
          </div>
          <div class="nocturne-modal-toolbar">
            <input type="text" id="slash-modal-search" class="nocturne-search" placeholder="Search commands (html, debug, brief…)" value="${escapeHtml(filterQ)}" />
            <div class="nocturne-chip-row">
              ${cats.map((c) => `<button type="button" class="nocturne-chip ${c === filterCat ? 'active' : ''}" data-cat="${escapeHtml(c)}">${escapeHtml(c)}</button>`).join('')}
            </div>
          </div>
          <div class="nocturne-modal-body">
            <div class="nocturne-cmd-grid">
              ${filtered.map((c) => `
                <div class="nocturne-cmd-card" data-trig="${escapeHtml(c.trigger)}">
                  <div class="nocturne-cmd-top">
                    <span class="slash-cmd-code">/${escapeHtml(c.trigger)}</span>
                    <span class="nocturne-cmd-cat">${escapeHtml(c.cat)}</span>
                    ${c.isCustom ? `<button type="button" class="nocturne-del-btn" data-del="${escapeHtml(c.trigger)}" title="Delete custom command">✕</button>` : ''}
                  </div>
                  <div class="nocturne-cmd-name">${escapeHtml(c.title)}</div>
                  <div class="nocturne-cmd-desc">${escapeHtml(c.summary)}</div>
                </div>
              `).join('')}
            </div>
            <div class="nocturne-custom-box">
              <div class="nocturne-custom-title">Create Custom /Command</div>
              <div class="nocturne-custom-row">
                <input type="text" id="custom-cmd-trig" placeholder="trigger (e.g. standup)" />
                <input type="text" id="custom-cmd-title" placeholder="Title" />
              </div>
              <textarea id="custom-cmd-tpl" rows="2" placeholder="Prompt template to insert…"></textarea>
              <button type="button" class="btn-primary" id="custom-cmd-save">Save /Command</button>
            </div>
          </div>
        </div>
      `;

      modal.querySelector('#slash-modal-close')?.addEventListener('click', () => modal.classList.add('hidden'));
      modal.onclick = (e) => { if (e.target === modal) modal.classList.add('hidden'); };
      const searchEl = modal.querySelector('#slash-modal-search');
      if (searchEl && preserveFocus) {
        searchEl.focus();
        if (typeof selStart === 'number') searchEl.setSelectionRange(selStart, selStart);
      }
      searchEl?.addEventListener('input', (e) => { filterQ = e.target.value; renderModal(true); });
      modal.querySelectorAll('.nocturne-chip').forEach((b) => {
        b.addEventListener('click', () => { filterCat = b.dataset.cat; renderModal(); });
      });
      modal.querySelectorAll('.nocturne-cmd-card').forEach((card) => {
        card.addEventListener('click', (e) => {
          if (e.target.closest('.nocturne-del-btn')) return;
          const found = allCommands().find((x) => x.trigger === card.dataset.trig);
          if (found) {
            modal.classList.add('hidden');
            applyCommand(found);
          }
        });
      });
      modal.querySelectorAll('.nocturne-del-btn').forEach((btn) => {
        btn.addEventListener('click', (e) => {
          e.stopPropagation();
          const next = loadCustomCommands().filter((x) => x.trigger !== btn.dataset.del);
          saveCustomCommands(next);
          renderModal();
        });
      });
      modal.querySelector('#custom-cmd-save')?.addEventListener('click', () => {
        const trig = (modal.querySelector('#custom-cmd-trig')?.value || '').trim().toLowerCase().replace(/^\/+/, '').replace(/\s+/g, '-');
        const title = (modal.querySelector('#custom-cmd-title')?.value || '').trim() || ('/' + trig);
        const tpl = (modal.querySelector('#custom-cmd-tpl')?.value || '').trim();
        if (!trig || !tpl) return;
        const next = [{ trigger: trig, title, cat: 'Custom', summary: 'Custom saved prompt', template: tpl, isCustom: true }, ...loadCustomCommands().filter((x) => x.trigger !== trig)];
        saveCustomCommands(next);
        renderModal();
      });
    }

    modal.classList.remove('hidden');
    renderModal();
  }

  // ── 3. Artifact Library Modal (HTML/SVG live runner + Code) ───────────────
  function extractArtifactsFromChatDOM() {
    const items = [];
    const seen = new Set();
    const chat = document.getElementById('chat');
    if (!chat) return items;

    const pushArtifact = (raw, langHint, forceKind) => {
      const text = String(raw || '');
      if (text.trim().length < 20) return;
      const lang = String(langHint || '').trim().toLowerCase();
      const lower = text.trim().toLowerCase();
      let kind = forceKind || 'code';
      if (!forceKind) {
        if (lang === 'html' || lang === 'htm' || lower.startsWith('<!doctype html') || lower.includes('<html')) {
          kind = 'html';
        } else if (lang === 'svg' || (lower.startsWith('<svg') && lower.includes('</svg>'))) {
          kind = 'svg';
        }
      }
      const id = hashId(kind, text);
      if (seen.has(id)) return;
      seen.add(id);
      const titleMatch = text.match(/<title[^>]*>([^<]+)<\/title>/i);
      const firstLine = text.split('\n').find((l) => l.trim()) || 'Artifact';
      const title = titleMatch ? titleMatch[1].trim() : (kind === 'html' ? 'Interactive HTML' : kind === 'svg' ? 'SVG Graphic' : firstLine.trim().slice(0, 48));
      items.push({
        id,
        kind,
        title,
        subtitle: `${lang || kind} · ${text.split('\n').length} lines`,
        content: text,
        lang: lang || kind,
      });
    };

    chat.querySelectorAll('.html-card, .seamless-artifact').forEach((card) => {
      const codeEl = card.querySelector('pre code');
      const iframe = card.querySelector('iframe.html-frame');
      const raw = codeEl ? (codeEl.textContent || '') : (iframe?.getAttribute('srcdoc') || '');
      const pill = (card.querySelector('.html-pill')?.textContent || '').trim().toLowerCase();
      const cls = codeEl?.className || '';
      const langMatch = cls.match(/language-([a-zA-Z0-9_+-]+)/);
      const lang = (langMatch ? langMatch[1] : pill || (/^\s*<svg/i.test(raw) ? 'svg' : 'html')).toLowerCase();
      const kind = lang === 'svg' ? 'svg' : 'html';
      pushArtifact(raw, lang, kind);
    });

    chat.querySelectorAll('pre code').forEach((codeEl) => {
      if (codeEl.closest('.html-card, .seamless-artifact')) return;
      const raw = codeEl.textContent || '';
      const cls = codeEl.className || '';
      const langMatch = cls.match(/language-([a-zA-Z0-9_+-]+)/);
      const headLang = codeEl.closest('.code-wrap')?.querySelector('.code-head > span')?.textContent || '';
      const lang = (langMatch ? langMatch[1] : headLang).trim().toLowerCase();
      pushArtifact(raw, lang, null);
    });

    return items.reverse();
  }

  function downloadArtifact(item) {
    const extMap = {
      rust: 'rs', rs: 'rs',
      python: 'py', py: 'py',
      javascript: 'js', js: 'js', jsx: 'jsx',
      typescript: 'ts', ts: 'ts', tsx: 'tsx',
      bash: 'sh', sh: 'sh', shell: 'sh', zsh: 'sh',
      markdown: 'md', md: 'md',
      yaml: 'yml', yml: 'yml',
      sql: 'sql', json: 'json', toml: 'toml', css: 'css',
      html: 'html', htm: 'html', svg: 'svg',
      text: 'txt', plain: 'txt', code: 'txt',
    };
    const rawLang = String(item.lang || '').toLowerCase();
    const ext = item.kind === 'html' ? 'html' : item.kind === 'svg' ? 'svg' : (extMap[rawLang] || rawLang || 'txt');
    const blob = new Blob([item.content], { type: 'text/plain;charset=utf-8' });
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a');
    a.href = url;
    a.download = `${(item.title || 'artifact').toLowerCase().replace(/[^a-z0-9_-]+/g, '-').slice(0, 36)}.${ext}`;
    a.click();
    setTimeout(() => URL.revokeObjectURL(url), 1000);
  }

  function openArtifactModal() {
    let modal = document.getElementById('nocturne-artifact-modal');
    if (!modal) {
      modal = document.createElement('div');
      modal.id = 'nocturne-artifact-modal';
      modal.className = 'nocturne-modal-backdrop';
      document.body.appendChild(modal);
    }

    let filter = 'all';
    let q = '';
    let previewItem = null;

    function render() {
      const saved = loadSavedArtifacts();
      const savedIds = new Set(saved.map((s) => s.id));
      const discovered = extractArtifactsFromChatDOM();
      const merged = [...saved];
      for (const d of discovered) {
        if (!savedIds.has(d.id)) merged.push(d);
      }

      const list = merged.filter((item) => {
        if (filter === 'saved' && !savedIds.has(item.id)) return false;
        if (filter !== 'all' && filter !== 'saved' && item.kind !== filter) return false;
        if (!q) return true;
        const lq = q.toLowerCase();
        return (item.title || '').toLowerCase().includes(lq) || (item.content || '').toLowerCase().includes(lq);
      });

      if (previewItem) {
        const isHtml = previewItem.kind === 'html' || previewItem.kind === 'svg';
        modal.innerHTML = `
          <div class="nocturne-modal wide">
            <div class="nocturne-modal-head">
              <div style="display:flex;align-items:center;gap:10px;">
                <button type="button" class="nocturne-mini-btn" id="art-back">← Back</button>
                <h3>${escapeHtml(previewItem.title)}</h3>
              </div>
              <div style="display:flex;gap:8px;align-items:center;">
                <button type="button" class="nocturne-mini-btn" id="art-copy">Copy</button>
                <button type="button" class="nocturne-mini-btn" id="art-dl">Download</button>
                <button type="button" class="icon-btn" id="art-close">✕</button>
              </div>
            </div>
            <div class="nocturne-modal-body" style="padding:0;height:72vh;">
              ${isHtml
                ? `<iframe id="art-iframe" sandbox="allow-scripts" style="width:100%;height:100%;border:none;background:#0d0d11;"></iframe>`
                : `<pre style="margin:0;padding:18px;overflow:auto;height:100%;font-size:12.5px;white-space:pre-wrap;"><code></code></pre>`}
            </div>
          </div>
        `;
        if (isHtml) {
          const iframe = modal.querySelector('#art-iframe');
          if (iframe) iframe.srcdoc = previewItem.content;
        } else {
          const code = modal.querySelector('pre code');
          if (code) code.textContent = previewItem.content;
        }
        modal.querySelector('#art-back')?.addEventListener('click', () => { previewItem = null; render(); });
        modal.querySelector('#art-copy')?.addEventListener('click', () => navigator.clipboard?.writeText(previewItem.content));
        modal.querySelector('#art-dl')?.addEventListener('click', () => downloadArtifact(previewItem));
        modal.querySelector('#art-close')?.addEventListener('click', () => modal.classList.add('hidden'));
        modal.onclick = (e) => { if (e.target === modal) modal.classList.add('hidden'); };
        return;
      }

      const selStart = document.activeElement?.id === 'art-search' ? document.activeElement.selectionStart : null;
      modal.innerHTML = `
        <div class="nocturne-modal wide">
          <div class="nocturne-modal-head">
            <div>
              <h3>Artifact Library</h3>
              <div class="nocturne-modal-sub">Interactive HTML apps, SVGs, and code blocks across your workspace.</div>
            </div>
            <button type="button" class="icon-btn" id="art-close">✕</button>
          </div>
          <div class="nocturne-modal-toolbar">
            <input type="text" id="art-search" class="nocturne-search" placeholder="Search artifacts…" value="${escapeHtml(q)}" />
            <div class="nocturne-chip-row">
              ${[['all','All'],['saved','Saved'],['html','HTML'],['svg','SVG'],['code','Code']].map(([k,lbl]) =>
                `<button type="button" class="nocturne-chip ${filter === k ? 'active' : ''}" data-f="${escapeHtml(k)}">${escapeHtml(lbl)}</button>`
              ).join('')}
            </div>
          </div>
          <div class="nocturne-modal-body">
            ${list.length ? `
              <div class="nocturne-art-grid">
                ${list.map((it) => {
                  const isSaved = savedIds.has(it.id);
                  const safeId = escapeHtml(it.id);
                  return `
                    <div class="nocturne-art-card">
                      <div class="nocturne-art-top">
                        <span class="nocturne-art-badge">${escapeHtml(String(it.kind || '').toUpperCase())}</span>
                        <span class="nocturne-art-sub">${escapeHtml(it.subtitle || '')}</span>
                        <button type="button" class="nocturne-save-btn ${isSaved ? 'saved' : ''}" data-save="${safeId}" title="${isSaved ? 'Remove bookmark' : 'Save permanently'}">${isSaved ? '★' : '☆'}</button>
                      </div>
                      <div class="nocturne-art-title">${escapeHtml(it.title)}</div>
                      <pre class="nocturne-art-snippet"></pre>
                      <div class="nocturne-art-actions">
                        <button type="button" class="btn-primary nocturne-sm" data-open="${safeId}">${(it.kind === 'html' || it.kind === 'svg') ? '▶ Run Preview' : 'Open'}</button>
                        <button type="button" class="nocturne-mini-btn" data-dl="${safeId}">Export</button>
                        <button type="button" class="nocturne-mini-btn" data-copy="${safeId}">Copy</button>
                      </div>
                    </div>
                  `;
                }).join('')}
              </div>
            ` : `<div class="nocturne-empty">No artifacts in this view yet. Try <code>/html</code> or <code>/svg</code> in chat to generate an interactive artifact.</div>`}
          </div>
        </div>
      `;

      // Populate code snippets safely via textContent
      const snippets = modal.querySelectorAll('.nocturne-art-snippet');
      list.forEach((it, idx) => {
        if (snippets[idx]) snippets[idx].textContent = (it.content || '').trim().slice(0, 220);
      });

      modal.querySelector('#art-close')?.addEventListener('click', () => modal.classList.add('hidden'));
      modal.onclick = (e) => { if (e.target === modal) modal.classList.add('hidden'); };
      const artSearchEl = modal.querySelector('#art-search');
      if (artSearchEl && typeof selStart === 'number') {
        artSearchEl.focus();
        artSearchEl.setSelectionRange(selStart, selStart);
      }
      artSearchEl?.addEventListener('input', (e) => { q = e.target.value; render(); });
      modal.querySelectorAll('.nocturne-chip').forEach((b) => b.addEventListener('click', () => { filter = b.dataset.f; render(); }));
      modal.querySelectorAll('[data-open]').forEach((b) => b.addEventListener('click', () => {
        previewItem = list.find((x) => x.id === b.dataset.open) || null;
        render();
      }));
      modal.querySelectorAll('[data-dl]').forEach((b) => b.addEventListener('click', () => {
        const it = list.find((x) => x.id === b.dataset.dl);
        if (it) downloadArtifact(it);
      }));
      modal.querySelectorAll('[data-copy]').forEach((b) => b.addEventListener('click', () => {
        const it = list.find((x) => x.id === b.dataset.copy);
        if (it) navigator.clipboard?.writeText(it.content);
      }));
      modal.querySelectorAll('[data-save]').forEach((b) => b.addEventListener('click', () => {
        const it = list.find((x) => x.id === b.dataset.save);
        if (!it) return;
        const cur = loadSavedArtifacts();
        if (cur.some((x) => x.id === it.id)) {
          saveSavedArtifacts(cur.filter((x) => x.id !== it.id));
        } else {
          saveSavedArtifacts([it, ...cur]);
        }
        render();
      }));
    }

    modal.classList.remove('hidden');
    render();
  }

  // ── 4. Topbar Artifacts Button + Inference Routers Quick-Setup Card ───────
  function mountTopbarArtifactsButton() {
    const right = document.querySelector('.topbar-right');
    const splitBtn = document.getElementById('split-toggle-btn');
    if (!right || document.getElementById('artifacts-toggle-btn')) return;
    const btn = document.createElement('button');
    btn.type = 'button';
    btn.id = 'artifacts-toggle-btn';
    btn.className = 'icon-btn';
    btn.title = 'Artifact Library (Ctrl+Shift+A)';
    btn.setAttribute('aria-label', 'Artifact Library');
    btn.innerHTML = `<svg viewBox="0 0 16 16" width="15" height="15"><rect x="2" y="2.5" width="12" height="11" rx="2" fill="none" stroke="currentColor" stroke-width="1.35"/><path d="M2 9.5h3.5l1 1.5h3l1-1.5H14" fill="none" stroke="currentColor" stroke-width="1.3"/></svg>`;
    btn.addEventListener('click', () => openArtifactModal());
    if (splitBtn) splitBtn.insertAdjacentElement('beforebegin', btn);
    else right.prepend(btn);

    document.addEventListener('keydown', (e) => {
      if ((e.ctrlKey || e.metaKey) && e.shiftKey && e.key.toLowerCase() === 'a') {
        e.preventDefault();
        const m = document.getElementById('nocturne-artifact-modal');
        if (m && !m.classList.contains('hidden')) {
          m.classList.add('hidden');
        } else {
          openArtifactModal();
        }
      }
    });
  }

  function mountRouterSetupCard() {
    const pluginsView = document.getElementById('view-plugins');
    if (!pluginsView || document.getElementById('router-keys-card')) return;
    const col = pluginsView.querySelector('.page-column');
    const firstCard = col?.querySelector('.panel-card');
    if (!col || !firstCard) return;

    const card = document.createElement('div');
    card.id = 'router-keys-card';
    card.className = 'panel-card';
    card.innerHTML = `
      <div class="card-head">
        <div>
          <h3>External Model Providers</h3>
          <div class="card-sub">Add API keys for cloud models. Keys are stored encrypted locally.</div>
        </div>
      </div>
      <div class="router-grid" id="router-grid">
        ${[
          ['nous', 'Nous Portal', 'Hermes 4 · inference-api.nousresearch.com'],
          ['openrouter', 'OpenRouter', 'Claude, GPT, DeepSeek, Llama'],
          ['gemini', 'Google Gemini', 'Gemini Pro & Flash'],
        ].map(([key, name, desc]) => `
          <div class="router-row" data-router="${key}">
            <div class="router-meta">
              <div class="router-name">${name} <span class="router-pill" id="router-pill-${key}">Not set</span></div>
              <div class="router-desc">${desc}</div>
            </div>
            <div class="router-input-row">
              <input type="password" id="router-key-${key}" placeholder="${name} API key" />
              <button type="button" class="btn-primary nocturne-sm" data-save-router="${key}">Save</button>
            </div>
          </div>
        `).join('')}
      </div>
      <div class="inline-msg" id="router-save-msg" style="margin-top:8px;"></div>
    `;
    firstCard.insertAdjacentElement('beforebegin', card);

    function updateRouterBadges(routers) {
      const r = routers || {};
      for (const k of ['nous', 'openrouter', 'gemini']) {
        const pill = document.getElementById(`router-pill-${k}`);
        if (!pill) continue;
        const on = Boolean(r[k]);
        if (k === 'nous' && on && r.nous_mode === 'portal_proxy') {
          pill.textContent = 'Portal Active';
        } else {
          pill.textContent = on ? 'Active' : 'Not set';
        }
        pill.classList.toggle('active', on);
      }
    }

    async function refreshRouterBadges(force = false) {
      if (!force && document.hidden) return;
      try {
        const apiFn = window.StudioHost?.apiFetch || window.apiFetch || fetch;
        const r = await apiFn('/api/models');
        if (!r.ok) return;
        const d = await r.json();
        applyModelsPayload(d);
      } catch {}
    }

    card._updateRouterBadges = updateRouterBadges;

    card.querySelectorAll('[data-save-router]').forEach((btn) => {
      btn.addEventListener('click', async () => {
        const key = btn.dataset.saveRouter;
        const inp = document.getElementById(`router-key-${key}`);
        const val = (inp?.value || '').trim();
        const msg = document.getElementById('router-save-msg');
        if (!val) return;
        try {
          const apiFn = window.StudioHost?.apiFetch || window.apiFetch || fetch;
          const r = await apiFn('/api/secrets', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ scope: 'routers', name: key, value: val }),
          });
          if (r.ok) {
            if (inp) inp.value = '';
            if (msg) msg.textContent = `Saved ${key} API key.`;
            if (typeof window.loadModels === 'function') await window.loadModels(true);
            else await refreshRouterBadges(true);
            const reloadVault = window.StudioHost?.loadPluginsAndVault || window.loadPluginsAndVault;
            if (typeof reloadVault === 'function') await reloadVault();
          } else if (msg) {
            msg.textContent = 'Failed to seal key in vault.';
          }
        } catch {
          if (msg) msg.textContent = 'Error contacting gateway.';
        }
      });
    });
  }

  // ── 5. Searchable Model & Favorites Picker (⌘M / /model / Composer Pill) ──
  function escapeHtml(s) {
    return String(s ?? '')
      .replace(/&/g, '&amp;')
      .replace(/</g, '&lt;')
      .replace(/>/g, '&gt;')
      .replace(/"/g, '&quot;')
      .replace(/'/g, '&#39;');
  }

  const modelState = {
    active: 'inkling2-mini',
    thinking: 'high',
    models: [],
    favorites: [],
    routers: { local: true, nous: false, openrouter: false, gemini: false },
  };

  function shortModelLabel(id) {
    if (!id) return 'model';
    const parts = String(id).split('/');
    return parts[parts.length - 1] || id;
  }

  function inferProvider(m) {
    const p = String(m.provider || '').toLowerCase();
    if (p) return p;
    const id = String(m.id || '').toLowerCase();
    if (id.startsWith('nous/')) return 'nous';
    if (id.startsWith('openrouter/')) return 'openrouter';
    if (id.startsWith('gemini/')) return 'gemini';
    return 'local';
  }

  function formatCtx(n) {
    if (!n || typeof n !== 'number') return '';
    if (n >= 1000000) return `${Math.round(n / 100000) / 10}M`.replace('.0M', 'M');
    if (n >= 1000) return `${Math.round(n / 1000)}K`;
    return String(n);
  }

  function updateModelTriggerPill() {
    const btn = document.getElementById('nocturne-model-trigger');
    if (!btn) return;
    const isFav = modelState.favorites.some((f) => f.toLowerCase() === modelState.active.toLowerCase());
    const prov = inferProvider({ id: modelState.active });
    const provDot = prov === 'nous' ? 'nous' : prov === 'openrouter' ? 'openrouter' : prov === 'gemini' ? 'gemini' : 'local';
    btn.innerHTML = `
      <span class="nm-dot nm-dot-${provDot}"></span>
      ${isFav ? '<span class="nm-star-inline">★</span>' : ''}
      <span class="nm-trigger-label">${escapeHtml(shortModelLabel(modelState.active))}</span>
      <span class="nm-caret">⌄</span>
    `;
    btn.title = `${modelState.active} · Thinking: ${modelState.thinking} (Ctrl+M or /model)`;
  }

  function applyModelsPayload(d) {
    if (!d || typeof d !== 'object') return;
    if (d.active_model) modelState.active = d.active_model;
    if (d.thinking_level) modelState.thinking = d.thinking_level;
    if (Array.isArray(d.models)) modelState.models = d.models;
    if (Array.isArray(d.favorite_models)) modelState.favorites = d.favorite_models;
    if (d.routers) {
      modelState.routers = d.routers;
      const card = document.getElementById('router-keys-card');
      card?._updateRouterBadges?.(d.routers);
    }
    updateModelTriggerPill();
  }

  async function refreshModelState(force = false) {
    if (!force && document.hidden) return;
    try {
      const apiFn = window.StudioHost?.apiFetch || window.apiFetch || fetch;
      const r = await apiFn('/api/models');
      if (!r.ok) return;
      const d = await r.json();
      applyModelsPayload(d);
    } catch {}
  }

  async function switchModelLive(modelId, thinkingLevel) {
    try {
      const apiFn = window.StudioHost?.apiFetch || window.apiFetch || fetch;
      const payload = { model: modelId };
      if (thinkingLevel) payload.thinking_level = thinkingLevel;
      const r = await apiFn('/api/model', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(payload),
      });
      if (!r.ok) {
        const errText = await r.text().catch(() => `HTTP ${r.status}`);
        return { ok: false, error: errText };
      }
      const d = await r.json().catch(() => ({}));
      if (d.active_model) modelState.active = d.active_model;
      else modelState.active = modelId;
      if (d.thinking_level) modelState.thinking = d.thinking_level;
      updateModelTriggerPill();
      window.StudioHost?.emit?.('model:changed', {
        active_model: modelState.active,
        thinking_level: modelState.thinking,
      });
      if (typeof window.loadModels === 'function') await window.loadModels(true);
      else await refreshModelState(true);
      return { ok: true };
    } catch (e) {
      return { ok: false, error: e.message || 'Network error' };
    }
  }

  async function toggleFavoriteLive(modelId) {
    const exists = modelState.favorites.some((f) => f.toLowerCase() === modelId.toLowerCase());
    // Optimistic update
    if (exists) {
      modelState.favorites = modelState.favorites.filter((f) => f.toLowerCase() !== modelId.toLowerCase());
    } else {
      modelState.favorites = [modelId, ...modelState.favorites];
    }
    updateModelTriggerPill();
    try {
      const apiFn = window.apiFetch || fetch;
      const r = await apiFn('/api/models/favorite', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ model: modelId, favorite: !exists }),
      });
      if (r.ok) {
        const d = await r.json();
        if (Array.isArray(d.favorite_models)) {
          modelState.favorites = d.favorite_models;
          updateModelTriggerPill();
        }
      }
    } catch {}
  }

  function openModelModal() {
    let modal = document.getElementById('nocturne-model-modal');
    if (!modal) {
      modal = document.createElement('div');
      modal.id = 'nocturne-model-modal';
      modal.className = 'nocturne-modal-backdrop';
      document.body.appendChild(modal);
    }

    let filterTab = 'all';
    let searchQ = '';
    let searchResults = null;
    let searchTimer = null;
    let feedbackMsg = '';
    let feedbackErr = false;

    const EFFORTS = [
      ['off', 'Off'],
      ['low', 'Low'],
      ['medium', 'Med'],
      ['high', 'High'],
      ['max', 'Max'],
    ];
    const TABS = [
      ['all', 'All'],
      ['favs', '★ Favorites'],
      ['local', 'Local GPU'],
      ['nous', 'Nous Portal'],
      ['openrouter', 'OpenRouter'],
      ['gemini', 'Gemini'],
    ];

    function buildVisibleList() {
      const base = searchResults !== null ? searchResults : modelState.models;
      const favSet = new Set(modelState.favorites.map((f) => f.toLowerCase()));
      const byId = new Map();
      for (const m of base) byId.set(m.id.toLowerCase(), m);
      // Ensure favorites always appear even when not in default slice
      if (searchResults === null) {
        for (const f of modelState.favorites) {
          if (!byId.has(f.toLowerCase())) {
            byId.set(f.toLowerCase(), {
              id: f,
              provider: inferProvider({ id: f }),
              loaded: true,
              note: '★ Favorite',
            });
          }
        }
      }
      let list = Array.from(byId.values());
      if (filterTab === 'favs') {
        list = list.filter((m) => favSet.has(m.id.toLowerCase()));
      } else if (filterTab !== 'all') {
        list = list.filter((m) => inferProvider(m) === filterTab);
      }
      if (searchQ.trim() && searchResults === null) {
        const ql = searchQ.trim().toLowerCase();
        list = list.filter((m) =>
          m.id.toLowerCase().includes(ql) || (m.note || '').toLowerCase().includes(ql)
        );
      }
      // Sort: active first, then favorites, then router order
      const order = { local: 0, nous: 1, openrouter: 2, gemini: 3 };
      list.sort((a, b) => {
        const aa = a.id.toLowerCase() === modelState.active.toLowerCase() ? 0 : 1;
        const ba = b.id.toLowerCase() === modelState.active.toLowerCase() ? 0 : 1;
        if (aa !== ba) return aa - ba;
        const af = favSet.has(a.id.toLowerCase()) ? 0 : 1;
        const bf = favSet.has(b.id.toLowerCase()) ? 0 : 1;
        if (af !== bf) return af - bf;
        return (order[inferProvider(a)] ?? 9) - (order[inferProvider(b)] ?? 9);
      });
      return list;
    }

    function renderModal(preserveFocus = false) {
      const favSet = new Set(modelState.favorites.map((f) => f.toLowerCase()));
      const visible = buildVisibleList();
      const selStart = preserveFocus ? document.getElementById('nm-search-input')?.selectionStart : null;

      modal.innerHTML = `
        <div class="nocturne-modal nm-modal">
          <div class="nocturne-modal-head">
            <div>
              <h3>Model &amp; Thinking Effort</h3>
              <div class="nocturne-modal-sub">Active: <code>${escapeHtml(modelState.active)}</code> · Star ★ models to pin them across Mac, Linux &amp; iOS.</div>
            </div>
            <button type="button" class="icon-btn" id="nm-close">✕</button>
          </div>

          <div class="nm-effort-bar">
            <span class="nm-effort-label">THINKING EFFORT</span>
            <div class="nm-effort-seg">
              ${EFFORTS.map(([k, lbl]) => `
                <button type="button" class="nm-effort-btn ${modelState.thinking === k ? 'active' : ''}" data-effort="${k}">${lbl}</button>
              `).join('')}
            </div>
          </div>

          ${modelState.favorites.length ? `
            <div class="nm-fav-strip">
              <span class="nm-fav-label">★ FAVORITES</span>
              <div class="nm-fav-pills">
                ${modelState.favorites.map((f) => `
                  <button type="button" class="nm-fav-pill ${f.toLowerCase() === modelState.active.toLowerCase() ? 'active' : ''}" data-pick-model="${escapeHtml(f)}" title="${escapeHtml(f)}">
                    <span>★</span> ${escapeHtml(shortModelLabel(f))}
                  </button>
                `).join('')}
              </div>
            </div>
          ` : ''}

          <div class="nocturne-modal-toolbar">
            <input type="text" id="nm-search-input" class="nocturne-search" placeholder="Search all 400+ Nous Portal, Local GPU, OpenRouter &amp; Gemini models…" value="${escapeHtml(searchQ)}" />
            <div class="nocturne-chip-row">
              ${TABS.map(([k, lbl]) => {
                const count = k === 'favs' ? ` (${modelState.favorites.length})` : '';
                return `<button type="button" class="nocturne-chip ${filterTab === k ? 'active' : ''}" data-mtab="${k}">${lbl}${count}</button>`;
              }).join('')}
            </div>
          </div>

          ${feedbackMsg ? `<div class="nm-feedback ${feedbackErr ? 'err' : 'ok'}">${escapeHtml(feedbackMsg)}</div>` : ''}

          <div class="nocturne-modal-body nm-list-body">
            ${visible.length ? visible.map((m) => {
              const isActive = m.id.toLowerCase() === modelState.active.toLowerCase();
              const isFav = favSet.has(m.id.toLowerCase());
              const prov = inferProvider(m);
              const ctx = formatCtx(m.max_model_len);
              return `
                <div class="nm-row ${isActive ? 'active' : ''}" data-pick-model="${escapeHtml(m.id)}">
                  <div class="nm-row-main">
                    <div class="nm-row-top">
                      <span class="nm-dot nm-dot-${prov}"></span>
                      <span class="nm-row-name">${escapeHtml(shortModelLabel(m.id))}</span>
                      <span class="nm-badge nm-badge-${prov}">${prov.toUpperCase()}</span>
                      ${ctx ? `<span class="nm-ctx">${ctx}</span>` : ''}
                      ${isActive ? '<span class="nm-active-pill">ACTIVE</span>' : ''}
                    </div>
                    <div class="nm-row-sub">${escapeHtml(m.note || m.id)}</div>
                  </div>
                  <button type="button" class="nm-star-btn ${isFav ? 'starred' : ''}" data-star-model="${escapeHtml(m.id)}" title="${isFav ? 'Remove from Favorites' : 'Add to Favorites'}">${isFav ? '★' : '☆'}</button>
                </div>
              `;
            }).join('') : `<div class="nocturne-empty">No matching models. Try searching a different term (e.g. <code>claude</code>, <code>gpt</code>, <code>gemini</code>, <code>deepseek</code>, <code>glm</code>).</div>`}
          </div>

          <div class="nm-custom-foot">
            <input type="text" id="nm-custom-route" class="nocturne-search" placeholder="Custom route slug (e.g. nous/z-ai/glm-5.4 or openrouter/anthropic/claude-sonnet-4)" />
            <button type="button" class="btn-primary nocturne-sm" id="nm-custom-go">Route</button>
          </div>
        </div>
      `;

      modal.querySelector('#nm-close')?.addEventListener('click', () => modal.classList.add('hidden'));
      modal.onclick = (e) => { if (e.target === modal) modal.classList.add('hidden'); };

      const searchEl = modal.querySelector('#nm-search-input');
      if (searchEl) {
        if (preserveFocus) {
          searchEl.focus();
          if (typeof selStart === 'number') searchEl.setSelectionRange(selStart, selStart);
        }
        searchEl.addEventListener('input', (e) => {
          searchQ = e.target.value;
          if (searchTimer) clearTimeout(searchTimer);
          const q = searchQ.trim();
          if (!q) {
            searchResults = null;
            renderModal(true);
            return;
          }
          renderModal(true);
          searchTimer = setTimeout(async () => {
            try {
              const apiFn = window.apiFetch || fetch;
              const r = await apiFn(`/api/models?all=1&q=${encodeURIComponent(q)}`);
              if (r.ok) {
                const d = await r.json();
                if (searchQ.trim() === q && Array.isArray(d.models)) {
                  searchResults = d.models;
                  renderModal(true);
                }
              }
            } catch {}
          }, 220);
        });
        searchEl.addEventListener('keydown', (e) => {
          if (e.key === 'Escape') modal.classList.add('hidden');
          if (e.key === 'Enter' && visible.length) {
            e.preventDefault();
            handlePick(visible[0].id);
          }
        });
      }

      modal.querySelectorAll('[data-mtab]').forEach((b) => {
        b.addEventListener('click', () => {
          filterTab = b.dataset.mtab;
          renderModal(false);
        });
      });

      modal.querySelectorAll('[data-effort]').forEach((b) => {
        b.addEventListener('click', async () => {
          const lvl = b.dataset.effort;
          modelState.thinking = lvl;
          renderModal(false);
          const res = await switchModelLive(modelState.active, lvl);
          feedbackErr = !res.ok;
          feedbackMsg = res.ok ? `Thinking effort set to ${lvl}` : (res.error || 'Failed to set effort');
          // Sync composer thinking controls (compact effort pill + segmented buttons)
          document.querySelectorAll('#composer-think-seg .think-opt').forEach((opt) => {
            opt.classList.toggle('active', opt.dataset.think === lvl);
          });
          document.querySelectorAll('#composer-effort-popover [data-effort-pick]').forEach((opt) => {
            opt.classList.toggle('active', opt.dataset.effortPick === lvl);
          });
          const effLbl = document.getElementById('composer-effort-label');
          if (effLbl) {
            const map = { off: 'Off', low: 'Low', medium: 'Med', high: 'High', max: 'Max' };
            effLbl.textContent = map[lvl] || lvl;
          }
          renderModal(false);
        });
      });

      modal.querySelectorAll('[data-star-model]').forEach((btn) => {
        btn.addEventListener('click', async (e) => {
          e.stopPropagation();
          await toggleFavoriteLive(btn.dataset.starModel);
          renderModal(false);
        });
      });

      async function handlePick(id) {
        const res = await switchModelLive(id);
        if (res.ok) {
          modal.classList.add('hidden');
        } else {
          feedbackErr = true;
          feedbackMsg = res.error || 'Could not switch model';
          renderModal(false);
        }
      }

      modal.querySelectorAll('[data-pick-model]').forEach((el) => {
        el.addEventListener('click', (e) => {
          if (e.target.closest('[data-star-model]')) return;
          handlePick(el.dataset.pickModel);
        });
      });

      const customInp = modal.querySelector('#nm-custom-route');
      modal.querySelector('#nm-custom-go')?.addEventListener('click', () => {
        const slug = (customInp?.value || '').trim();
        if (slug) handlePick(slug);
      });
    }

    modal.classList.remove('hidden');
    renderModal(false);
    setTimeout(() => modal.querySelector('#nm-search-input')?.focus(), 20);
    refreshModelState(true).then(() => {
      if (!modal.classList.contains('hidden')) renderModal(false);
    });
  }

  function mountModelPickerButton() {
    const sel = document.getElementById('composer-model-select');
    const wrap = sel?.closest('.composer-model-wrap');
    if (!sel || !wrap || document.getElementById('nocturne-model-trigger')) return;

    sel.classList.add('nocturne-replaced');
    const btn = document.createElement('button');
    btn.type = 'button';
    btn.id = 'nocturne-model-trigger';
    btn.className = 'nm-trigger-btn';
    btn.addEventListener('click', () => openModelModal());
    wrap.appendChild(btn);

    // Keep synced when app.js updates select
    sel.addEventListener('change', () => {
      if (sel.value) {
        modelState.active = sel.value;
        updateModelTriggerPill();
      }
    });

    document.addEventListener('keydown', (e) => {
      if ((e.metaKey || e.ctrlKey) && !e.shiftKey && e.key.toLowerCase() === 'm') {
        e.preventDefault();
        const m = document.getElementById('nocturne-model-modal');
        if (m && !m.classList.contains('hidden')) {
          m.classList.add('hidden');
        } else {
          openModelModal();
        }
      }
    });
  }

  async function init() {
    mountStarterCards();
    mountSlashCommands();
    mountTopbarArtifactsButton();
    mountRouterSetupCard();
    mountModelPickerButton();

    // Await app.js config/boot before initial model & router state sync (no boot race, single poller)
    try {
      if (window.__modestyReady) {
        await window.__modestyReady;
      } else if (window.modestyDesktop?.getConfig) {
        await window.modestyDesktop.getConfig();
      }
    } catch {}

    if (window.StudioHost) {
      window.StudioHost.on?.('models:updated', (d) => applyModelsPayload(d));
      window.StudioHost.on?.('model:changed', (d) => {
        if (d?.active_model) modelState.active = d.active_model;
        if (d?.thinking_level) modelState.thinking = d.thinking_level;
        updateModelTriggerPill();
      });
      const cached = window.StudioHost.getLastModelsData?.();
      if (cached) {
        applyModelsPayload(cached);
      } else {
        await refreshModelState(true);
      }
    } else {
      await refreshModelState(true);
      setInterval(() => { if (!document.hidden) refreshModelState(false); }, 20000);
    }
  }

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', init);
  } else {
    init();
  }

  window.ModestyNocturne = { openArtifactModal, openSlashModal, openModelModal };
})();
