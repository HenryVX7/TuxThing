// TuxThing settings page (desktop browsers only; modern JS is fine here).
// Every /api call carries X-TuxThing-Token from <meta name="tuxthing-token">.
'use strict';

const TOKEN = (document.querySelector('meta[name="tuxthing-token"]') || {}).content || '';
const $ = (id) => document.getElementById(id);

// ---------------------------------------------------------------- api

const NO_TOKEN = !TOKEN || TOKEN.startsWith('__'); // page not served by TuxThing (placeholder left in)
let sessionDead = NO_TOKEN;

function banner(text) {
  const b = $('banner');
  b.textContent = text;
  b.hidden = !text;
}

class ApiError extends Error {
  constructor(status, message) { super(message); this.status = status; }
}

async function api(method, path, body, { raw = false } = {}) {
  if (NO_TOKEN) throw new ApiError(403, 'No API token');
  if (sessionDead) throw new ApiError(403, 'Session expired');
  const opts = { method, headers: { 'X-TuxThing-Token': TOKEN }, cache: 'no-store' };
  if (body !== undefined) {
    opts.headers['Content-Type'] = 'application/json';
    opts.body = JSON.stringify(body);
  }
  let res;
  try {
    res = await fetch(path, opts);
  } catch (e) {
    throw new ApiError(0, 'TuxThing is not reachable');
  }
  if (res.status === 403) {
    sessionDead = true;
    banner('Session expired — reload the page');
    throw new ApiError(403, 'Session expired — reload the page');
  }
  if (!res.ok) {
    let msg = res.status + ' ' + res.statusText;
    try {
      const j = await res.json();
      if (j && (j.error || j.message)) msg = j.error || j.message;
    } catch (e) { /* not JSON */ }
    throw new ApiError(res.status, msg);
  }
  if (raw) return res;
  const ct = res.headers.get('content-type') || '';
  return ct.includes('application/json') ? res.json() : res.text();
}

if (NO_TOKEN) {
  banner('No API token in this page — open it from TuxThing at http://127.0.0.1:8780/settings');
}

// ---------------------------------------------------------------- config fields

// Mirrors tuxthing/settings.py SCHEMA (the server validates and clamps anyway).
const FIELDS = [
  { sec: 'knob', key: 'volume_step', type: 'int', min: 1, max: 10, label: 'Volume step', unit: '% per click',
    help: 'How much one knob click changes the volume.' },
  { sec: 'knob', key: 'target', type: 'enum', label: 'Knob controls',
    options: [['player', 'Current player (else system)'], ['system', 'System output']],
    help: 'The player\'s own audio stream, or the whole system output.' },
  { sec: 'seek', key: 'step_s', type: 'int', min: 1, max: 30, label: 'Seek step', unit: 's per click' },
  { sec: 'seek', key: 'idle_s', type: 'int', min: 1, max: 60, label: 'Leave seek mode after', unit: 's idle' },
  { sec: 'idle', key: 'auto_clock_s', type: 'int', min: 0, max: 3600, label: 'Show clock after', unit: 's paused',
    help: '0 = never.' },
  { sec: 'idle', key: 'dim_min', type: 'int', min: 0, max: 240, label: 'Dim screen after', unit: 'min idle',
    help: '0 = never.' },
  { sec: 'device', key: 'sleep_after_min', type: 'int', min: 1, max: 1440, label: 'Screen off after', unit: 'min',
    help: 'Backlight off when the PC has been unreachable this long.' },
  { sec: 'device', key: 'wake_for_s', type: 'int', min: 5, max: 600, label: 'Wake for', unit: 's',
    help: 'A touch or button wakes the sleeping screen this long.' },
  { sec: 'mic', key: 'match', type: 'mic', label: 'Microphone', wide: true,
    help: 'Which input the M button mutes.' },
  { sec: 'features', key: 'lyrics', type: 'bool', label: 'Lyrics page' },
  { sec: 'features', key: 'stats', type: 'bool', label: 'PC stats page', help: 'CPU, GPU and memory graphs.' },
];

const fieldEls = new Map(); // "sec.key" -> {def, input, status}
let config = null;
let mics = [];

function fid(def) { return def.sec + '.' + def.key; }

