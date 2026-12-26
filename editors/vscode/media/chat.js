// @ts-check
// Chat view UI. Model output is untrusted: everything is built with DOM
// nodes and textContent, never innerHTML.
(function () {
  const vscode = acquireVsCodeApi();
  const $ = (id) => /** @type {any} */ (document.getElementById(id));
  const log = $('log');
  const welcome = $('welcome');
  const form = $('composer');
  const input = $('input');
  const send = $('send');
  const modelSelect = $('model');
  const ctxChip = $('ctx');
  const fitLine = $('fit');
  const modeBtn = $('mode');
  const suggest = $('suggest');
  const autoLabel = $('auto');
  const autoBox = $('autoBox');

  const SWITCH = '__switch_provider__';
  const MARK = { good: '✓', tight: '⚠', 'too-big': '✕', unknown: '?' };
  const PLACE = { gpu: 'GPU', split: 'GPU + CPU', cpu: 'CPU', unknown: '' };
  /** @type {Map<string, any>} */
  let fits = new Map();
  let recommended = /** @type {string | null} */ (null);
  let why = '';

  function renderFit() {
    const f = fits.get(modelSelect.value);
    if (!f) return void (fitLine.hidden = true);
    fitLine.hidden = false;
    const place = PLACE[f.placement] ? ' · ' + PLACE[f.placement] : '';
    const reason =
      f.name === recommended && why !== 'chosen by you' ? 'recommended: ' + why.split(':')[0] : 'chosen by you';
    fitLine.textContent = `${MARK[f.tier] || ''} ${f.reason.split(',')[0]}${place} · ${reason}`;
    fitLine.title = `${f.reason}
${reason}
Click for the hardware report.`;
    fitLine.className = 'fit ' + f.tier;
    modelSelect.title = f.reason;
  }

  let busy = false;
  let includeContext = true;
  let contextLabel = /** @type {string | null} */ (null);
  /** @type {{ body: HTMLElement, raw: string, queued: boolean, steps?: HTMLElement, thinking?: { box: HTMLDetailsElement, text: HTMLElement, started: number, done: boolean } } | null} */
  let current = null;
  const saved = vscode.getState() || {};
  let mode = saved.mode === 'agent' ? 'agent' : 'ask';
  /** @type {Map<string, HTMLElement>} approval cards by id */
  const cards = new Map();

  // ------------------------------------------------------------ helpers

  function el(tag, cls, text) {
    const e = document.createElement(tag);
    if (cls) e.className = cls;
    if (text !== undefined) e.textContent = text;
    return e;
  }

  function scrollDown() {
    log.scrollTop = log.scrollHeight;
  }

  function autosize() {
    input.style.height = 'auto';
    input.style.height = Math.min(input.scrollHeight, 200) + 'px';
  }

  function setBusy(b) {
    busy = b;
    for (const u of log.querySelectorAll('button.undo')) u.disabled = b;
    send.innerHTML = b ? '&#9632;' : '&#8593;';
    send.title = b ? 'Stop' : 'Send (Enter)';
    send.setAttribute('aria-label', b ? 'Stop' : 'Send');
    send.classList.toggle('stop', b);
  }

  function renderChip() {
    ctxChip.hidden = !contextLabel;
    ctxChip.textContent = (includeContext ? '\u{1F4CE} ' : '') + (contextLabel || '');
    ctxChip.setAttribute('aria-pressed', String(includeContext));
    ctxChip.classList.toggle('off', !includeContext);
  }

  function renderMode() {
    autoLabel.hidden = mode !== 'agent';
    for (const b of modeBtn.querySelectorAll('button')) {
      const on = b.dataset.mode === mode;
      b.classList.toggle('on', on);
      b.setAttribute('aria-pressed', String(on));
    }
    setPlaceholder();
  }

  // ------------------------------------------------------------ ghost text

  /** The suggested next message, shown in the empty box; Tab takes it. */
  let ghost = '';

  function setPlaceholder() {
    input.classList.toggle('ghost', !!ghost);
    input.placeholder = ghost
      ? `${ghost}   (Tab)`
      : mode === 'agent'
        ? 'Tell CodeBapu what to change… (@ to mention)'
        : 'Ask CodeBapu… (@ to mention)';
  }

  function setGhost(text) {
    ghost = text || '';
    setPlaceholder();
  }

  // ------------------------------------------------------------ mentions

  const SPECIAL = [
    { value: 'workspace', hint: 'search the whole project' },
    { value: 'tabs', hint: 'attach every open tab' },
    { value: 'problems', hint: 'errors and warnings' },
    { value: 'diff', hint: 'your uncommitted changes' },
  ];
  /** @type {{ query: string, items: { name: string, kind: string, path: string }[] }} */
  let symbolResults = { query: '', items: [] };
  let symbolAsked = '';
  /** @type {string[] | null} */
  let files = null;
  let filesAt = 0;
  /** @type {{ value: string, hint?: string }[]} */
  let options = [];
  let active = 0;

  /** The "@word" being typed at the caret, if any. */
  function mentionAtCaret() {
    const before = input.value.slice(0, input.selectionStart);
    const m = before.match(/(?:^|\s)@([^\s@]*)$/);
    return m ? { query: m[1], start: before.length - m[1].length - 1 } : null;
  }

  function rank(query) {
    const q = query.toLowerCase();
    const scored = [];
    for (const f of files || []) {
      const lower = f.toLowerCase();
      const base = lower.slice(lower.lastIndexOf('/') + 1);
      let score = -1;
      if (!q) score = 1;
      else if (base.startsWith(q)) score = 4;
      else if (base.includes(q)) score = 3;
      else if (lower.includes(q)) score = 2;
      if (score >= 0) scored.push({ f, score });
    }
    scored.sort((a, b) => b.score - a.score || a.f.length - b.f.length);
    return scored.slice(0, 8).map((x) => ({ value: x.f }));
  }

  function updateSuggest() {
    const m = mentionAtCaret();
    if (!m) return closeSuggest();
    if (!files || Date.now() - filesAt > 30000) {
      filesAt = Date.now();
      vscode.postMessage({ type: 'files' });
    }
    const q = m.query.toLowerCase();
    // Symbols from the language servers, once two letters are typed.
    const symQuery = m.query.replace(/^sym:/, '');
    if (symQuery.length >= 2 && symQuery !== symbolAsked) {
      symbolAsked = symQuery;
      vscode.postMessage({ type: 'symbols', query: symQuery });
    }
    const symbols = symbolResults.query && symQuery.toLowerCase().startsWith(symbolResults.query.toLowerCase())
      ? symbolResults.items
          .filter((s) => s.name.toLowerCase().includes(symQuery.toLowerCase()))
          .map((s) => ({ value: 'sym:' + s.name, hint: `${s.kind} in ${s.path}` }))
      : [];
    options = [...SPECIAL.filter((s) => s.value.startsWith(q)), ...symbols.slice(0, 4), ...rank(m.query)].slice(0, 12);
    if (!options.length) return closeSuggest();
    active = Math.min(active, options.length - 1);
    suggest.textContent = '';
    options.forEach((o, i) => {
      const li = el('li', i === active ? 'active' : '');
      li.setAttribute('role', 'option');
      li.setAttribute('aria-selected', String(i === active));
      li.append(el('span', 'value', '@' + o.value));
      if (o.hint) li.append(el('span', 'hint', o.hint));
      li.addEventListener('mousedown', (e) => {
        e.preventDefault();
        pick(i);
      });
      suggest.append(li);
    });
    suggest.hidden = false;
  }

  function closeSuggest() {
    suggest.hidden = true;
    active = 0;
  }

  function pick(i) {
    const m = mentionAtCaret();
    const o = options[i];
    if (!m || !o) return closeSuggest();
    const caret = input.selectionStart;
    const insert = '@' + o.value + ' ';
    input.value = input.value.slice(0, m.start) + insert + input.value.slice(caret);
    const pos = m.start + insert.length;
    input.setSelectionRange(pos, pos);
    closeSuggest();
    autosize();
    input.focus();
  }

  // ------------------------------------------------------------ agent steps

  function steps() {
    if (!current) return null;
    if (!current.steps) {
      current.steps = el('ol', 'steps');
      current.body.before(current.steps);
    }
    return current.steps;
  }

  function addStep(ev) {
    const list = steps();
    if (!list) return;
    if (ev.kind === 'toolStart') {
      const li = el('li', 'step running');
      li.dataset.label = ev.label;
      li.append(el('span', 'mark', '\u2026'), el('span', 'label', ev.label));
      list.append(li);
    } else if (ev.kind === 'toolEnd') {
      const open = [...list.querySelectorAll('li.step.running')].reverse().find((n) => n.dataset.label === ev.label);
      const li = open || el('li', 'step');
      if (!open) {
        li.append(el('span', 'mark'), el('span', 'label', ev.label));
        list.append(li);
      }
      li.className = 'step ' + (ev.ok ? 'ok' : 'failed');
      li.querySelector('.mark').textContent = ev.ok ? '\u2713' : '\u2715';
      if (ev.summary) li.append(el('span', 'summary', ev.summary));
    } else if (ev.kind === 'text' && ev.text) {
      list.append(el('li', 'step thought', ev.text.length > 400 ? ev.text.slice(0, 400) + '\u2026' : ev.text));
    }
    scrollDown();
  }

  function addApproval(m) {
    const list = steps();
    if (!list) return;
    const card = el('li', 'approval');
    card.dataset.kind = m.kind;
    if (m.kind === 'edit') {
      const title = el('div', 'title');
      title.append(el('strong', undefined, m.created ? 'Create ' : 'Edit '), el('code', undefined, m.path));
      title.append(el('span', 'delta', ` +${m.added} \u2212${m.removed}`));
      card.append(title);
    } else {
      card.append(el('div', 'title', 'Run this command?'));
      const pre = el('pre');
      pre.append(el('code', undefined, m.command));
      card.append(pre);
      if (m.prefixes && m.prefixes.length) {
        card.append(el('div', 'hint', `Always allow adds: ${m.prefixes.join(', ')}`));
      }
    }
    const actions = el('div', 'actions');
    const button = (label, cls, fn) => {
      const b = el('button', cls, label);
      b.type = 'button';
      b.addEventListener('click', fn);
      actions.append(b);
      return b;
    };
    const answer = (approved, always) => vscode.postMessage({ type: 'approve', id: m.id, approved, always });
    button(m.kind === 'edit' ? 'Apply' : 'Run', 'primary', () => answer(true));
    if (m.kind === 'command' && m.prefixes && m.prefixes.length) {
      const list = m.prefixes.join(', ');
      const always = button('Always allow', 'secondary', () => answer(true, true));
      always.title = `Run it, and from now on run commands starting with ${list} in this workspace without asking`;
    }
    button(m.kind === 'edit' ? 'Reject' : 'Skip', 'secondary', () => answer(false));
    if (m.kind === 'edit') button('View diff', 'ghost', () => vscode.postMessage({ type: 'showDiff', id: m.id }));
    card.append(actions);
    list.append(card);
    cards.set(m.id, card);
    actions.querySelector('button')?.focus();
    scrollDown();
  }

  function addAutoApplied(m) {
    const list = steps();
    if (!list) return;
    const card = el('li', 'approval auto-applied');
    const title = el('div', 'title');
    title.append(el('strong', undefined, m.created ? 'Created ' : 'Edited '), el('code', undefined, m.path));
    title.append(el('span', 'delta', ` +${m.added} −${m.removed}`));
    card.append(title);
    if (m.error) {
      card.append(el('div', 'outcome failed', 'Could not apply: ' + m.error));
    } else {
      const actions = el('div', 'actions');
      const diff = el('button', 'ghost', 'View diff');
      diff.type = 'button';
      diff.addEventListener('click', () => vscode.postMessage({ type: 'showDiff', id: m.id }));
      const undo = el('button', 'secondary undo', 'Undo');
      undo.type = 'button';
      undo.disabled = busy;
      undo.title = 'Restore the file as it was before this edit';
      undo.addEventListener('click', () => vscode.postMessage({ type: 'undo', id: m.id }));
      actions.append(diff, undo);
      card.append(actions, el('div', 'outcome muted', 'Applied automatically'));
    }
    list.append(card);
    cards.set(m.id, card);
    scrollDown();
  }

  function settleApproval(id, text, cls) {
    const card = cards.get(id);
    if (!card) return;
    card.querySelector('.actions')?.remove();
    card.querySelector('.outcome')?.remove();
    card.append(el('div', 'outcome ' + cls, text));
  }

  // ------------------------------------------------------------ markdown

  function inline(parent, text) {
    for (const part of text.split(/(`[^`\n]+`|\*\*[^*\n]+\*\*)/g)) {
      if (!part) continue;
      if (part.startsWith('`') && part.endsWith('`') && part.length > 1) {
        parent.append(el('code', undefined, part.slice(1, -1)));
      } else if (part.startsWith('**') && part.endsWith('**') && part.length > 3) {
        parent.append(el('strong', undefined, part.slice(2, -2)));
      } else {
        parent.append(document.createTextNode(part));
      }
    }
  }

  function codeBlock(code, lang) {
    const wrap = el('div', 'code');
    const bar = el('div', 'code-bar');
    bar.append(el('span', 'lang', lang || 'text'));
    const copy = el('button', 'ghost', 'Copy');
    copy.type = 'button';
    copy.addEventListener('click', () => {
      vscode.postMessage({ type: 'copy', code });
      copy.textContent = 'Copied';
      setTimeout(() => (copy.textContent = 'Copy'), 1200);
    });
    const insert = el('button', 'ghost', 'Insert');
    insert.type = 'button';
    insert.title = 'Insert at the cursor in the editor';
    insert.addEventListener('click', () => vscode.postMessage({ type: 'insert', code }));
    bar.append(copy, insert);
    const pre = el('pre');
    pre.append(el('code', undefined, code));
    wrap.append(bar, pre);
    return wrap;
  }

  function renderMarkdown(target, src) {
    target.textContent = '';
    const lines = src.split('\n');
    let para = [];
    /** @type {{ ordered: boolean, node: HTMLElement } | null} */
    let list = null;
    const flush = () => {
      if (para.length) {
        const p = el('p');
        inline(p, para.join('\n'));
        target.append(p);
        para = [];
      }
    };
    for (let i = 0; i < lines.length; i++) {
      const line = lines[i];
      const fence = line.match(/^\s*```\s*([\w+#.-]*)/);
      if (fence) {
        flush();
        list = null;
        const code = [];
        for (i++; i < lines.length && !/^\s*```\s*$/.test(lines[i]); i++) code.push(lines[i]);
        target.append(codeBlock(code.join('\n'), fence[1]));
        continue;
      }
      const heading = line.match(/^(#{1,4})\s+(.*)/);
      if (heading) {
        flush();
        list = null;
        const h = el('h' + Math.min(heading[1].length + 2, 6));
        inline(h, heading[2]);
        target.append(h);
        continue;
      }
      const item = line.match(/^\s*(?:[-*+]|(\d+)[.)])\s+(.*)/);
      if (item) {
        flush();
        const ordered = !!item[1];
        if (!list || list.ordered !== ordered) {
          list = { ordered, node: el(ordered ? 'ol' : 'ul') };
          target.append(list.node);
        }
        const li = el('li');
        inline(li, item[2]);
        list.node.append(li);
        continue;
      }
      if (!line.trim()) {
        flush();
        list = null;
        continue;
      }
      list = null;
      para.push(line);
    }
    flush();
  }

  // ------------------------------------------------------------ messages

  function addUser(text, label, agent) {
    welcome.hidden = true;
    const turn = el('div', 'turn user');
    turn.append(el('div', 'who', agent ? 'You \u00b7 Agent' : 'You'));
    const body = el('div', 'body', text);
    turn.append(body);
    const attached = el('div', 'attached', label ? '\u{1F4CE} ' + label : '');
    attached.hidden = !label;
    turn.append(attached);
    log.append(turn);
  }

  function addAssistant() {
    const turn = el('div', 'turn assistant');
    turn.append(el('div', 'who', 'CodeBapu'));
    const body = el('div', 'body md');
    body.append(el('span', 'typing', '…'));
    turn.append(body);
    log.append(turn);
    scrollDown();
    return { body, raw: '', queued: false };
  }

  /** The model's reasoning, shown collapsible above its answer. */
  function addThinking(text) {
    if (!current) return;
    if (!current.thinking) {
      const box = /** @type {HTMLDetailsElement} */ (el('details', 'thinking'));
      box.append(el('summary', undefined, 'Thinking…'));
      const body = el('div', 'thought');
      box.append(body);
      (current.steps || current.body).before(box);
      current.thinking = { box, text: body, started: Date.now(), done: false };
    }
    current.thinking.text.textContent += text;
    if (current.thinking.box.open) current.thinking.text.scrollTop = current.thinking.text.scrollHeight;
  }

  function finishThinking() {
    const t = current && current.thinking;
    if (!t || t.done) return;
    t.done = true;
    const s = Math.max(1, Math.round((Date.now() - t.started) / 1000));
    t.box.querySelector('summary').textContent = `Thought for ${s} s`;
  }

  function rerender() {
    if (!current || current.queued) return;
    current.queued = true;
    const target = current;
    requestAnimationFrame(() => {
      target.queued = false;
      const nearBottom = log.scrollHeight - log.scrollTop - log.clientHeight < 40;
      renderMarkdown(target.body, target.raw);
      if (nearBottom) scrollDown();
    });
  }

  function note(cls, text) {
    log.append(el('div', 'note ' + cls, text));
    scrollDown();
  }

  /** A note with buttons; each sends a setup action to the extension. */
  function actionNote(cls, text, actions) {
    const box = el('div', 'note ' + cls, text);
    const row = el('div', 'actions');
    for (const [label, action] of actions) {
      const b = el('button', 'secondary', label);
      b.type = 'button';
      b.addEventListener('click', () => vscode.postMessage({ type: 'setupAction', action }));
      row.append(b);
    }
    box.append(row);
    log.append(box);
    scrollDown();
  }

  const setupBox = $('setup');

  /** First run: what is missing, and one button that fixes it. */
  function renderSetup(m) {
    setupBox.textContent = '';
    setupBox.hidden = !m.show;
    if (!m.show) return;
    // The card explains the missing server; a raw connection error under it only repeats that.
    for (const n of log.querySelectorAll('.note.error')) if (/could not reach/.test(n.textContent)) n.remove();
    const title = !m.ollama ? (m.installed ? 'Ollama is not running' : 'One step left: install Ollama') : 'Download a model to start';
    setupBox.append(el('h3', '', title));
    const chat = m.missing.find((p) => p.role === 'chat');
    const body = !m.ollama
      ? m.installed
        ? 'CodeBapu runs models on this machine through Ollama. Start it, and CodeBapu downloads the models that fit.'
        : 'CodeBapu runs models on this machine through Ollama (free). Set up installs it and downloads models that fit'
      : `CodeBapu picked models for this machine${m.machine ? ' (' + m.machine + ')' : ''}: ` +
        m.missing.map((p) => `${p.model} for ${p.role} (${p.size})`).join(', ') + '.';
    setupBox.append(el('p', '', !m.ollama && !m.installed && m.machine ? `${body} (${m.machine}).` : body));
    const row = el('div', 'actions');
    const primary = el('button', 'primary', !m.ollama ? (m.installed ? 'Start Ollama and set up' : 'Set up local models') : `Download ${chat ? chat.model : 'models'}`);
    primary.type = 'button';
    primary.addEventListener('click', () => vscode.postMessage({ type: 'setupAction', action: 'setup' }));
    row.append(primary);
    for (const [label, action] of [['Try NVIDIA cloud now', 'nvidia'], ['Setup guide', 'guide']]) {
      const b = el('button', 'secondary', label);
      b.type = 'button';
      b.addEventListener('click', () => vscode.postMessage({ type: 'setupAction', action }));
      row.append(b);
    }
    setupBox.append(row);
    setupBox.append(el('p', 'hint', 'Nothing leaves this machine with local models. The NVIDIA option sends chats to NVIDIA with your own free API key, and works while models download.'));
  }

  // ------------------------------------------------------------ events

  form.addEventListener('submit', (e) => {
    e.preventDefault();
    if (busy) return vscode.postMessage({ type: 'stop' });
    const text = input.value.trim();
    if (!text) return;
    input.value = '';
    autosize();
    closeSuggest();
    vscode.postMessage({ type: 'send', text, includeContext: includeContext && !!contextLabel, mode });
  });

  input.addEventListener('keydown', (e) => {
    if (!suggest.hidden) {
      if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
        e.preventDefault();
        active = (active + (e.key === 'ArrowDown' ? 1 : options.length - 1)) % options.length;
        return updateSuggest();
      }
      if ((e.key === 'Enter' || e.key === 'Tab') && !e.isComposing) {
        e.preventDefault();
        return pick(active);
      }
      if (e.key === 'Escape') {
        e.preventDefault();
        return closeSuggest();
      }
    }
    if (ghost && !input.value && (e.key === 'Tab' || e.key === 'ArrowRight') && !e.shiftKey) {
      e.preventDefault();
      input.value = ghost;
      setGhost('');
      autosize();
      return;
    }
    if (ghost && e.key === 'Escape' && !input.value) {
      e.preventDefault();
      return setGhost('');
    }
    if (e.key === 'Enter' && !e.shiftKey && !e.isComposing) {
      e.preventDefault();
      form.requestSubmit();
    }
  });
  input.addEventListener('input', () => {
    autosize();
    updateSuggest();
  });
  input.addEventListener('click', updateSuggest);
  input.addEventListener('blur', () => setTimeout(closeSuggest, 100));

  autoBox.addEventListener('change', () => vscode.postMessage({ type: 'setAutoApprove', value: autoBox.checked }));

  modeBtn.addEventListener('click', (e) => {
    const b = /** @type {HTMLElement} */ (e.target).closest('button');
    if (!b) return;
    mode = b.dataset.mode === 'agent' ? 'agent' : 'ask';
    vscode.setState({ ...(vscode.getState() || {}), mode });
    renderMode();
    vscode.postMessage({ type: 'mode', mode });
    input.focus();
  });

  ctxChip.addEventListener('click', () => {
    includeContext = !includeContext;
    renderChip();
  });

  let selected = '';
  modelSelect.addEventListener('change', () => {
    if (modelSelect.value === SWITCH) {
      modelSelect.value = selected;
      return vscode.postMessage({ type: 'switchProvider' });
    }
    const name = modelSelect.value;
    selected = name;
    vscode.postMessage({ type: 'setModel', name, recommended: name === recommended });
    const f = fits.get(name);
    if (f && (f.tier === 'tight' || f.tier === 'too-big')) {
      note(f.tier === 'too-big' ? 'error' : 'warn', `${name} ${f.reason}. It may be slow or fail to load; ${recommended ?? 'a smaller model'} is the best fit for this machine.`);
    }
  });

  fitLine.addEventListener('click', () => vscode.postMessage({ type: 'hardwareReport' }));

  window.addEventListener('message', (e) => {
    const m = e.data;
    switch (m.type) {
      case 'models': {
        modelSelect.textContent = '';
        fits = new Map(m.models.map((f) => [f.name, f]));
        recommended = m.recommended;
        why = m.why || '';
        for (const f of m.models) {
          const star = f.name === m.recommended ? ' ★' : '';
          modelSelect.append(new Option(`${MARK[f.tier] || ''} ${f.name}${star}`, f.name, false, f.name === m.current));
        }
        if (m.current && !fits.has(m.current)) {
          modelSelect.append(new Option(m.current, m.current, true, true));
        }
        modelSelect.append(new Option('⇄ Switch provider (local / cloud)…', SWITCH));
        selected = modelSelect.value;
        modelSelect.hidden = modelSelect.options.length < 2;
        renderFit();
        if (m.error) note('error', m.error);
        break;
      }
      case 'setup':
        renderSetup(m);
        break;
      case 'advice':
        actionNote(m.level || 'warn', m.text, m.actions || []);
        break;
      case 'context':
        contextLabel = m.label;
        renderChip();
        break;
      case 'suggestion':
        if (!busy) setGhost(m.text);
        else setGhost('');
        break;
      case 'start':
        setGhost('');
        addUser(m.text, m.contextLabel, m.agent);
        current = addAssistant();
        setBusy(true);
        break;
      case 'attached': {
        const turns = log.querySelectorAll('.turn.user');
        const last = turns[turns.length - 1]?.querySelector('.attached');
        if (last) {
          last.textContent = '\u{1F4CE} ' + m.label;
          last.hidden = false;
        }
        break;
      }
      case 'symbols':
        symbolResults = { query: m.query, items: m.items };
        if (mentionAtCaret()) updateSuggest();
        break;
      case 'usage': {
        const turns = log.querySelectorAll('.turn.assistant');
        const turn = turns[turns.length - 1];
        if (!turn) break;
        const ctx = m.contextLength || (fits.get(modelSelect.value) || {}).contextLength;
        const k = (n) => (n >= 1000 ? (n / 1000).toFixed(1).replace(/\.0$/, '') + 'k' : String(n));
        let text = `${k(m.promptTokens)} in \u00b7 ${k(m.completionTokens)} out tokens`;
        if (ctx) text += ` \u00b7 ${Math.round((100 * (m.promptTokens + m.completionTokens)) / ctx)}% of ${k(ctx)} context`;
        const line = el('div', 'usage', text);
        if (ctx && m.promptTokens + m.completionTokens > 0.85 * ctx) {
          line.classList.add('full');
          line.textContent += ' \u2014 nearly full: older messages may be cut. Start a new chat, or raise codebapu.contextLength.';
        }
        turn.querySelector('.usage')?.remove();
        turn.append(line);
        break;
      }
      case 'files':
        files = m.files;
        if (!suggest.hidden || mentionAtCaret()) updateSuggest();
        break;
      case 'step':
        addStep(m.event);
        break;
      case 'approval':
        addApproval(m);
        break;
      case 'approvalDone':
        {
          const edit = cards.get(m.id)?.dataset.kind === 'edit';
          const text = m.approved ? (edit ? 'Applied' : 'Ran') : edit ? 'Rejected' : 'Skipped';
          settleApproval(m.id, text, m.approved ? 'ok' : 'muted');
        }
        break;
      case 'runSummary': {
        const card = el('div', 'approval run-summary');
        const n = m.files.length;
        card.append(el('div', 'title', `The agent changed ${n} file${n === 1 ? '' : 's'}`));
        const list = el('ul', 'files');
        for (const f of m.files) {
          const li = el('li');
          li.append(el('code', undefined, f.path), el('span', 'delta', ` ${f.created ? 'new, ' : ''}+${f.added} \u2212${f.removed}`));
          list.append(li);
        }
        card.append(list);
        const actions = el('div', 'actions');
        const review = el('button', 'primary', 'Review all changes');
        review.type = 'button';
        review.addEventListener('click', () => vscode.postMessage({ type: 'reviewRun', id: m.id }));
        const undo = el('button', 'secondary undo', 'Undo all');
        undo.type = 'button';
        undo.title = 'Restore every file this run changed';
        undo.addEventListener('click', () => vscode.postMessage({ type: 'undoRun', id: m.id }));
        actions.append(review, undo);
        card.append(actions);
        log.append(card);
        cards.set(m.id, card);
        scrollDown();
        break;
      }
      case 'runUndone': {
        const card = cards.get(m.id);
        if (!card) break;
        card.querySelector('.undo')?.remove();
        card.querySelector('.outcome')?.remove();
        card.append(el('div', 'outcome ' + (m.error ? 'failed' : 'muted'), m.error ? 'Partly undone: ' + m.error : 'All changes undone'));
        for (const u of log.querySelectorAll('.auto-applied .undo')) u.remove();
        break;
      }
      case 'autoApplied':
        addAutoApplied(m);
        break;
      case 'undone': {
        const card = cards.get(m.id);
        if (!card) break;
        card.querySelector('.outcome')?.remove();
        if (!m.error) card.querySelector('.undo')?.remove();
        card.append(el('div', 'outcome ' + (m.error ? 'failed' : 'muted'), m.error ? 'Not undone: ' + m.error : 'Undone'));
        break;
      }
      case 'settings':
        autoBox.checked = !!m.autoApproveEdits;
        break;
      case 'approvalFailed':
        settleApproval(m.id, 'Could not apply: ' + m.text, 'failed');
        break;
      case 'thinking':
        addThinking(m.text);
        break;
      case 'delta':
        finishThinking();
        if (current) {
          current.raw += m.text;
          rerender();
        }
        break;
      case 'done':
        finishThinking();
        if (current) {
          if (current.raw) renderMarkdown(current.body, current.raw);
          else if (current.steps) current.body.remove();
          else current.body.closest('.turn')?.remove();
        }
        if (m.finishReason === 'cancelled') note('muted', 'Stopped.');
        current = null;
        setBusy(false);
        break;
      case 'error':
        if (!current && !setupBox.hidden && /could not reach/.test(m.text)) break;
        if (current && !current.raw) {
          if (current.steps) current.body.remove();
          else current.body.closest('.turn')?.remove();
        }
        note('error', m.text);
        current = null;
        setBusy(false);
        break;
      case 'cleared':
        setGhost('');
        for (const n of [...log.children]) if (n !== welcome) n.remove();
        welcome.hidden = false;
        current = null;
        setBusy(false);
        input.focus();
        break;
      case 'restore':
        // A saved conversation: draw it as it looked.
        for (const n of [...log.children]) if (n !== welcome) n.remove();
        current = null;
        setBusy(false);
        welcome.hidden = m.messages.length > 0;
        for (const msg of m.messages) {
          if (msg.role === 'user') {
            addUser(msg.text, msg.contextLabel);
          } else if (msg.role === 'assistant') {
            renderMarkdown(addAssistant().body, msg.text);
          }
        }
        scrollDown();
        break;
    }
  });

  renderChip();
  renderMode();
  if (mode === 'agent') vscode.postMessage({ type: 'mode', mode });
  autosize();
  vscode.postMessage({ type: 'ready' });
})();
