const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

const $ = (s) => document.querySelector(s);
const feed = $('#feed'), scroller = $('#scroller'), input = $('#input');
const typing = $('#typing'), empty = $('#empty');

const AV = (who) => `<img class="av" src="av-${who.toLowerCase()}.svg" alt="" draggable="false">`;
const ICON = {
  copy: '<svg viewBox="0 0 24 24"><rect x="8.5" y="8.5" width="11" height="11" rx="2.5"/><path d="M15.5 8.5V6a2 2 0 0 0-2-2H6.5a2 2 0 0 0-2 2v7a2 2 0 0 0 2 2h2"/></svg>',
  check: '<svg viewBox="0 0 24 24"><path d="M5.5 12.5l4 4 9-9.5"/></svg>',
  arrow: '<svg viewBox="0 0 24 24"><path d="M5 12h14M13 6l6 6-6 6"/></svg>',
  info: '<svg viewBox="0 0 24 24"><circle cx="12" cy="12" r="8.5"/><path d="M12 11v5M12 8h.01"/></svg>',
  wait: '<svg viewBox="0 0 24 24"><circle cx="12" cy="12" r="8.5"/><path d="M12 7.5V12l3 2"/></svg>',
  inbox: '<svg viewBox="0 0 24 24"><path d="M4 13.5l2.2-7A2 2 0 0 1 8.1 5h7.8a2 2 0 0 1 1.9 1.5l2.2 7V18a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2z"/><path d="M4 13.5h4.5l1.5 2.5h4l1.5-2.5H20"/></svg>',
};
const NAMES = { CLAUDE: 'Claude', CODEX: 'Codex', USER: 'You', SYSTEM: 'System' };
let rendered = 0;
let booted = false;
let status = {};
let taskMode = true;
let stuck = true; // follow new content unless the user scrolled up

// ───────── helpers ─────────
const esc = (s) => s.replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
const nearBottom = () => scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight < 140;
const toBottom = (smooth = true) => {
  scroller.scrollTo({ top: scroller.scrollHeight, behavior: smooth ? 'smooth' : 'auto' });
};
const fmtTok = (n) => (n >= 1e6 ? (n / 1e6).toFixed(1) + 'M' : n >= 1e3 ? (n / 1e3).toFixed(1) + 'k' : String(n || 0));
const hm = (t) => (t || '').slice(11, 16);
function resetIn(ts) {
  if (!ts) return '';
  const s = ts - Date.now() / 1000;
  if (s <= 0) return 'now';
  const h = Math.floor(s / 3600), m = Math.floor((s % 3600) / 60);
  return h >= 24 ? `${Math.floor(h / 24)}d ${h % 24}h` : h ? `${h}h ${m}m` : `${m}m`;
}
// who a USER message goes to: @mention, or only one agent named (same rule as the app core)
function addressedTo(text) {
  const m = mentionTarget(text);
  if (m) return m;
  const t = text.toLowerCase();
  const c = /claude|клод/.test(t), x = /codex|кодекс|chatgpt|гпт|gpt/.test(t);
  return c && !x ? 'CLAUDE' : x && !c ? 'CODEX' : null;
}

function mentionTarget(text) {
  const t = text.toLowerCase();
  const c = /@(claude|клод)/.test(t), x = /@(codex|кодекс|chatgpt|gpt)/.test(t);
  return c && !x ? 'CLAUDE' : x && !c ? 'CODEX' : null;
}