function buildFields() {
  for (const def of FIELDS) {
    const host = document.querySelector(`[data-fields="${def.sec}"]`);
    const box = document.createElement('div');
    box.className = 'field' + (def.wide ? ' wide' : '');
    const id = 'f-' + def.sec + '-' + def.key;
    let input;
    if (def.type === 'bool') {
      const lab = document.createElement('label');
      lab.className = 'switch name';
      input = document.createElement('input');
      input.type = 'checkbox';
      input.id = id;
      lab.append(input, document.createTextNode(def.label));
      box.append(lab);
    } else {
      const lab = document.createElement('label');
      lab.className = 'name';
      lab.htmlFor = id;
      lab.textContent = def.label;
      const ctl = document.createElement('div');
      ctl.className = 'ctl';
      if (def.type === 'int') {
        input = document.createElement('input');
        input.type = 'number';
        input.min = def.min;
        input.max = def.max;
        input.step = 1;
      } else {
        input = document.createElement('select');
        if (def.type === 'enum') {
          for (const [v, t] of def.options) input.add(new Option(t, v));
        }
      }
      input.id = id;
      ctl.append(input);
      if (def.unit) {
        const u = document.createElement('span');
        u.className = 'unit';
        u.textContent = def.unit;
        ctl.append(u);
      }
      box.append(lab, ctl);
    }
    if (def.help) {
      const h = document.createElement('div');
      h.className = 'help';
      h.textContent = def.help;
      box.append(h);
    }
    const status = document.createElement('div');
    status.className = 'status';
    box.append(status);
    host.append(box);
    fieldEls.set(fid(def), { def, input, status });
    input.addEventListener(def.type === 'int' ? 'input' : 'change', () => onFieldChange(def));
  }
}

function readField(def) {
  const { input } = fieldEls.get(fid(def));
  if (def.type === 'bool') return input.checked;
  if (def.type === 'int') {
    if (input.value.trim() === '') return null;
    const n = Math.round(Number(input.value));
    return Number.isFinite(n) ? n : null;
  }
  return input.value;
}

function fillMicOptions(current) {
  const { input } = fieldEls.get('mic.match');
  input.textContent = '';
  input.add(new Option('System default input', ''));
  let found = current === '';
  for (const m of mics) {
    const label = (m.description || m.name) + (m.is_default ? ' (default)' : '') + (m.muted ? ' — muted' : '');
    const value = m.description || m.name;
    input.add(new Option(label, value));
    if (value === current) found = true;
  }
  if (!found) input.add(new Option(`Custom match: "${current}" (not connected)`, current));
  input.value = current;
}

function writeField(def, value) {
  const { input } = fieldEls.get(fid(def));
  if (document.activeElement === input || dirty.has(fid(def))) return; // don't fight the user
  if (def.type === 'bool') input.checked = !!value;
  else if (def.type === 'mic') fillMicOptions(value || '');
  else input.value = value;
}

function applyConfig(cfg) {
  config = cfg;
  for (const def of FIELDS) {
    const v = cfg && cfg[def.sec] ? cfg[def.sec][def.key] : undefined;
    if (v !== undefined) writeField(def, v);
  }
}

function setStatus(key, cls, text) {
  const f = fieldEls.get(key);
  if (!f) return;
  f.status.className = 'status ' + (cls || '');
  f.status.textContent = text || '';
  clearTimeout(f.statusTimer);
  if (cls === 'saved') f.statusTimer = setTimeout(() => { f.status.textContent = ''; }, 2500);
}

// Live apply: field edits are debounced (500 ms) and PUT as one partial config.
const dirty = new Map(); // "sec.key" -> value
let saveTimer = null;

function onFieldChange(def) {
  const v = readField(def);
  if (v === null) { setStatus(fid(def), 'error', 'Enter a number'); return; }
  dirty.set(fid(def), v);
  setStatus(fid(def), 'saving', 'Saving…');
  clearTimeout(saveTimer);
  saveTimer = setTimeout(flushConfig, 500);
}

async function flushConfig() {
  if (!dirty.size) return;
  const batch = new Map(dirty);
  dirty.clear();
  const partial = {};
  for (const [k, v] of batch) {
    const [sec, key] = k.split('.');
    (partial[sec] = partial[sec] || {})[key] = v;
  }
  try {
    const saved = await api('PUT', '/api/config', partial);
    for (const [k, v] of batch) {
      const [sec, key] = k.split('.');
      const got = saved && saved[sec] ? saved[sec][key] : undefined;
      if (got !== undefined && got !== v) setStatus(k, 'adjusted', `Adjusted to ${got}`);
      else setStatus(k, 'saved', 'Saved');
    }
    applyConfig(saved);
  } catch (e) {
    for (const k of batch.keys()) setStatus(k, 'error', e.message);
  }
}

async function loadConfig() {
  try {
    applyConfig(await api('GET', '/api/config'));
  } catch (e) { /* banner/statuses already show problems */ }
}

async function loadMics() {
  try {
    mics = await api('GET', '/api/mics');
    if (!Array.isArray(mics)) mics = [];
  } catch (e) {
    mics = [];
  }
  const cur = config && config.mic ? config.mic.match : '';
  if (!dirty.has('mic.match') && document.activeElement !== fieldEls.get('mic.match').input) fillMicOptions(cur || '');
}

// ---------------------------------------------------------------- status

function pill(text, cls) {
  const s = document.createElement('span');
  s.className = 'pill ' + (cls || '');
  s.textContent = text;
  return s;
}

function setDD(id, ...parts) {
  const dd = $(id);
  dd.textContent = '';
  for (const p of parts) dd.append(typeof p === 'string' ? document.createTextNode(p) : p);
}

function fmtUptime(s) {
  if (typeof s !== 'number') return '';
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  return h ? `${h} h ${m} min` : `${m} min`;
}

async function loadStatus() {
  let st;
  try {
    st = await api('GET', '/api/status');
  } catch (e) {
    setDD('st-device', pill(e.status === 0 ? 'TuxThing not reachable' : 'Error', 'bad'), ' ' + (e.status ? e.message : ''));
    return;
  }
  const d = st.device || {};
  if (d.connected) {
    const extra = [d.serial, d.transport, typeof d.brightness === 'number' ? `brightness ${d.brightness}` : null]
      .filter(Boolean).join(' · ');
    setDD('st-device', pill('Connected', 'on'), ' ' + extra);
  } else {
    setDD('st-device', pill('Not connected', 'off'), ' Plug it in; it is detected automatically.');
  }

  const p = st.current_player;
  if (p && typeof p === 'object') {
    setDD('st-player', `${p.name || p.id}`, p.status ? ' · ' + p.status : '', p.title ? ` · “${p.title}”${p.artist ? ' — ' + p.artist : ''}` : '');
  } else if (typeof p === 'string' && p) {
    setDD('st-player', p);
  } else {
    setDD('st-player', pill('None', 'off'));
  }
  const nPlayers = Array.isArray(st.players) ? st.players.length : 0;
  if (nPlayers > 1) $('st-player').append(document.createTextNode(` (${nPlayers} players)`));

  const v = st.volume || {};
  const who = v.target === 'player' ? (v.name || 'Player') : 'System output';
  setDD('st-volume', who, typeof v.level === 'number' ? ` · ${v.level}%` : '', ' ', v.muted ? pill('muted', 'bad') : '');

  const m = st.mic || {};
  if (m.present === false) setDD('st-mic', pill('Not found', 'off'), m.name ? ' ' + m.name : '');
  else setDD('st-mic', m.name || 'Default input', ' ', m.muted ? pill('Muted', 'bad') : pill('Live', 'on'));
  $('mic-state').textContent = m.present === false ? 'The selected microphone is not connected.'
    : `Currently ${m.muted ? 'muted' : 'live'}${m.name ? ' (' + m.name + ')' : ''}.`;

  setDD('st-clients', String(st.clients ?? 0));
  setDD('st-version', `${st.version || '?'}`, st.uptime_s != null ? ` · up ${fmtUptime(st.uptime_s)}` : '');
  $('version').textContent = st.version ? 'v' + st.version : '';
}

// ---------------------------------------------------------------- mirror

let mirrorUrl = null;
let mirrorVisible = false;
let mirrorBusy = false;