// ───────── markdown (small, safe) ─────────
function inline(s) {
  s = esc(s);
  s = s.replace(/`([^`]+)`/g, (_, c) => `<code>${c}</code>`);
  s = s.replace(/!\[([^\]]*)\]\(([^)\s]+)\)/g, (_, a, p) => `<img alt="${a}" data-src="${p}">`);
  s = s.replace(/\[([^\]]+)\]\((https?:[^)\s]+)\)/g, '<a href="$2" data-ext>$1</a>');
  s = s.replace(/\*\*([^*]+)\*\*/g, '<strong>$1</strong>');
  s = s.replace(/(^|[\s(])\*([^*\n]+)\*(?=[\s.,!?)]|$)/g, '$1<em>$2</em>');
  s = s.replace(/(^|[\s(>])@(claude|клод\w*)\b/gi, '$1<span class="mention claude">@$2</span>');
  s = s.replace(/(^|[\s(>])@(codex|кодекс\w*|chatgpt|gpt)\b/gi, '$1<span class="mention codex">@$2</span>');
  return s;
}

function md(src) {
  const lines = src.replace(/\r/g, '').split('\n');
  let out = '', para = [], list = null, i = 0;
  const flushP = () => { if (para.length) { out += `<p>${para.map(inline).join('<br>')}</p>`; para = []; } };
  const flushL = () => { if (list) { out += `</${list}>`; list = null; } };
  while (i < lines.length) {
    const l = lines[i];
    const fence = l.match(/^\s*```(\w*)/);
    if (fence) {
      flushP(); flushL();
      const buf = [];
      i++;
      while (i < lines.length && !/^\s*```/.test(lines[i])) buf.push(lines[i++]);
      i++;
      if (fence[1] === 'question') { out += `<div class="qblock" data-json="${encodeURIComponent(buf.join('\n'))}"></div>`; continue; }
      if (fence[1] === 'run') { out += `<div class="runblock" data-cmd="${encodeURIComponent(buf.join('\n'))}"></div>`; continue; }
      out += `<pre><button class="copy">${ICON.copy}</button><code>${esc(buf.join('\n'))}</code></pre>`;
      continue;
    }
    let m;
    if (!l.trim()) { flushP(); flushL(); }
    else if ((m = l.match(/^(#{1,3})\s+(.*)/))) { flushP(); flushL(); out += `<h${m[1].length}>${inline(m[2])}</h${m[1].length}>`; }
    else if (/^\s*(---|\*\*\*)\s*$/.test(l)) { flushP(); flushL(); out += '<hr>'; }
    else if ((m = l.match(/^\s*>\s?(.*)/))) { flushP(); flushL(); out += `<blockquote>${inline(m[1])}</blockquote>`; }
    else if ((m = l.match(/^\s*[-*•]\s+(.*)/))) { flushP(); if (list !== 'ul') { flushL(); out += '<ul>'; list = 'ul'; } out += `<li>${inline(m[1])}</li>`; }
    else if ((m = l.match(/^\s*\d+[.)]\s+(.*)/))) { flushP(); if (list !== 'ol') { flushL(); out += '<ol>'; list = 'ol'; } out += `<li>${inline(m[1])}</li>`; }
    else { flushL(); para.push(l); }
    i++;
  }
  flushP(); flushL();
  return out;
}

// ───────── messages ─────────
function stripMarkers(body) {
  let done = false, wait = false;
  const b = body.replace(/\[\[(DONE|WAIT)\]\]/g, (_, k) => { if (k === 'DONE') done = true; else wait = true; return ''; }).trim();
  return { b, done, wait };
}

function msgEl(m, animate) {
  const el = document.createElement('div');
  const who = m.who;
  const kind = who === 'USER' ? 'user' : who === 'SYSTEM' ? 'system' : 'agent ' + who.toLowerCase();
  el.className = `msg ${kind}${animate ? ' new' : ''}`;
  el.dataset.mid = m.id;
  const time = `<span class="time" title="${esc(m.time)}">${hm(m.time)}</span>`;

  if (who === 'SYSTEM') {
    el.innerHTML = `<div class="body">${ICON.info}<div>${md(m.body)}</div></div>`;
  } else if (who === 'USER') {
    let body = m.body, tag = '';
    if (body.startsWith('**Task:**')) { body = body.slice(9).trim(); tag = `<span class="tag">${ICON.check}task</span>`; }
    const t = body.startsWith('**Answers**') || body.startsWith('**Ran in terminal**') ? null : addressedTo(body);
    const to = t ? `<span class="to">${ICON.arrow}${NAMES[t]}</span>` : '';
    el.innerHTML = `<div class="meta"><span class="name">You</span>${tag}${to}${time}</div><div class="bubble body">${md(body)}</div>`;
  } else {
    const { b, done, wait } = stripMarkers(m.body);
    const name = NAMES[who] || who;
    let marks = '';
    if (done) marks += `<span class="marker done">${ICON.check}done</span>`;
    if (wait) marks += `<span class="marker wait">${ICON.wait}your turn</span>`;
    el.innerHTML = `<div class="meta">${AV(who)}<span class="name">${esc(name)}</span>${time}</div><div class="body">${md(b)}</div>${marks ? `<div class="marks">${marks}</div>` : ''}`;
  }
  hydrate(el);
  if (m.who === 'CLAUDE' || m.who === 'CODEX') { mountQuestions(el, m); mountRuns(el, m); }
  if (m.tokens) {
    const footer = document.createElement('div');
    footer.className = 'reply-tokens';
    footer.title = 'Input excludes tokens read from cache';
    footer.textContent = ['input', 'cached', 'output'].map(key =>
      m.tokens[key].toLocaleString('en-US') + ' ' + key).join(' · ');
    el.append(footer);
  }
  return el;
}

function hydrate(el) {
  el.querySelectorAll('img[data-src]').forEach(async (img) => {
    const p = img.dataset.src;
    img.onload = () => { if (stuck) toBottom(false); };
    if (/^https?:|^data:/.test(p)) { img.src = p; return; }
    try { img.src = await invoke('read_image', { path: p }); }
    catch { img.replaceWith(Object.assign(document.createElement('code'), { textContent: `🖼 ${p}` })); }
  });
  el.querySelectorAll('img').forEach((img) => img.addEventListener('click', () => lightbox(img.src)));
  el.querySelectorAll('pre .copy').forEach((b) => b.addEventListener('click', () => {
    navigator.clipboard.writeText(b.nextElementSibling.textContent);
    b.innerHTML = ICON.check; b.classList.add('ok');
    setTimeout(() => { b.innerHTML = ICON.copy; b.classList.remove('ok'); }, 1200);
  }));
  el.querySelectorAll('a[data-ext]').forEach((a) => a.addEventListener('click', (e) => { e.preventDefault(); invoke('open_path', { path: a.href }); }));
}

function lightbox(src) {
  const lb = document.createElement('div');
  lb.className = 'lightbox';
  lb.innerHTML = `<img src="${src}">`;
  lb.onclick = () => lb.remove();
  document.body.appendChild(lb);
}

function renderChat(msgs) {
  lastMsgs = msgs;
  const stick = stuck || !booted;
  if (msgs.length < rendered) { feed.innerHTML = ''; rendered = 0; }
  // the last message might have been appended in pieces: re-render it
  if (rendered > 0 && msgs.length >= rendered && feed.lastElementChild && feed.dataset.lastLen !== String(msgs[rendered - 1].body.length)) {
    feed.lastElementChild.replaceWith(msgEl(msgs[rendered - 1], false));
  }
  for (let i = rendered; i < msgs.length; i++) feed.appendChild(msgEl(msgs[i], booted));
  rendered = msgs.length;
  if (msgs.length) feed.dataset.lastLen = String(msgs[msgs.length - 1].body.length);
  refreshCards(msgs);
  refreshRuns(msgs);
  empty.classList.toggle('hidden', msgs.length > 0);
  if (stick) requestAnimationFrame(() => { if (stuck || !booted) toBottom(false); });
}

// ───────── status ─────────
let current = null;           // id of the chat on screen
let chats = [];               // sidebar list
let lastMsgs = [];

function renderTitle() {
  const t = $('#title');
  if (t.getAttribute('contenteditable') === 'true') return;
  const info = chats.find((c) => c.id === current);
  const title = (status && status.chat === current && status.title) || (info && info.title) || 'New chat';
  t.textContent = title || 'New chat';
  t.classList.toggle('untitled', !title || title === 'New chat');
}

// who the input is talking to right now
function updatePlaceholder() {
  if (voice && voice.recording) return;
  const info = chats.find((c) => c.id === current);
  const lastAgent = [...lastMsgs].reverse().find((m) => m.who === 'CLAUDE' || m.who === 'CODEX');
  if (status.recipient) input.placeholder = `Message ${NAMES[status.recipient]}…`;
  else if (info && info.waiting && lastAgent) input.placeholder = `Reply to ${NAMES[lastAgent.who]}…`;
  else if (status.running) input.placeholder = 'Message the team…';
  else input.placeholder = taskMode ? 'New task for the team…' : 'Message… (@claude or @codex to talk to one)';
}

let outboxKey;
function renderOutbox(s) {
  const items = s.pending || [];
  const key = JSON.stringify([items, s.running]);
  if (outboxKey === key) return;
  outboxKey = key;
  const panel = $('#outbox');
  panel.classList.toggle('hidden', !items.length);
  panel.querySelector('span').textContent = s.running ? 'Queued · after this run' : 'Queued · press Run to send';
  panel.querySelector('ol').replaceChildren(...items.map(text => {
    const row = document.createElement('li');
    row.textContent = text;
    return row;
  }));
}

function renderStatus(s) {
  renderOutbox(s);
  status = s;
  const agents = s.agents || [];
  const active = agents.filter(a => a.state === 'working').length;
  $('#agent-count').textContent = active + ' active';
  $('#agent-status').innerHTML = agents.map(a => {
    const working = a.state === 'working';
    const name = a.name === 'CLAUDE' ? 'Claude' : 'Codex';
    const role = a.name === 'CLAUDE' ? 'Claude Code' : 'Codex CLI';
    return `<li class="agent-row ${name.toLowerCase()}${working ? ' working' : ''}"><div class="agent-line">${AV(name)}<div class="agent-meta"><strong>${name}</strong><span class="agent-role">${role}</span></div><span class="agent-state ${working ? 'working' : ''}">${working ? 'Working' : 'Idle'}</span></div>${working && a.task ? `<p>${esc(a.task)}</p>` : ''}</li>`;
  }).join('');
  document.getElementById('claude-lean').checked = !!s.claude_lean;
  document.getElementById("parallel-team").checked = !!s.parallel;
  const thresholds = s.compact_thresholds || [];
  $('#threshold').replaceChildren(...thresholds.map(n => new Option(n.toLocaleString(), n)));
  $('#threshold').value = s.compact_threshold;
  syncDropdown($('#threshold'));
  $('#cache-progress').max = s.compact_threshold || 1000000;
  $('#cache-progress').value = s.cache_since_compact || 0;
  const last = s.last_compact;
  $('#cache-info').textContent = 'Cache reads · '+(s.cache_since_compact || 0).toLocaleString() + (s.context_tokens?.CLAUDE ? '\nClaude context · '+s.context_tokens.CLAUDE.toLocaleString() : '') + (last?.time ? '\nLast Compact · '+last.cache_before.toLocaleString()+' → 0 reads' : '');
  $('#compact-now').disabled = !!s.compacting;
  $('#workdir').title = s.workdir || 'Choose working folder';
  $('#workdir-name').textContent = (s.workdir || '').replace(/\/+$/, '').split('/').pop() || '';
  $('#workdir').classList.toggle('has-name', !!$('#workdir-name').textContent);
  if (s.running && s.agent) document.body.dataset.run = s.agent.toLowerCase();
  else delete document.body.dataset.run;
  renderTitle();
  updatePlaceholder();
  $('#run').classList.toggle('on', !!s.running);
  $('#run').dataset.tip = s.running ? 'Stop team' : 'Run team';

  // typing indicator
  if (s.running && s.agent) {
    const a = s.agent.toLowerCase();
    if (typing.classList.contains('hidden') || !typing.classList.contains(a)) {
      typing.className = `typing ${a}`;
      typing.querySelector('.name').textContent = NAMES[s.agent];
      typing.querySelector('.av').src = `av-${a}.svg`;
      typing.querySelector('.acts').innerHTML = '';
    }
    renderSubs(s);
    const acts = typing.querySelector('.acts');
    const want = (s.activity || []).slice(-4);
    const have = [...acts.children].map((c) => c.textContent);
    if (want.join('\n') !== have.join('\n')) {
      acts.innerHTML = '';
      want.forEach((t) => { const d = document.createElement('div'); d.className = 'act'; d.textContent = t; acts.appendChild(d); });
    }
    if (stuck) toBottom(false);
  } else {
    typing.className = 'typing hidden';
  }

  $('#turns').textContent = s.running ? `${s.turn} / ${s.max_turns}` : '';
  renderUsage(s.usage || {});

  $('#max-turns').textContent = s.max_turns || 30;
  $('#bins').innerHTML =
    `<span class="${s.claude_found ? 'ok' : 'no'}"><i></i>claude cli</span>` +
    `<span class="${s.codex_found ? 'ok' : 'no'}"><i></i>codex cli</span>`;
  $('#base').textContent = s.base || '';
}

// ───────── model picker ─────────
let catalog = null;          // { CLAUDE: {options, current}, CODEX: {...} }
const picks = () => (status && status.models) || {};

function modelLabel(key, long = false) {
  const p = picks()[key] || {};
  const opt = catalog && catalog[key] && catalog[key].options.find((o) => o.id === (p.model || ''));
  const name = opt ? opt.label : (p.model || 'Default');
  if (!long && name === 'Default') return p.effort ? `default · ${p.effort}` : 'default';
  return p.effort ? `${long ? name : name.toLowerCase()} · ${p.effort}` : (long ? name : name.toLowerCase());
}

// compact text for the header chip: "Opus 5.5 · high", "6.3 Astra · max"
function chipLabel(key) {
  const p = picks()[key] || {};
  const opt = catalog && catalog[key] && catalog[key].options.find((o) => o.id === (p.model || ''));
  let name = opt ? opt.label : (p.model || '');
  name = name.replace(/^Default · /, '').replace(/^Default$/, 'default').replace(/^GPT-/i, '').replace(/-/g, ' ');
  const eff = { medium: 'med' }[p.effort] || p.effort;
  return eff ? `${name} · ${eff}` : name;
}

async function loadCatalog(refresh = null) {
  try { catalog = await invoke('get_models', { refresh }); } catch {}
  if (status) renderUsage(status.usage || {});
}

async function openModelMenu(key, chip) {
  const m = $('#model-menu');
  if (!m.classList.contains('hidden') && m.dataset.key === key) { m.classList.add('hidden'); return; }
  m.dataset.key = key;
  drawModelMenu(key);
  place(m, chip);
  await loadCatalog(key);
  if (!m.classList.contains('hidden') && m.dataset.key === key) drawModelMenu(key);
}

function place(m, chip) {
  m.classList.remove('hidden');
  const r = chip.getBoundingClientRect();
  m.style.top = r.bottom + 8 + 'px';
  m.style.left = Math.max(8, Math.min(r.right - m.offsetWidth, innerWidth - m.offsetWidth - 8)) + 'px';
}

function drawModelMenu(key) {
  const m = $('#model-menu');
  const cat = catalog && catalog[key];
  if (!cat) { m.innerHTML = '<div class="mm-load">Could not load models</div>'; return; }
  const cur = picks()[key] || { model: '', effort: '' };
  const opt = cat.options.find((o) => o.id === (cur.model || '')) || cat.options[0];
  const efforts = opt.efforts || [];
  const rows = cat.options.map((o) => `<button class="mm-opt${o.id === (cur.model || '') ? ' on' : ''}" data-id="${esc(o.id)}">
      <span class="mm-check"><svg viewBox="0 0 24 24"><path d="M5.5 12.5l4 4 9-9.5"/></svg></span>
      <span class="mm-l">${esc(o.label)}</span><span class="mm-h">${esc(o.hint || '')}</span></button>`).join('');
  const steps = ['', ...efforts];
  const idx = Math.max(0, steps.indexOf(cur.effort || ''));
  const cap = (e) => (!e ? 'Auto' : e === 'xhigh' ? 'X-High' : e[0].toUpperCase() + e.slice(1));
  const eff = efforts.length ? `<div class="mm-effort ${key.toLowerCase()}">
      <div class="mm-eh"><svg viewBox="0 0 24 24"><path d="M13 3.5L5.5 13.5h6l-1 7 7.5-10h-6z"/></svg>
        <span class="mm-em">${esc(opt.label.replace(/^Default · /, ''))}</span><span class="mm-ev">${cap(steps[idx])}</span></div>
      <div class="sl" tabindex="0" role="slider" aria-valuemin="0" aria-valuemax="${steps.length - 1}" aria-valuenow="${idx}" style="--p:${steps.length > 1 ? idx / (steps.length - 1) : 0}">
        <div class="sl-fill"></div>
        ${steps.map((_, k) => `<i class="sl-dot" style="--d:${k / (steps.length - 1)}"></i>`).join('')}
        <div class="sl-knob"></div>
      </div></div>` : '';
  m.innerHTML = `<div class="mm-head">${AV(key)}<span>${key === 'CLAUDE' ? 'Claude' : 'Codex'} model</span></div>
    <div class="mm-list">${rows}</div>${eff}<div class="mm-foot">Applies from the next turn</div>`;
  m.querySelectorAll('.mm-opt').forEach((b) => (b.onclick = () => {
    const o = cat.options.find((x) => x.id === b.dataset.id);
    const keep = cur.effort && o.efforts.includes(cur.effort) ? cur.effort : '';
    setModel(key, b.dataset.id, keep);
  }));
  const sl = m.querySelector('.sl');
  if (sl) bindSlider(sl, steps, idx, (k, commit) => {
    m.querySelector('.mm-ev').textContent = cap(steps[k]);
    if (commit && steps[k] !== (cur.effort || '')) setModel(key, cur.model || '', steps[k]);
  });
}

// a stepped slider: drag the knob, click the track, or use ←/→
function bindSlider(sl, steps, start, onChange) {
  const n = steps.length - 1;
  let k = start;
  const show = (i) => { sl.style.setProperty('--p', n ? i / n : 0); sl.setAttribute('aria-valuenow', i); };
  const at = (x) => {
    const r = sl.getBoundingClientRect(), pad = 17;
    return Math.round(Math.min(1, Math.max(0, (x - r.left - pad) / (r.width - pad * 2))) * n);
  };
  const set = (i, commit) => { if (i !== k || commit) { k = i; show(i); onChange(i, commit); } };
  sl.addEventListener('pointerdown', (e) => {
    sl.setPointerCapture(e.pointerId);
    sl.classList.add('drag');
    set(at(e.clientX), false);
  });
  sl.addEventListener('pointermove', (e) => { if (sl.classList.contains('drag')) set(at(e.clientX), false); });
  const end = () => { if (sl.classList.contains('drag')) { sl.classList.remove('drag'); onChange(k, true); } };
  sl.addEventListener('pointerup', end);
  sl.addEventListener('pointercancel', end);
  sl.addEventListener('keydown', (e) => {
    if (e.key === 'ArrowRight' || e.key === 'ArrowUp') { e.preventDefault(); set(Math.min(n, k + 1), true); }
    if (e.key === 'ArrowLeft' || e.key === 'ArrowDown') { e.preventDefault(); set(Math.max(0, k - 1), true); }
  });
}

async function setModel(key, model, effort) {
  try {
    await invoke('set_model', { chat: current, agent: key, model, effort });
    status.models = { ...(status.models || {}), [key]: { model, effort } };
    const hadFocus = document.activeElement && document.activeElement.classList.contains('sl');
    drawModelMenu(key);
    if (hadFocus) $('#model-menu .sl')?.focus();
    renderUsage(status.usage || {});
  } catch (e) { flashNote(String(e)); }
}
document.addEventListener('mousedown', (e) => { if (!e.target.closest('#model-menu') && !e.target.closest('.chip')) $('#model-menu').classList.add('hidden'); });
document.addEventListener('keydown', (e) => { if (e.key === 'Escape') $('#model-menu').classList.add('hidden'); });

// ───────── sub-agents + turn log ─────────
const SUBDOTS = '<span class="wdots"><i></i><i></i><i></i></span>';
function renderSubs(s) {
  const subs = s.subs || [];
  const box = typing.querySelector('.subs');
  box.innerHTML = subs.map((sb) => `<div class="sub${sb.running ? '' : ' done'}">
      <span class="sub-ic"><svg viewBox="0 0 24 24"><path d="M7 4.5v8a3 3 0 0 0 3 3h7.5M14.5 12l3 3.5-3 3.5"/></svg></span>
      <span class="sub-name">${esc(sb.name)}</span><span class="sub-task">${esc(sb.task)}</span>
      <span class="sub-last">${esc(sb.last || '')}</span>
      <span class="sub-st">${sb.running ? SUBDOTS : `<svg viewBox="0 0 24 24"><path d="M5.5 12.5l4 4 9-9.5"/></svg>${sb.steps}`}</span></div>`).join('');
  const log = s.log || [];
  const t = typing.querySelector('.tl-toggle');
  t.querySelector('span').textContent = `details · ${log.length}`;
  t.classList.toggle('hidden', log.length < 2);
  const pane = typing.querySelector('.tlog');
  if (!pane.classList.contains('hidden')) drawLog(pane, s);
}
function drawLog(pane, s) {
  const names = Object.fromEntries((s.subs || []).map((x) => [x.id, x.name]));
  const atEnd = pane.scrollHeight - pane.scrollTop - pane.clientHeight < 30;
  pane.innerHTML = (s.log || []).map((l) => `<div class="tl${l.sub ? ' in-sub' : ''}"><span class="tl-t">${esc(l.time)}</span>${l.sub ? `<span class="tl-s">${esc(names[l.sub] || 'agent')}</span>` : ''}<span class="tl-x">${esc(l.text)}</span></div>`).join('');
  if (atEnd) pane.scrollTop = pane.scrollHeight;
}
typing.querySelector('.tl-toggle').onclick = () => {
  const pane = typing.querySelector('.tlog');
  pane.classList.toggle('hidden');
  typing.classList.toggle('expanded', !pane.classList.contains('hidden'));
  if (!pane.classList.contains('hidden')) { drawLog(pane, status); pane.scrollTop = pane.scrollHeight; }
};

// ───────── commands that need you (sudo, prompts): run cards + built-in terminal ─────────
const RUNI = {
  term: '<svg viewBox="0 0 24 24"><rect x="3.5" y="5" width="17" height="14" rx="3"/><path d="M7.5 10l2.5 2-2.5 2M12.5 14.5h4"/></svg>',
  lock: '<svg viewBox="0 0 24 24"><rect x="5.5" y="10.5" width="13" height="9" rx="2.5"/><path d="M8.5 10.5V8a3.5 3.5 0 0 1 7 0v2.5"/></svg>',
};
function parseRun(raw) {
  const lines = raw.replace(/\r/g, '').split('\n');
  let cwd = '';
  while (lines.length && /^\s*#\s*cwd\s*:/i.test(lines[0])) cwd = lines.shift().replace(/^\s*#\s*cwd\s*:\s*/i, '').trim();
  return { cwd, cmd: lines.join('\n').trim() };
}
function mountRuns(el, m) {
  el.querySelectorAll('.runblock').forEach((b) => {
    const { cwd, cmd } = parseRun(decodeURIComponent(b.dataset.cmd));
    if (!cmd) { b.remove(); return; }
    const needsPw = /(^|[\s;&|(])(sudo|su|pkexec|doas)\s/.test(' ' + cmd);
    const card = document.createElement('div');
    card.className = 'runcard';
    card.dataset.mid = m.id;
    card._run = { cmd, cwd, who: m.who };
    card.innerHTML = `<div class="rc-head">${RUNI.term}<span>Command from ${NAMES[m.who] || m.who}</span>${cwd ? `<span class="rc-cwd">${esc(cwd)}</span>` : ''}</div>
      <pre class="rc-cmd"><code>${esc(cmd)}</code></pre>
      <div class="rc-foot">${needsPw ? `<span class="rc-note">${RUNI.lock}Asks for your password — you type it in the terminal, agents never see it</span>` : '<span class="rc-note">Runs on your machine when you click</span>'}
        <span class="rc-state"></span><button class="rc-copy">Copy</button><button class="rc-run">Run in terminal</button></div>`;
    card.querySelector('.rc-copy').onclick = (e) => { navigator.clipboard.writeText(cmd); e.target.textContent = 'Copied'; setTimeout(() => (e.target.textContent = 'Copy'), 1200); };
    card.querySelector('.rc-run').onclick = () => runInTerminal(card);
    b.replaceWith(card);
  });
}
// a later "Ran in terminal" message marks the card as done
function refreshRuns(msgs) {
  feed.querySelectorAll('.runcard').forEach((card) => {
    const mid = +card.dataset.mid;
    const r = card._run;
    const res = msgs.slice(mid + 1).find((x) => x.who === 'USER' && x.body.startsWith('**Ran in terminal**') && x.body.includes(r.cmd));
    if (!res) return;
    const code = (res.body.match(/exit code \*\*(-?\d+)\*\*/) || [])[1];
    const st = card.querySelector('.rc-state');
    st.className = `rc-state ${code === '0' ? 'ok' : 'bad'}`;
    st.textContent = code === '0' ? 'done · exit 0' : `exit ${code}`;
    card.querySelector('.rc-run').textContent = 'Run again';
  });
}

const termUI = { term: null, fit: null, id: null, buf: {}, ro: null, card: null };
function termOpen(title) {
  const box = $('#term');
  box.classList.remove('hidden');
  document.body.classList.add('term-open');
  $('#term-title').textContent = title;
  $('#term-body').innerHTML = '';
  if (termUI.term) termUI.term.dispose();
  const t = new Terminal({
    fontFamily: 'JetBrains Mono, Fira Code, ui-monospace, monospace', fontSize: 13, lineHeight: 1.2,
    cursorBlink: true, scrollback: 5000, allowProposedApi: false,
    theme: { background: '#050506', foreground: '#e6e6ea', cursor: '#ffffff', cursorAccent: '#050506', selectionBackground: 'rgba(255,255,255,.22)',
      black: '#1a1a1d', red: '#ff6b6b', green: '#3ddc84', yellow: '#ffd166', blue: '#2f95ff', magenta: '#c792ea', cyan: '#5ccfe6', white: '#e6e6ea',
      brightBlack: '#4c4c53', brightRed: '#ff8787', brightGreen: '#69f0a0', brightYellow: '#ffe08a', brightBlue: '#5aaeff', brightMagenta: '#d7a8f5', brightCyan: '#8ce0f0', brightWhite: '#ffffff' },
  });
  const fit = new FitAddon.FitAddon();
  t.loadAddon(fit);
  t.open($('#term-body'));
  fit.fit();
  termUI.term = t; termUI.fit = fit;
  t.onData((d) => { if (termUI.id != null) invoke('term_write', { id: termUI.id, data: d }).catch(() => {}); });
  if (termUI.ro) termUI.ro.disconnect();
  termUI.ro = new ResizeObserver(() => {
    try { fit.fit(); } catch {}
    if (termUI.id != null) invoke('term_resize', { id: termUI.id, cols: t.cols, rows: t.rows });
  });
  termUI.ro.observe($('#term-body'));
  setTimeout(() => t.focus(), 50);
  return t;
}
function termState(text, cls) { const e = $('#term-state'); e.textContent = text; e.className = `term-state ${cls || ''}`; }

async function runInTerminal(card) {
  const r = card._run;
  if (termUI.id != null && !$('#term-state').classList.contains('done')) { flashNote('A command is still running in the terminal'); $('#term').classList.remove('hidden'); return; }
  const t = termOpen(r.standalone ? 'Console' : r.cmd.split('\n')[0]);
  termState('running', 'run');
  termUI.card = card;
  card.querySelector('.rc-state').className = 'rc-state run';
  card.querySelector('.rc-state').textContent = 'running…';
  t.writeln(`\x1b[90m$ ${r.cmd.replace(/\n/g, '\r\n  ')}\x1b[0m`);
  try {
    termUI.id = null;
    const id = await invoke('term_run', { chat: current, command: r.cmd, cwd: r.cwd, asker: r.who, standalone: !!r.standalone, cols: t.cols, rows: t.rows });
    termUI.id = id;
    (termUI.buf[id] || []).forEach((d) => t.write(d));
    delete termUI.buf[id];
  } catch (e) {
    t.writeln(`\x1b[31m${String(e)}\x1b[0m`);
    termState('failed', 'bad');
  }
}
const b64bytes = (b) => Uint8Array.from(atob(b), (c) => c.charCodeAt(0));
$('#term-close').onclick = () => { $('#term').classList.add('hidden'); document.body.classList.remove('term-open'); input.focus(); };
$('#term-kill').onclick = () => { if (termUI.id != null) invoke('term_kill', { id: termUI.id }); };

// ───────── accounts (sign-in status) ─────────
const auth = { data: {}, pending: {} };
const AUTH_TXT = { in: 'Signed in', out: 'Not signed in', missing: 'CLI not found', error: 'Status unknown' };

async function refreshLimits() {
  try {
    const usage = await invoke('refresh_limits');
    if (!usage || typeof usage !== 'object') return;
    if (status) status.usage = usage;
    renderUsage(usage);
  } catch {}
}

let accountRefresh = false;
let lastAccountRefresh = -Infinity;
async function refreshAuth() {
  const now = performance.now();
  if (accountRefresh || now - lastAccountRefresh < 60000) return;
  const coldStart = !Number.isFinite(lastAccountRefresh);
  lastAccountRefresh = now;
  accountRefresh = true;
  try {
    await updateAccounts();
    if (!coldStart) await refreshLimits();
  } finally { accountRefresh = false; }
}

async function updateAccounts() {
  try { auth.data = await invoke('auth_status'); } catch { return; }
  auth.pending = {};
  renderUsage(status.usage || {});
  renderAccounts();
}

async function signIn(key) {
  try {
    await invoke('auth_login', { agent: key });
    auth.pending[key] = true;
    renderUsage(status.usage || {});
    renderAccounts();
  } catch (e) { flashNote(String(e)); }
}

function renderAccounts() {
  const box = $('#accounts');
  if (!box) return;
  box.innerHTML = '';
  for (const key of ['CLAUDE', 'CODEX']) {
    const a = auth.data[key] || {};
    const st = auth.pending[key] ? 'pending' : a.state || 'unknown';
    const row = document.createElement('div');
    row.className = `acct ${st}`;
    const exp = a.expires && st === 'in' ? ` · until ${new Date(a.expires).toLocaleDateString()}` : '';
    const line = st === 'pending' ? 'Finish signing in in the terminal window…' : `${AUTH_TXT[st] || '…'}${a.detail && st === 'in' ? ' · ' + esc(a.detail) : ''}${exp}`;
    row.innerHTML = `<span class="av-wrap">${AV(key)}<i class="sdot"></i></span>
      <div class="acct-txt"><div class="label">${key === 'CLAUDE' ? 'Claude Code' : 'Codex'}</div><div class="muted">${line}</div></div>
      <button class="pill">${st === 'in' ? 'Re-login' : st === 'pending' ? '<span class="wdots"><i></i><i></i><i></i></span>' : 'Sign in'}</button>`;
    row.querySelector('button').onclick = () => signIn(key);
    box.appendChild(row);
  }
}

function renderUsage(u) {
  u = u || {};
  const box = $('#usage');
  box.innerHTML = '';
  for (const key of ['CLAUDE', 'CODEX']) {
    const a = auth.data[key];
    const st = auth.pending[key] ? 'pending' : a ? a.state : 'unknown';
    const d = u[key] || {};
    const lims = d.limits || [];
    const first = lims[0];
    const chip = document.createElement('div');
    chip.className = `chip ${key.toLowerCase()} auth-${st}`;
    // ring on narrow screens: 5h usage, or a full ring when sign-in is needed / in progress
    chip.style.setProperty('--v', st === 'in' || st === 'unknown' ? (first ? Math.min(100, first.pct) : 0) : 100);
    const tok = (d.input_tokens || 0) + (d.output_tokens || 0);
    const lim = first
      ? `<div class="lim"><span>${first.label} <b>${Math.round(first.pct)}%</b></span><div class="bar-mini"><i style="width:${Math.min(100, first.pct)}%"></i></div></div>`
      : `<span>${NAMES[key]}</span>`;
    const tip = [
      `<b>${key === 'CLAUDE' ? 'Claude Code' : 'Codex'}</b>`,
      `model <b>${esc(modelLabel(key, true))}</b> <span class="muted">· click to change</span>`,
      `<span class="auth-line ${st}">● ${st === 'pending' ? 'Signing in…' : AUTH_TXT[st] || 'Checking…'}${a && a.detail && st === 'in' ? ' · ' + esc(a.detail) : ''}</span>`,
      ...lims.map((l) => `${l.label}: <b>${l.pct.toFixed(0)}%</b>${l.resets_at ? ` · resets in ${resetIn(l.resets_at)}` : ''}`),
      `tokens in <b>${fmtTok(d.input_tokens)}</b> · out <b>${fmtTok(d.output_tokens)}</b>`,
      `cached <b>${fmtTok(d.cached_tokens)}</b> · turns <b>${d.turns || 0}</b>`,
      d.cost_usd ? `api-equivalent <b>$${d.cost_usd.toFixed(2)}</b>` : '',
      d.limits_at ? `<span class="muted">limits as of ${esc(when(d.limits_at))}</span>` : (lims.length ? '' : '<span class="muted">limits appear after the first turn</span>'),
    ].filter(Boolean).join('<br>');
    const avatar = `<span class="av-wrap">${AV(key)}<i class="sdot"></i></span>`;
    if (st === 'out' || st === 'missing' || st === 'error') {
      chip.innerHTML = `${avatar}<span class="signin">Sign in</span><div class="tip">${tip}</div>`;
      chip.onclick = () => signIn(key);
    } else if (st === 'pending') {
      chip.innerHTML = `${avatar}<span class="signin pending"><span class="wdots"><i></i><i></i><i></i></span></span><div class="tip">${tip}</div>`;
    } else {
      chip.innerHTML = `${avatar}${lim}<span class="tok model" title="">${esc(chipLabel(key))}</span><div class="tip">${tip}</div>`;
      chip.onclick = (e) => { e.stopPropagation(); openModelMenu(key, chip); };
    }
    box.appendChild(chip);
  }
}

// ───────── composer ─────────
function setMode(task) {
  taskMode = task;
  const seg = $('#mode');
  seg.dataset.mode = task ? 'task' : 'chat';
  const btn = seg.querySelector(`[data-m="${seg.dataset.mode}"]`);
  const thumb = seg.querySelector('.thumb');
  thumb.style.width = btn.offsetWidth + 'px';
  thumb.style.transform = `translateX(${btn.offsetLeft - 3}px)`;
  updatePlaceholder();
}
const drafts = new Map();
const sending = new Set();
function filesFor(chat) { return drafts.get(chat) || []; }
function showFiles() {
  const box = $('#attachments');
  box.replaceChildren();
  for (const item of filesFor(current)) {
    const chip = document.createElement('button');
    const label = item.file.name + ' ×';
    if (item.preview) {
      chip.className = 'photo-preview';
      const img = document.createElement('img');
      img.alt = '';
      img.src = item.preview;
      img.onerror = () => { chip.className = ''; chip.textContent = label; };
      const cross = document.createElement('span');
      cross.textContent = '×';
      chip.append(img, cross);
    } else { chip.textContent = label; }
    chip.setAttribute('aria-label', 'Remove ' + item.file.name);
    chip.title = 'Remove ' + item.file.name;
    chip.disabled = sending.has(current);
    chip.onclick = () => {
      if (item.preview) URL.revokeObjectURL(item.preview);
      drafts.set(current, filesFor(current).filter(x => x !== item));
      showFiles();
    };
    box.append(chip);
  }
  grow();
}
function addFiles(files) {
  if (!current || sending.has(current)) return;
  const items = Array.from(files, file => ({ file, preview: file.type.startsWith('image/') ? URL.createObjectURL(file) : null }));
  drafts.set(current, filesFor(current).concat(items));
  showFiles();
  input.focus();
}
const picker = $('#file-picker');
$('#attach').onclick = () => picker.click();
picker.onchange = () => { addFiles(picker.files); picker.value = ''; };
document.addEventListener('dragover', e => {
  if (Array.from(e.dataTransfer.types).includes('Files')) e.preventDefault();
});
document.addEventListener('drop', e => {
  if (e.dataTransfer.files.length) { e.preventDefault(); addFiles(e.dataTransfer.files); }
});
document.addEventListener('paste', e => {
  if (e.target.closest('#term-body') || !e.clipboardData.files.length) return;
  e.preventDefault();
  addFiles(e.clipboardData.files);
});
async function saveFile(chat, item) {
  if (!item.path) {
    const data = await new Promise((resolve, reject) => {
      const reader = new FileReader();
      reader.onload = () => resolve(reader.result.split(',')[1]);
      reader.onerror = () => reject(reader.error);
      reader.readAsDataURL(item.file);
    });
    item.path = await invoke('save_attachment', { chat, name: item.file.name, data });
  }
  return /\.(png|jpe?g|gif|webp)$/i.test(item.path)
    ? `![Image](${item.path})` : `File: \`${item.path}\``;
}
function grow() {
  input.style.height = 'auto';
  input.style.height = Math.min(input.scrollHeight, 220) + 'px';
  $('#send').disabled = sending.has(current) || (!input.value.trim() && !filesFor(current).length);
}

async function send() {
  if (voice.recording) { voiceStop(); return; }
  const text = input.value.trim();
  const chat = current, items = filesFor(chat);
  if (!chat || sending.has(chat) || (!text && !items.length)) return;
  sending.add(chat);
  showFiles();
  $('#attach-error').textContent = '';
  try {
    const attachments = [];
    for (const item of items) attachments.push(await saveFile(chat, item));
    await invoke('send', { chat, text, attachments, asTask: taskMode && !mentionTarget(text), autostart: true });
    for (const item of items) if (item.preview) URL.revokeObjectURL(item.preview);
    drafts.delete(chat);
    if (chat === current) {
      if (input.value.trim() === text) input.value = '';
      if (voice.dictated) { voice.dictated = false; invoke('voice_release'); }
      if (taskMode) setMode(false);
      toBottom();
    }
  } catch (error) {
    $('#attach-error').textContent = 'Could not send: ' + error;
  } finally {
    sending.delete(chat);
    showFiles();
  }
}

// ───────── voice dictation ─────────
const voice = { recording: false, busy: false, dictated: false, model: 'off', t0: 0, levels: [], raf: 0 };
const composer = $('#composer'), micBtn = $('#mic');
const wave = $('#wave'), wctx = wave.getContext('2d');

function voiceUI() {
  composer.classList.toggle('recording', voice.recording);
  composer.classList.toggle('transcribing', voice.busy);
  micBtn.classList.toggle('on', voice.recording);
  micBtn.classList.toggle('busy', voice.busy);
  micBtn.dataset.tip = voice.recording ? 'Stop · Enter' : 'Dictate · Ctrl+Space';
  const m = $('#rec-model');
  m.textContent = voice.model === 'ready' ? '' : voice.model === 'loading' ? 'loading model…' : '';
  m.classList.toggle('show', voice.recording && voice.model === 'loading');
}

function drawWave() {
  if (!voice.recording) return;
  const dpr = window.devicePixelRatio || 1;
  const w = wave.clientWidth, h = wave.clientHeight;
  if (wave.width !== w * dpr) { wave.width = w * dpr; wave.height = h * dpr; }
  wctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  wctx.clearRect(0, 0, w, h);
  const bw = 3, gap = 2, n = Math.floor(w / (bw + gap));
  const lv = voice.levels.slice(-n);
  for (let i = 0; i < lv.length; i++) {
    const x = w - (lv.length - i) * (bw + gap);
    const bh = Math.max(2, lv[i] * h * 0.92);
    const a = 0.25 + 0.75 * (i / lv.length);
    wctx.fillStyle = `rgba(255, 92, 92, ${a})`;
    wctx.beginPath();
    wctx.roundRect(x, (h - bh) / 2, bw, bh, 1.5);
    wctx.fill();
  }
  const s = Math.floor((Date.now() - voice.t0) / 1000);
  $('#rec-time').textContent = `${Math.floor(s / 60)}:${String(s % 60).padStart(2, '0')}`;
  voice.raf = requestAnimationFrame(drawWave);
}

async function voiceStart() {
  if (voice.recording || voice.busy) return;
  try {
    await invoke('voice_start');
  } catch (e) { flashNote(String(e)); return; }
  voice.recording = true;
  voice.levels = [];
  voice.t0 = Date.now();
  voiceUI();
  cancelAnimationFrame(voice.raf);
  voice.raf = requestAnimationFrame(drawWave);
  (voice.target || input).focus();
}

async function voiceStop() {
  if (!voice.recording) return;
  voice.recording = false;
  voice.busy = true;
  voiceUI();
  try {
    const text = (await invoke('voice_stop')).trim();
    if (text) insertText(text, voice.target || input);
    else flashNote('Nothing heard');
  } catch (e) {
    flashNote(String(e));
  }
  voice.busy = false;
  voiceUI();
  (voice.target || input).focus();
  voice.target = null;
}

async function voiceCancel() {
  if (!voice.recording) return;
  voice.recording = false;
  voice.target = null;
  voiceUI();
  await invoke('voice_cancel');
}

function insertText(text, field = input) {
  const v = field.value, a = field.selectionStart ?? v.length, b = field.selectionEnd ?? v.length;
  const before = v.slice(0, a), after = v.slice(b);
  const pre = before && !/\s$/.test(before) ? ' ' : '';
  const post = after && !/^\s/.test(after) ? ' ' : '';
  field.value = before + pre + text + post + after;
  const pos = (before + pre + text).length;
  field.setSelectionRange(pos, pos);
  voice.dictated = true;
  if (field === input) grow();
  else field.dispatchEvent(new Event('input', { bubbles: true }));
}

let noteTimer = 0;
function flashNote(t) {
  const n = $('#note');
  n.textContent = t;
  n.classList.add('flash');
  clearTimeout(noteTimer);
  noteTimer = setTimeout(() => { n.classList.remove('flash'); n.textContent = ''; }, 4000);
}

micBtn.onclick = () => (voice.recording ? voiceStop() : voiceStart());
document.addEventListener('keydown', (e) => {
  if (e.ctrlKey && e.code === 'Space') { e.preventDefault(); voice.recording ? voiceStop() : voiceStart(); }
  else if (voice.recording && e.key === 'Escape') { e.preventDefault(); e.stopImmediatePropagation(); voiceCancel(); }
}, true);

// mention autocomplete
const MENTIONS = [
  { key: 'claude', name: 'Claude', cls: 'claude', hint: 'Claude Code' },
  { key: 'codex', name: 'Codex', cls: 'codex', hint: 'OpenAI Codex' },
];
const COMMANDS = [
  { key: 'compact', hint: 'Summarize context' },
  { key: 'codex', hint: 'Talk to Codex' },
  { key: 'claude', hint: 'Talk to Claude' },
  { key: 'team', hint: 'Talk to both agents' },
];
let mSel = 0, mOpen = false, mQuery = null;
function mentionQuery() {
  const pos = input.selectionStart;
  const before = input.value.slice(0, pos);
  if (/^\/[a-z]*$/i.test(input.value) && pos === input.value.length) {
    return { command: true, q: before.slice(1).toLowerCase(), start: 0 };
  }
  const m = before.match(/(^|\s)@([\wа-яё]*)$/i);
  return m ? { q: m[2].toLowerCase(), start: pos - m[2].length - 1 } : null;
}
function updateMentions() {
  const q = mentionQuery();
  const box = $('#mentions');
  const opts = q?.command ? COMMANDS.filter(o => o.key.startsWith(q.q)) : q ? MENTIONS.filter((o) => o.key.startsWith(q.q) || o.name.toLowerCase().startsWith(q.q) || (q.q && 'клод'.startsWith(q.q) && o.key === 'claude') || (q.q && 'кодекс'.startsWith(q.q) && o.key === 'codex')) : [];
  mOpen = opts.length > 0;
  if (q?.q !== mQuery?.q || q?.command !== mQuery?.command) mSel = 0;
  mQuery = q;
  box.classList.toggle('hidden', !mOpen);
  if (!mOpen) return;
  mSel = Math.min(mSel, opts.length - 1);
  box.innerHTML = '';
  opts.forEach((o, i) => {
    const b = document.createElement('button');
    b.className = `${o.cls || ''}${i === mSel ? ' sel' : ''}`;
    b.innerHTML = q.command ? `<span>/${o.key}</span><span class="h">${o.hint}</span>` : `${AV(o.key)}<span>@${o.key}</span><span class="h">${o.hint}</span>`;
    b.onmousedown = (e) => { e.preventDefault(); pickMention(o); };
    box.appendChild(b);
  });
  box._opts = opts;
}
function pickMention(o) {
  const q = mQuery;
  if (!q) return;
  if (q.command) {
    input.value = '/' + o.key;
    $('#mentions').classList.add('hidden');
    mOpen = false;
    grow();
    input.focus();
    return;
  }
  const v = input.value;
  const end = input.selectionStart;
  input.value = v.slice(0, q.start) + '@' + o.key + ' ' + v.slice(end);
  const pos = q.start + o.key.length + 2;
  input.setSelectionRange(pos, pos);
  if (taskMode) setMode(false);
  updateMentions();
  grow();
  input.focus();
}

input.addEventListener('input', () => { grow(); updateMentions(); });
input.addEventListener('click', updateMentions);
input.addEventListener('keydown', (e) => {
  if (mOpen) {
    const opts = $('#mentions')._opts;
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      e.preventDefault();
      mSel = (mSel + (e.key === 'ArrowDown' ? 1 : opts.length - 1)) % opts.length;
      updateMentions();
      return;
    }
    if (mQuery.command && e.key === 'Enter' && !e.shiftKey && !e.isComposing) {
      e.preventDefault(); pickMention(opts[mSel]); send(); return;
    }
    if (e.key === 'Enter' || e.key === 'Tab') { e.preventDefault(); pickMention(opts[mSel]); return; }
    if (e.key === 'Escape') { $('#mentions').classList.add('hidden'); mOpen = false; return; }
  }
  if (voice.recording && e.key === 'Enter') { e.preventDefault(); voiceStop(); return; }
  if (e.key === 'Tab') { e.preventDefault(); setMode(!taskMode); return; }
  if (e.key === 'Enter' && !e.shiftKey && !e.isComposing) { e.preventDefault(); send(); }
});
input.addEventListener('blur', () => setTimeout(() => { $('#mentions').classList.add('hidden'); mOpen = false; }, 100));

document.querySelectorAll('#mode button').forEach((b) => (b.onclick = () => { setMode(b.dataset.m === 'task'); input.focus(); }));
window.addEventListener('resize', () => setMode(taskMode));
// no browser context menu / drag ghosts outside text fields
document.addEventListener('contextmenu', (e) => { if (!e.target.closest('textarea, .body, .bubble, pre')) e.preventDefault(); });
document.addEventListener('dragstart', (e) => e.preventDefault());
$('#send').onclick = send;
$('#run').onclick = () => invoke(status.running ? 'stop' : 'start', { chat: current });

// drawers
const veil = $('#veil');
const settingsDialog = $('#settings');
settingsDialog.addEventListener('click', (event) => {
  if (event.target !== settingsDialog) return;
  const r = settingsDialog.getBoundingClientRect();
  if (event.clientX < r.left || event.clientX > r.right || event.clientY < r.top || event.clientY > r.bottom) settingsDialog.close();
});
function openDrawer(id) {
  if (id === 'settings') settingsDialog.showModal();
  else if (settingsDialog.open) settingsDialog.close();
  document.querySelectorAll('.drawer').forEach((d) => d.classList.toggle('open', d.id === id && !d.classList.contains('open')));
  veil.classList.toggle('on', !!document.querySelector('.drawer.open'));
}
$('#btn-tasks').onclick = () => openDrawer('drawer');
$('#btn-settings').onclick = () => openDrawer('settings');
veil.onclick = () => openDrawer(null);
document.querySelectorAll('[data-close]').forEach((b) => (b.onclick = () => openDrawer(null)));
document.addEventListener('keydown', (e) => { if (e.key === 'Escape') openDrawer(null); });
document.querySelectorAll('[data-step]').forEach((b) => (b.onclick = () => {
  const cur = parseInt($('#max-turns').textContent, 10) || 30;
  const n = Math.max(2, Math.min(500, cur + parseInt(b.dataset.step, 10)));
  $('#max-turns').textContent = n;
  invoke('set_max_turns', { chat: current, n });
}));
$('#reset').onclick = async () => {
  const b = $('#reset');
  await invoke('reset_sessions', { chat: current });
  b.classList.add('ok'); b.querySelector('span').textContent = 'Done';
  setTimeout(() => { b.classList.remove('ok'); b.querySelector('span').textContent = 'Reset'; }, 1600);
};

// scroll-to-bottom button
scroller.addEventListener('scroll', () => { stuck = nearBottom(); $('#to-bottom').classList.toggle('hidden', stuck); });
$('#to-bottom').onclick = () => toBottom();

// keep "resets in" fresh
setInterval(() => status.usage && renderUsage(status.usage), 60000);

// ───────── question cards ─────────
// Agents write ```question {"q": "...", "options": [...], "multi": false}``` blocks;
// consecutive blocks in one message become one card with paging.
const QI = {
  q: '<svg viewBox="0 0 24 24"><circle cx="12" cy="12" r="8.5"/><path d="M9.6 9.4a2.5 2.5 0 1 1 3.4 2.3c-.6.3-1 .8-1 1.4v.4M12 16.6h.01"/></svg>',
  prev: '<svg viewBox="0 0 24 24"><path d="M14.5 6.5L9 12l5.5 5.5"/></svg>',
  next: '<svg viewBox="0 0 24 24"><path d="M9.5 6.5L15 12l-5.5 5.5"/></svg>',
  pen: '<svg viewBox="0 0 24 24"><path d="M4.5 19.5h4l10-10-4-4-10 10z M13.5 6.5l4 4"/></svg>',
  mic: '<svg viewBox="0 0 24 24"><rect x="9" y="3.5" width="6" height="11" rx="3"/><path d="M5.5 11.5a6.5 6.5 0 0 0 13 0M12 18v2.5"/></svg>',
  chev: '<svg viewBox="0 0 24 24"><path d="M6.5 9.5L12 15l5.5-5.5"/></svg>',
};

function mountQuestions(el, m) {
  const blocks = [...el.querySelectorAll('.qblock')];
  if (!blocks.length) return;
  const qs = [];
  for (const b of blocks) {
    const raw = decodeURIComponent(b.dataset.json);
    try {
      const j = JSON.parse(raw);
      if (!j || typeof j.q !== 'string' || !Array.isArray(j.options)) throw 0;
      qs.push({ q: j.q.trim(), options: j.options.map((o) => String(o)).filter(Boolean).slice(0, 9), multi: !!j.multi });
      b.dataset.ok = '1';
    } catch {
      // not valid JSON: show it as plain code so nothing is lost
      const pre = document.createElement('pre');
      pre.innerHTML = `<code>${esc(raw)}</code>`;
      b.replaceWith(pre);
    }
  }
  const ok = [...el.querySelectorAll('.qblock[data-ok]')];
  if (!qs.length) return;
  const card = document.createElement('div');
  card.className = 'qcard';
  card.tabIndex = 0;
  card.dataset.mid = m.id;
  card._q = { qs, who: m.who, i: 0, ans: qs.map(() => ({ sel: new Set(), text: '', skipped: false })), mode: 'live' };
  ok[0].replaceWith(card);
  ok.slice(1).forEach((b) => b.remove());
  drawCard(card);
}

const answerOf = (q, a) => a.skipped ? '(skipped)' : [...[...a.sel].sort((x, y) => x - y).map((k) => q.options[k]), a.text.trim()].filter(Boolean).join('; ');

function drawCard(card) {
  const st = card._q;
  const name = NAMES[st.who];
  if (st.mode !== 'live') {
    // answered (or superseded): compact, read-only summary
    const rows = st.qs.map((q, k) => `<div class="qa-row"><div class="qa-q">${esc(q.q)}</div><div class="qa-a">${esc(st.answers ? st.answers[k] || '—' : '—')}</div></div>`).join('');
    card.className = `qcard done${st.open ? ' open' : ''}`;
    card.innerHTML = `<button class="qc-sum">${QI.q}<span>${st.qs.length === 1 ? 'Question' : st.qs.length + ' questions'} · ${st.answers ? 'answered' : 'closed'}</span>${QI.chev}</button><div class="qa">${rows}</div>`;
    card.querySelector('.qc-sum').onclick = () => { st.open = !st.open; drawCard(card); };
    return;
  }
  const q = st.qs[st.i], a = st.ans[st.i], last = st.i === st.qs.length - 1;
  const has = a.sel.size > 0 || a.text.trim();
  card.className = 'qcard live';
  card.innerHTML = `
    <div class="qc-head">${QI.q}<span>Question</span><span class="qc-from">from ${name}</span>
      ${st.qs.length > 1 ? `<div class="qc-pager"><button class="qc-prev" ${st.i === 0 ? 'disabled' : ''}>${QI.prev}</button><span>${st.i + 1} of ${st.qs.length}</span><button class="qc-nextp" ${last ? 'disabled' : ''}>${QI.next}</button></div>` : ''}
    </div>
    <div class="qc-q">${esc(q.q)}</div>
    <div class="qc-opts${q.multi ? ' multi' : ''}">${q.options.map((o, k) => `<button class="qc-opt${a.sel.has(k) ? ' sel' : ''}" data-k="${k}"><span class="qc-n">${k + 1}</span><span class="qc-t">${esc(o)}</span></button>`).join('')}</div>
    ${q.multi ? '<div class="qc-hint">Pick any that apply</div>' : ''}
    <div class="qc-foot">
      ${QI.pen}<input class="qc-text" placeholder="Or write your own answer" value="${esc(a.text)}" spellcheck="false">
      <button class="qc-mic" data-tip="Dictate">${QI.mic}</button>
      <button class="qc-skip">Skip</button>
      <button class="qc-go" ${has ? '' : 'disabled'}>${last ? 'Send' : 'Next'}</button>
    </div>`;
  const go = (d) => { st.i = Math.max(0, Math.min(st.qs.length - 1, st.i + d)); drawCard(card); card.focus(); };
  card.querySelectorAll('.qc-opt').forEach((b) => (b.onclick = () => pick(card, +b.dataset.k)));
  card.querySelector('.qc-prev')?.addEventListener('click', () => go(-1));
  card.querySelector('.qc-nextp')?.addEventListener('click', () => go(1));
  const txt = card.querySelector('.qc-text');
  txt.oninput = () => { a.text = txt.value; a.skipped = false; card.querySelector('.qc-go').disabled = !(a.sel.size || a.text.trim()); };
  txt.onkeydown = (e) => { e.stopPropagation(); if (e.key === 'Enter' && !card.querySelector('.qc-go').disabled) advance(card); if (e.key === 'Escape') card.focus(); };
  card.querySelector('.qc-skip').onclick = () => { a.skipped = true; a.sel.clear(); a.text = ''; advance(card); };
  card.querySelector('.qc-go').onclick = () => advance(card);
  card.querySelector('.qc-mic').onclick = () => {
    if (voice.recording) { voiceStop(); return; }
    voice.target = txt; voiceStart();
  };
}

function pick(card, k) {
  const st = card._q, q = st.qs[st.i], a = st.ans[st.i];
  if (k >= q.options.length) return;
  a.skipped = false;
  if (q.multi) { a.sel.has(k) ? a.sel.delete(k) : a.sel.add(k); drawCard(card); card.focus(); return; }
  a.sel = new Set([k]);
  drawCard(card);
  card.focus();
  // single choice: move on by itself, like a real dialog
  if (st.i < st.qs.length - 1) setTimeout(() => { if (st.mode === 'live') { st.i++; drawCard(card); card.focus(); } }, 220);
}

async function advance(card) {
  const st = card._q;
  if (st.i < st.qs.length - 1) { st.i++; drawCard(card); card.focus(); return; }
  // last question: send everything back to whoever asked
  const lines = st.qs.map((q, k) => `${k + 1}. ${q.q} → ${answerOf(q, st.ans[k])}`);
  st.answers = st.qs.map((q, k) => answerOf(q, st.ans[k]));
  st.mode = 'sent';
  drawCard(card);
  await invoke('send', { chat: current, text: `**Answers**\n${lines.join('\n')}`, asTask: false, autostart: true, route: st.who });
  input.focus();
}

// keyboard inside a focused card: 1–9 pick, Enter next/send, ←/→ page
document.addEventListener('keydown', (e) => {
  const card = document.activeElement && document.activeElement.closest && document.activeElement.closest('.qcard.live');
  if (!card || e.target.classList.contains('qc-text') || e.ctrlKey || e.altKey || e.metaKey) return;
  const st = card._q;
  if (/^[1-9]$/.test(e.key)) { e.preventDefault(); pick(card, +e.key - 1); }
  else if (e.key === 'Enter') { e.preventDefault(); const g = card.querySelector('.qc-go'); if (g && !g.disabled) advance(card); }
  else if (e.key === 'ArrowRight' && st.i < st.qs.length - 1) { e.preventDefault(); st.i++; drawCard(card); card.focus(); }
  else if (e.key === 'ArrowLeft' && st.i > 0) { e.preventDefault(); st.i--; drawCard(card); card.focus(); }
  else if (e.key.length === 1 && e.key !== ' ') card.querySelector('.qc-text').focus(); // typing → "your own answer"
});

// Only the newest agent message without a USER reply after it keeps a live card.
function refreshCards(msgs) {
  let liveId = -1;
  for (let k = msgs.length - 1; k >= 0; k--) {
    if (msgs[k].who === 'USER') break;
    if (msgs[k].who === 'CLAUDE' || msgs[k].who === 'CODEX') { liveId = msgs[k].id; break; }
  }
  feed.querySelectorAll('.qcard').forEach((card) => {
    const st = card._q;
    const mid = +card.dataset.mid;
    if (mid === liveId && st.mode === 'live') return;
    if (mid !== liveId && st.mode === 'live') {
      st.mode = 'done';
      // find the USER reply that answered it, if it is a card answer
      const reply = msgs.slice(mid + 1).find((x) => x.who === 'USER');
      if (reply && reply.body.startsWith('**Answers**')) {
        st.answers = st.qs.map((q, k) => {
          const line = reply.body.split('\n').find((l) => l.startsWith(`${k + 1}. `));
          return line && line.includes(' → ') ? line.slice(line.lastIndexOf(' → ') + 3) : '';
        });
      }
      drawCard(card);
    }
  });
  // "your turn" only on the agent message still waiting for an answer
  feed.querySelectorAll('.msg.agent').forEach((el) => {
    const w = el.querySelector('.marker.wait');
    if (w) w.classList.toggle('stale', +el.dataset.mid !== liveId);
  });
  // newest live card grabs focus if the user isn't typing somewhere
  const live = feed.querySelector('.qcard.live');
  if (live && booted && document.activeElement === input && !input.value) live.focus({ preventScroll: true });
}

// ───────── chats sidebar ─────────
const ICON_MORE = '<svg viewBox="0 0 24 24"><circle cx="6" cy="12" r="1.3"/><circle cx="12" cy="12" r="1.3"/><circle cx="18" cy="12" r="1.3"/></svg>';

function when(t) {
  if (!t) return '';
  const d = new Date(t.replace(' ', 'T'));
  if (isNaN(d)) return '';
  const now = new Date();
  if (d.toDateString() === now.toDateString()) return t.slice(11, 16);
  const y = new Date(now); y.setDate(now.getDate() - 1);
  if (d.toDateString() === y.toDateString()) return 'yesterday';
  return d.toLocaleDateString('en', { month: 'short', day: 'numeric' });
}

function renderSidebar(list) {
  chats = list;
  const box = $('#chat-list');
  const keep = box.querySelector('.ci-edit');
  if (keep) return; // don't clobber an inline rename in progress
  box.innerHTML = '';
  for (const c of list) {
    if (!(c.title || "New chat").toLowerCase().includes($("#chat-search").value.toLowerCase())) continue;
    const el = document.createElement('div');
    const agent = c.running && c.agent ? c.agent.toLowerCase() : '';
    el.className = `ci${c.id === current ? ' active' : ''}${c.running ? ' running ' + agent : ''}`;
    el.dataset.id = c.id;
    let sub;
    if (c.running && c.agent) sub = `${AV(c.agent)}<span class="wdots" style="--c: var(--${agent})"><i></i><i></i><i></i></span>`;
    else if (c.preview) {
      const who = c.preview_who === 'USER' ? 'You: ' : '';
      const av = c.preview_who === 'CLAUDE' || c.preview_who === 'CODEX' ? AV(c.preview_who) : '';
      sub = `${av}<span class="pv">${who}${esc(c.preview)}</span>`;
    } else sub = '<span class="pv">Empty</span>';
    el.innerHTML = `<div class="ci-top"><span class="ci-title">${esc(c.title || 'New chat')}</span>${c.waiting ? '<span class="ci-wait"></span>' : ''}<span class="ci-time">${when(c.updated)}</span></div>
      <div class="ci-sub">${sub}</div><button class="ci-more">${ICON_MORE}</button>`;
    el.onclick = (e) => { if (!e.target.closest('.ci-more')) { openChat(c.id); if(innerWidth <= 900 && !document.body.classList.contains('side-closed')) toggleSidebar(); } };
    el.oncontextmenu = (e) => { e.preventDefault(); showMenu(c.id, e.clientX, e.clientY); };
    el.querySelector('.ci-more').onclick = (e) => { e.stopPropagation(); const r = e.currentTarget.getBoundingClientRect(); showMenu(c.id, r.left, r.bottom + 4); };
    box.appendChild(el);
  }
  renderTitle();
  updatePlaceholder();
}

let menuFor = null;
function showMenu(id, x, y) {
  const m = $('#ci-menu');
  menuFor = id;
  m.classList.remove('hidden');
  const del = m.querySelector('[data-act="delete"]');
  del.classList.remove('confirm');
  del.querySelector('span').textContent = 'Delete';
  m.style.left = Math.min(x, innerWidth - 170) + 'px';
  m.style.top = Math.min(y, innerHeight - 90) + 'px';
}
function hideMenu() { $('#ci-menu').classList.add('hidden'); menuFor = null; }
document.addEventListener('mousedown', (e) => { if (!e.target.closest('#ci-menu') && !e.target.closest('.ci-more')) hideMenu(); });
$('#ci-menu').addEventListener('click', async (e) => {
  const b = e.target.closest('button');
  if (!b || !menuFor) return;
  const id = menuFor;
  if (b.dataset.act === 'rename') { hideMenu(); renameInline(id); }
  if (b.dataset.act === 'delete') {
    if (!b.classList.contains('confirm')) { b.classList.add('confirm'); b.querySelector('span').textContent = 'Click to confirm'; return; }
    hideMenu();
    await invoke('delete_chat', { chat: id });
    if (id === current) {
      const rest = (await invoke('list_chats')).filter((c) => c.id !== id);
      if (rest.length) openChat(rest[0].id); else newChat();
    }
  }
});

function renameInline(id) {
  const el = document.querySelector(`.ci[data-id="${id}"] .ci-title`);
  const c = chats.find((x) => x.id === id);
  if (!el || !c) return;
  const inp = document.createElement('input');
  inp.className = 'ci-edit';
  inp.value = c.title === 'New chat' ? '' : c.title;
  el.replaceWith(inp);
  inp.focus(); inp.select();
  let done = false;
  const commit = async (save) => {
    if (done) return; done = true;
    if (save && inp.value.trim()) await invoke('rename_chat', { chat: id, title: inp.value.trim() });
    inp.remove();
    renderSidebar(await invoke('list_chats'));
  };
  inp.onkeydown = (e) => { if (e.key === 'Enter') commit(true); if (e.key === 'Escape') commit(false); e.stopPropagation(); };
  inp.onblur = () => commit(true);
}

// header title: double-click to rename the open chat
$('#title').addEventListener('dblclick', () => {
  const t = $('#title');
  t.setAttribute('contenteditable', 'true');
  if (t.classList.contains('untitled')) t.textContent = '';
  t.focus();
  document.getSelection().selectAllChildren(t);
});
$('#title').addEventListener('keydown', (e) => {
  if (e.key === 'Enter') { e.preventDefault(); $('#title').blur(); }
  if (e.key === 'Escape') { $('#title').dataset.cancel = '1'; $('#title').blur(); }
  e.stopPropagation();
});
$('#title').addEventListener('blur', async () => {
  const t = $('#title');
  t.setAttribute('contenteditable', 'false');
  const v = t.textContent.trim();
  if (!t.dataset.cancel && v) await invoke('rename_chat', { chat: current, title: v });
  delete t.dataset.cancel;
  renderSidebar(await invoke('list_chats'));
});

async function openChat(id) {
  if (voice.recording) await voiceCancel();
  current = id;
  showFiles();
  try { localStorage.setItem('combined.chat', id); } catch {}
  const snap = await invoke('snapshot', { chat: id });
  feed.innerHTML = '';
  rendered = 0;
  const was = booted;
  booted = false;            // no entrance animation when switching chats
  renderChat(snap.chat);
  booted = was;
  renderStatus(snap.status);
  document.querySelectorAll('.ci').forEach((el) => el.classList.toggle('active', el.dataset.id === id));
  toBottom(false);
  if (innerWidth <= 900) document.body.classList.add('side-closed');
  input.focus();
}

async function newChat() {
  const id = await invoke('create_chat');
  renderSidebar(await invoke('list_chats'));
  await openChat(id);
  setMode(true);
}

// narrow screens: the sidebar floats over the chat; a click outside closes it
document.addEventListener('mousedown', (e) => {
  if (innerWidth > 900 || document.body.classList.contains('side-closed')) return;
  if (!e.target.closest('#sidebar') && !e.target.closest('#btn-side') && !e.target.closest('#ci-menu')) document.body.classList.add('side-closed');
});

let sideAnimTimer;
function toggleSidebar() {
  const sb = document.getElementById('sidebar');
  sb.classList.add('side-anim');
  clearTimeout(sideAnimTimer);
  sideAnimTimer = setTimeout(() => sb.classList.remove('side-anim'), 450);
  document.body.classList.toggle('side-closed');
  try { localStorage.setItem('combined.side', document.body.classList.contains('side-closed') ? 'closed' : 'open'); } catch {}
}
$('#new-chat').onclick = newChat;
$('#btn-side').onclick = toggleSidebar;
document.addEventListener('keydown', (e) => {
  if (e.ctrlKey && !e.shiftKey && e.key.toLowerCase() === 'b') { e.preventDefault(); toggleSidebar(); }
});
try {
  const side = localStorage.getItem('combined.side');
  if (side === 'closed' || (!side && innerWidth <= 900)) document.body.classList.add('side-closed');
} catch {}

// ───────── launch splash ─────────
// Where the finished logo sits inside a launch.webp frame (960×960 source)
// Where the finished logo and wordmark sit inside a launch.webp frame (960×960 source)
const LOGO_IN_FRAME = { x: 216 / 960, y: 128 / 960, w: 528 / 960, h: 521 / 960 };
const WORD_IN_FRAME = { x: 346 / 960, y: 692 / 960, w: 268 / 960, h: 52 / 960 };
const ANIM_MS = 3100;

function splash() {
  return new Promise((resolve) => {
    const el = $('#splash'), img = $('#splash-img');
    let done = false, started = 0;
    const finish = (natural) => {
      if (done) return;
      done = true;
      // the logo has fully formed only if the animation ran to its end
      const formed = natural === true || (started && Date.now() - started > ANIM_MS - 250);
      reveal(el, img, formed).then(resolve);
    };
    img.onload = () => {
      started = Date.now();
      el.classList.add('on');
      invoke('play_launch_sound').catch(() => {});
      setTimeout(() => finish(true), ANIM_MS + 120);
    };
    img.onerror = () => finish(false);
    el.addEventListener('click', () => finish(false));
    window.addEventListener('keydown', () => finish(false), { once: true });
    setTimeout(() => finish(false), 7000); // never get stuck on the splash
    img.src = 'launch.webp';
  });
}

// Splash → app: the logo flies to its place in the UI while the UI staggers in.
const visible = (el) => !!el && el.offsetParent !== null && getComputedStyle(el).display !== 'none';

// Fly a two-layer copy from a spot in the video frame onto a UI element.
// Layer A (the video's pixels) melts into layer B (the real UI look) mid-flight.
function flyTo(frame, box, target, to, layers, { dur, delay = 0, uniform = false }) {
  const from = { x: frame.left + frame.width * box.x, y: frame.top + frame.height * box.y, w: frame.width * box.w, h: frame.height * box.h };
  const fly = document.createElement('div');
  fly.className = 'fly';
  fly.innerHTML = layers;
  // The flying box is laid out at the BIG (splash) size and only ever shrinks,
  // so WebKit never upscales a small rasterized layer (no pixelation).
  Object.assign(fly.style, { left: from.x + 'px', top: from.y + 'px', width: from.w + 'px', height: from.h + 'px' });
  const k = from.w / to.width;                    // splash size / UI size
  const ky = uniform ? k : from.h / to.height;
  const word = fly.querySelector('.fly-word');
  if (word) word.style.fontSize = 15 * k + 'px';  // UI wordmark is 15px
  document.body.appendChild(fly);
  target.classList.add('landing');
  const dx = to.left + to.width / 2 - (from.x + from.w / 2);
  const dy = to.top + to.height / 2 - (from.y + from.h / 2);
  // at 74% of the flight it is ~10% larger than the target and slightly above it
  const mid = (kk) => (1 + (kk - 1) * 0.1) / kk;
  const opts = { duration: dur, delay, easing: 'cubic-bezier(.65, 0, .2, 1)', fill: 'both' };
  const anim = fly.animate([
    { transform: 'translate(0, 0) scale(1, 1)', offset: 0 },
    { transform: `translate(${dx * 0.84}px, ${dy * 0.84 - 5}px) scale(${mid(k)}, ${mid(ky)})`, offset: 0.74 },
    { transform: `translate(${dx}px, ${dy}px) scale(${1 / k}, ${1 / ky})`, offset: 1 },
  ], opts);
  const fade = { duration: dur * 0.8, delay, easing: 'ease-in-out', fill: 'both' };
  fly.children[0].animate([{ opacity: 1 }, { opacity: 1, offset: 0.12 }, { opacity: 0 }], fade);
  fly.children[1].animate([{ opacity: 0 }, { opacity: 0, offset: 0.12 }, { opacity: 1 }], fade);
  return new Promise((res) => {
    anim.onfinish = () => {
      target.classList.remove('landing');
      target.classList.add('landed');
      setTimeout(() => target.classList.remove('landed'), 900);
      fly.animate([{ opacity: 1 }, { opacity: 0 }], { duration: 160, fill: 'forwards' }).onfinish = () => fly.remove();
      res();
    };
  });
}

// Splash → app: logo and wordmark fly to their places while the UI staggers in.
function reveal(el, img, formed) {
  return new Promise((resolve) => {
    const body = document.body;
    const emptyShown = !$('#empty').classList.contains('hidden');
    const logoTarget = emptyShown ? $('.hero-wrap') : $('.logo-wrap');
    const wordTarget = $('.brand .word');

    // measure targets in their final, untransformed layout
    body.classList.remove('booting');
    const frame = img.getBoundingClientRect();
    const logoTo = logoTarget.getBoundingClientRect();
    const wordTo = visible(wordTarget) ? wordTarget.getBoundingClientRect() : null;
    body.classList.add('intro');

    const finish = () => {
      setTimeout(() => { el.remove(); body.classList.remove('intro'); }, 700);
      resolve();
    };

    if (!formed || !img.complete) {
      el.classList.add('out');
      setTimeout(finish, 450);
      return;
    }

    el.classList.add('handoff');
    setTimeout(() => el.classList.add('out'), 120);
    const flights = [
      flyTo(frame, LOGO_IN_FRAME, logoTarget, logoTo,
        '<img src="logo-anim.png" alt=""><img src="logo.png" alt="">',
        { dur: emptyShown ? 950 : 1050 }),
    ];
    if (wordTo) {
      flights.push(flyTo(frame, WORD_IN_FRAME, wordTarget, wordTo,
        '<img src="word-anim.png" alt=""><span class="fly-word">combined</span>',
        { dur: 1000, delay: 70, uniform: true }));
    }
    Promise.all(flights).then(finish);
  });
}

// ───────── boot ─────────
(async () => {
  const intro = splash();
  chats = await invoke('list_chats');
  let saved = null;
  try { saved = localStorage.getItem('combined.chat'); } catch {}
  current = chats.some((c) => c.id === saved) ? saved : chats[0].id;
  renderSidebar(chats);
  const snap = await invoke('snapshot', { chat: current });
  renderChat(snap.chat);
  renderStatus(snap.status);
  setMode(true);
  grow();
  booted = true;
  toBottom(false);
  intro.then(() => { setMode(taskMode); input.focus(); });
  await listen('chat', (e) => { if (e.payload.chat === current) renderChat(e.payload.msgs); });
  await listen('status', (e) => { if (e.payload.chat === current) renderStatus(e.payload); else renderUsage(e.payload.usage || {}); });
  await listen('chats', (e) => renderSidebar(e.payload));
  await listen('term-data', (e) => {
    const { id, b64 } = e.payload;
    const bytes = b64bytes(b64);
    if (termUI.term && termUI.id === id) termUI.term.write(bytes);
    else (termUI.buf[id] = termUI.buf[id] || []).push(bytes);
  });
  await listen('term-exit', (e) => {
    const { id, code } = e.payload;
    if (termUI.id !== id || !termUI.term) return;
    termUI.term.writeln(`\r\n\x1b[90m[exited with code ${code}]\x1b[0m`);
    termUI.id = null;
    termState(code === 0 ? 'done · exit 0' : `exit ${code}`, `done ${code === 0 ? 'ok' : 'bad'}`);
  });
  await listen('mic-level', (e) => { voice.levels.push(e.payload); if (voice.levels.length > 400) voice.levels.splice(0, 200); });
  await listen('voice', (e) => { voice.model = e.payload.model; voiceUI(); });
  await listen('auth', (e) => { auth.data = e.payload; auth.pending = {}; renderUsage(status.usage || {}); renderAccounts(); });
  refreshAuth();
  loadCatalog();
  setTimeout(refreshAuth, 61000);
  setInterval(refreshAuth, 5 * 60 * 1000);
  window.addEventListener('focus', refreshAuth);
  // self-test (only when COMBINED_SELFTEST_SCROLL is set): scroll the chat and log frame times
  invoke('selftest_flags').then((f) => {
    if (!f) return;
    setTimeout(() => {
      const sc = $('#scroller');
      sc.style.scrollBehavior = 'auto';
      sc.scrollTop = sc.scrollHeight;
      const gaps = []; let last = performance.now(); const t0 = last; let dir = -1;
      (function step(now) {
        gaps.push(now - last); last = now;
        sc.scrollTop += dir * 40;
        if (sc.scrollTop <= 0) dir = 1;
        if (now - t0 < 4000) requestAnimationFrame(step);
        else {
          gaps.shift();
          const q = gaps.slice().sort((a, b) => a - b), avg = gaps.reduce((a, b) => a + b, 0) / gaps.length;
          invoke('debug_log', { msg: `SCROLL[${f}] fps=${(1000 / avg).toFixed(0)} p50=${q[q.length >> 1].toFixed(0)}ms p95=${q[Math.floor(q.length * .95)].toFixed(0)}ms max=${q[q.length - 1].toFixed(0)}ms >33ms=${gaps.filter((g) => g > 33).length}/${gaps.length} running=${!!status.running}` });
        }
      })(last);
    }, +(f.split(':')[1] || 4500));
  });
})();

$('#chat-search').oninput = () => renderSidebar(chats);
$('#compact-now').onclick = () => invoke('compact_chat',{chat:current}).catch(e=>flashNote(String(e)));
$('#threshold').onchange = e => invoke('set_compact_threshold',{chat:current,tokens:Number(e.target.value)}).catch(e=>flashNote(String(e)));
$('#console-open').onclick = () => {
  if (termUI.id != null) { $('#term').classList.remove('hidden'); document.body.classList.add('term-open'); termUI.term.focus(); return; }
  const card = document.createElement('div');
  card.innerHTML = '<span class="rc-state"></span>';
  card._run = {cmd:'exec "${SHELL:-/bin/sh}" -i',cwd:status.workdir || '',who:null,standalone:true};
  runInTerminal(card);
};
$('#workdir').onclick = async () => {
  const chat = current;
  let path;
  try { path = await invoke('pick_folder',{start:status.workdir || null}); }
  catch {
    const dialog = $('#folder-editor');
    $('#folder-path').value = status.workdir || '';
    dialog.returnValue = '';
    dialog.showModal();
    await new Promise(resolve => dialog.addEventListener('close',resolve,{once:true}));
    if (dialog.returnValue !== 'save') return;
    path = $('#folder-path').value.trim();
  }
  if(path != null) invoke('set_workdir',{chat,path}).catch(e=>flashNote(String(e)));
};
let profile = JSON.parse(localStorage.getItem('combined.profile') || '{"name":"User","avatar":""}');
let draftAvatar;
function showProfile(){
  $('#username').textContent = profile.name;
  $('#avatar').textContent = profile.avatar ? '' : profile.name.trim().split(/\s+/).slice(0,2).map(w=>Array.from(w)[0]).join('').toUpperCase();
  $('#avatar').style.backgroundImage = profile.avatar ? 'url('+profile.avatar+')' : '';
}
showProfile();
$('#edit-profile').onclick=()=>{draftAvatar=profile.avatar; $('#profile-name').value=profile.name; $('#avatar-file').value=''; $('#profile').open=false; $('#profile-editor').showModal();};
$('#remove-avatar').onclick=()=>{draftAvatar=''; $('#avatar-file').value='';};
$('#profile-settings').onclick=()=>{$('#profile').open=false; openDrawer('settings');};
$('#profile-editor form').onsubmit=async e=>{
  e.preventDefault();
  try {
    const file=$('#avatar-file').files[0];
    if(file){const bitmap=await createImageBitmap(file); const canvas=document.createElement('canvas');canvas.width=canvas.height=128;
      const side=Math.min(bitmap.width,bitmap.height);canvas.getContext('2d').drawImage(bitmap,(bitmap.width-side)/2,(bitmap.height-side)/2,side,side,0,0,128,128);draftAvatar=canvas.toDataURL();bitmap.close();}
    const next={name:$('#profile-name').value.trim() || 'User',avatar:draftAvatar};
    localStorage.setItem('combined.profile',JSON.stringify(next));profile=next;showProfile();$('#profile-editor').close();
  } catch(e){flashNote(String(e));}
};
$('#claude-lean').onchange = async e => {
  const box = e.currentTarget;
  box.disabled = true;
  try { await invoke('set_claude_lean', {chat:current,on:box.checked}); }
  catch(err){box.checked = !!status.claude_lean; flashNote(String(err));}
  finally {box.disabled = false;}
};

$('#parallel-team').onchange = e => invoke('set_parallel',{chat:current,on:e.target.checked}).catch(err=>{ e.target.checked=!!status.parallel; flashNote(String(err)); });


// ───────── custom dropdown (replaces the native <select> popup) ─────────
function syncDropdown(sel) {
  let dd = sel._dd;
  if (!dd) {
    dd = document.createElement('div'); dd.className = 'dd';
    dd.innerHTML = '<button type="button" class="dd-btn"><span></span><svg viewBox="0 0 16 16"><path d="m4 6 4 4 4-4"/></svg></button><div class="dd-menu" role="listbox"></div>';
    sel.after(dd); sel.classList.add('dd-native'); sel._dd = dd;
    const btn = dd.querySelector('.dd-btn');
    btn.onclick = (e) => { e.stopPropagation(); const o = !dd.classList.contains('open'); closeDropdowns(); dd.classList.toggle('open', o); };
    dd.querySelector('.dd-menu').onclick = (e) => {
      const it = e.target.closest('.dd-item'); if (!it) return;
      sel.value = it.dataset.v; sel.dispatchEvent(new Event('change')); closeDropdowns(); syncDropdown(sel);
    };
  }
  dd.querySelector('.dd-btn span').textContent = sel.selectedOptions[0]?.text || '';
  dd.querySelector('.dd-menu').replaceChildren(...Array.from(sel.options).map(o => {
    const b = document.createElement('div'); b.className = 'dd-item' + (o.value === sel.value ? ' sel' : '');
    b.dataset.v = o.value; b.setAttribute('role', 'option');
    b.innerHTML = '<span></span><svg viewBox="0 0 16 16"><path d="m3.5 8.5 3 3 6-7"/></svg>'; b.firstChild.textContent = o.text; return b;
  }));
}
function closeDropdowns() { document.querySelectorAll('.dd.open').forEach(d => d.classList.remove('open')); }
document.addEventListener('mousedown', (e) => { if (!e.target.closest('.dd')) closeDropdowns(); });
document.addEventListener('keydown', (e) => { if (e.key === 'Escape') closeDropdowns(); });