async function pollMirror() {
  if (mirrorBusy || document.hidden || !mirrorVisible || sessionDead) return;
  mirrorBusy = true;
  try {
    const res = await api('GET', '/api/device/screenshot', undefined, { raw: true });
    const blob = await res.blob();
    const url = URL.createObjectURL(blob);
    const img = $('mirror-img');
    img.onload = () => {
      if (mirrorUrl) URL.revokeObjectURL(mirrorUrl);
      mirrorUrl = url;
    };
    img.src = url;
    img.hidden = false;
    $('mirror-placeholder').hidden = true;
  } catch (e) {
    $('mirror-img').hidden = true;
    const ph = $('mirror-placeholder');
    ph.hidden = false;
    ph.textContent = e.status === 404 ? 'Not connected' : (e.status === 403 ? 'Session expired' : 'Screen unavailable');
  } finally {
    mirrorBusy = false;
  }
}

new IntersectionObserver((entries) => {
  mirrorVisible = entries.some((e) => e.isIntersecting);
  if (mirrorVisible) pollMirror();
}).observe($('mirror-frame'));

// ---------------------------------------------------------------- macros

const SLOTS = ['1', '3', '4'];
const macroEls = {};

function buildMacros() {
  const host = $('macro-rows');
  for (const slot of SLOTS) {
    const row = document.createElement('div');
    row.className = 'macro';
    row.innerHTML = `
      <div class="slot">Button ${slot}<small>long-press</small></div>
      <input type="text" placeholder="Label (shown on the Car Thing)" maxlength="40">
      <input type="text" placeholder="Command, e.g. discord" spellcheck="false">
      <div class="btns"><button data-k="test">Test</button><button data-k="clear">Clear</button></div>
      <div class="result"></div>`;
    const [label, command] = row.querySelectorAll('input');
    const result = row.querySelector('.result');
    macroEls[slot] = { label, command, result };
    for (const inp of [label, command]) inp.addEventListener('input', () => setMacrosStatus('', 'Unsaved changes'));
    row.querySelector('[data-k=test]').addEventListener('click', () => testMacro(slot));
    row.querySelector('[data-k=clear]').addEventListener('click', async () => {
      label.value = '';
      command.value = '';
      await saveMacros();
    });
    host.append(row);
  }
  $('macros-save').addEventListener('click', saveMacros);
}

function setMacrosStatus(cls, text) {
  const s = $('macros-status');
  s.className = 'status ' + cls;
  s.textContent = text;
}

function macrosFromForm() {
  const out = {};
  for (const slot of SLOTS) {
    out[slot] = { label: macroEls[slot].label.value.trim(), command: macroEls[slot].command.value.trim() };
  }
  return out;
}

function fillMacros(m) {
  for (const slot of SLOTS) {
    const v = (m && m[slot]) || {};
    macroEls[slot].label.value = v.label || '';
    macroEls[slot].command.value = v.command || '';
  }
}

async function loadMacros() {
  try {
    fillMacros(await api('GET', '/api/macros'));
    setMacrosStatus('', '');
  } catch (e) {
    setMacrosStatus('error', e.message);
  }
}

async function saveMacros() {
  setMacrosStatus('saving', 'Saving…');
  try {
    const saved = await api('PUT', '/api/macros', macrosFromForm());
    if (saved && typeof saved === 'object') fillMacros(saved);
    setMacrosStatus('saved', 'Saved');
    return true;
  } catch (e) {
    setMacrosStatus('error', e.message);
    return false;
  }
}

async function testMacro(slot) {
  const el = macroEls[slot].result;
  if (!macroEls[slot].command.value.trim()) {
    el.className = 'result error';
    el.textContent = 'No command set for this button.';
    return;
  }
  el.className = 'result';
  el.textContent = 'Saving and running…';
  if (!(await saveMacros())) { el.className = 'result error'; el.textContent = 'Could not save.'; return; }
  try {
    const r = await api('POST', `/api/macros/test/${slot}`);
    if (r.phase === 'failed') {
      el.className = 'result error';
      el.textContent = `Failed${r.code != null ? ' (exit code ' + r.code + ')' : ''}.`;
    } else if (r.phase === 'started') {
      el.className = 'result ok';
      el.textContent = 'Started (it keeps running in the background).';
    } else {
      el.className = 'result ok';
      el.textContent = `Result: ${r.phase || JSON.stringify(r)}${r.code != null ? ' (exit code ' + r.code + ')' : ''}`;
    }
  } catch (e) {
    el.className = 'result error';
    el.textContent = e.message;
  }
}

// ---------------------------------------------------------------- device actions

const ACTIONS = {
  reinstall: { title: 'Reinstall the loader?', text: 'Copies the TuxThing loader onto the Car Thing and restarts its browser. The screen goes blank for a few seconds.' },
  'disable-stock': { title: 'Disable stock apps?', text: 'Stops the Car Thing\'s original apps and daemons. You can restore them later.' },
  'restore-stock': { title: 'Restore stock apps?', text: 'Re-enables the Car Thing\'s original apps and daemons.' },
  reboot: { title: 'Reboot the Car Thing?', text: 'The device restarts and reconnects by itself after about a minute.' },
};

function confirmDialog(title, text, okLabel) {
  return new Promise((resolve) => {
    const d = $('confirm');
    $('confirm-title').textContent = title;
    $('confirm-text').textContent = text;
    $('confirm-ok').textContent = okLabel || 'Continue';
    d.returnValue = '';
    d.addEventListener('close', () => resolve(d.returnValue === 'ok'), { once: true });
    d.showModal();
  });
}

function buildActions() {
  for (const btn of document.querySelectorAll('[data-action]')) {
    btn.addEventListener('click', async () => {
      const name = btn.dataset.action;
      const a = ACTIONS[name];
      if (!(await confirmDialog(a.title, a.text, btn.textContent))) return;
      const out = $('device-result');
      out.hidden = false;
      out.className = '';
      out.textContent = btn.textContent + '…';
      for (const b of document.querySelectorAll('[data-action]')) b.disabled = true;
      try {
        const r = await api('POST', `/api/device/${name}`);
        out.className = r.ok === false ? 'error' : '';
        out.textContent = r.message || (r.ok === false ? 'Failed.' : 'Done.');
      } catch (e) {
        out.className = 'error';
        out.textContent = e.message;
      } finally {
        for (const b of document.querySelectorAll('[data-action]')) b.disabled = false;
      }
    });
  }
}

// ---------------------------------------------------------------- logs

async function loadLogs() {
  const box = $('logs-box');
  try {
    const r = await api('GET', '/api/logs?n=200');
    const lines = Array.isArray(r) ? r : (r && Array.isArray(r.lines) ? r.lines : String(r).split('\n'));
    const atBottom = box.scrollTop + box.clientHeight >= box.scrollHeight - 4;
    box.textContent = lines.join('\n');
    if ($('logs-scroll').checked || atBottom) box.scrollTop = box.scrollHeight;
  } catch (e) {
    box.textContent = 'Could not load logs: ' + e.message;
  }
}

// ---------------------------------------------------------------- nav highlight

function trackNav() {
  const links = [...document.querySelectorAll('#nav a[href^="#"]')];
  const byId = new Map(links.map((a) => [a.getAttribute('href').slice(1), a]));
  const io = new IntersectionObserver((entries) => {
    for (const e of entries) {
      if (e.isIntersecting) for (const a of links) a.classList.toggle('on', a === byId.get(e.target.id));
    }
  }, { rootMargin: '-30% 0px -60% 0px' });
  for (const id of byId.keys()) { const s = $(id); if (s) io.observe(s); }
}

// ---------------------------------------------------------------- boot + timers

buildFields();
buildMacros();
buildActions();
trackNav();
$('logs-refresh').addEventListener('click', loadLogs);

async function refreshAll() {
  await loadConfig();
  await Promise.all([loadStatus(), loadMics(), loadMacros(), loadLogs()]);
}
refreshAll();

window.addEventListener('focus', () => { if (!sessionDead) { loadConfig(); loadStatus(); loadMics(); } });
document.addEventListener('visibilitychange', () => { if (!document.hidden) pollMirror(); });

setInterval(() => { if (!document.hidden && !sessionDead) pollMirror(); }, 2000);
setInterval(() => { if (!document.hidden && !sessionDead) loadStatus(); }, 3000);
setInterval(() => { if (!document.hidden && !sessionDead && $('logs-auto').checked) loadLogs(); }, 5000);
