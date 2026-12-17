// TuxThing settings page (desktop browsers only; modern JS is fine here).
// The API token travels in X-TuxThing-Token or the mirror WebSocket handshake.
'use strict';

const TOKEN = (document.querySelector('meta[name="tuxthing-token"]') || {}).content || '';
const $ = (id) => document.getElementById(id);

// ---------------------------------------------------------------- api

const NO_TOKEN = !TOKEN || TOKEN === '__TUXTHING_TOKEN__';
let sessionDead = NO_TOKEN;

function banner(text) {
  const b = $('banner');
  b.textContent = text;
  b.hidden = !text;
}

class ApiError extends Error {
  constructor(status, message) { super(message); this.status = status; }
}

async function api(method, path, body) {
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
    stopMirror();
    banner('The service restarted. Reload to reconnect.');
    const reload = document.createElement('button');
    reload.textContent = 'Reload';
    reload.onclick = () => location.reload();
    $('banner').append(' ', reload);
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
    options: [['player', 'Current player'], ['system', 'System output']],
    help: 'If the player has no audio stream, the knob controls system volume.' },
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
let mics = [];
let configRequest = 0;
let micRequest = 0;

function fid(def) { return def.sec + '.' + def.key; }

function buildFields() {
  for (const def of FIELDS) {
    const host = document.querySelector(`[data-fields="${def.sec}"]`);
    const box = document.createElement('div');
    box.className = 'field' + (def.wide ? ' wide' : '');
    const id = 'f-' + def.sec + '-' + def.key;
    const descriptions = [];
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
        input.required = true;
        input.inputMode = 'numeric';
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
        u.id = id + '-unit';
        descriptions.push(u.id);
        u.textContent = def.unit;
        ctl.append(u);
      }
      box.append(lab, ctl);
    }
    if (def.help || def.type === 'int') {
      const h = document.createElement('div');
      h.className = 'help';
      h.id = id + '-help';
      descriptions.push(h.id);
      h.textContent = def.type === 'int' ? `Range: ${def.min}–${def.max}${def.help ? '. ' + def.help : ''}` : def.help;
      box.append(h);
    }
    const status = document.createElement('div');
    status.className = 'status';
    status.id = id + '-status';
    status.setAttribute('role', 'status');
    if (def.type === 'mic') descriptions.push('mic-state');
    descriptions.push('save-hint');
    input.setAttribute('aria-describedby', [...descriptions, status.id].join(' '));
    input.disabled = true;
    box.append(status);
    host.append(box);
    const field = { def, input, status, revision: 0, edited: false };
    fieldEls.set(fid(def), field);
    input.addEventListener(def.type === 'int' ? 'input' : 'change', () => onFieldChange(def));
    if (def.type === 'int') {
      input.addEventListener('blur', () => { if (field.edited) commitNumber(def); });
      input.addEventListener('keydown', (e) => {
        if (e.key === 'Enter' && !e.isComposing) commitNumber(def);
      });
    }
  }
}

function readField(def) {
  const { input } = fieldEls.get(fid(def));
  if (def.type === 'bool') return input.checked;
  if (def.type === 'int') {
    return input.validity.valid ? input.valueAsNumber : null;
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
  if (!found) input.add(new Option(`Custom match: "${current}"`, current));
  input.value = current;
}

function writeField(def, value) {
  const { input } = fieldEls.get(fid(def));
  input.disabled = false;
  if (def.type === 'bool') input.checked = !!value;
  else if (def.type === 'mic') fillMicOptions(value || '');
  else input.value = value;
}

function setStatus(key, cls, text) {
  const f = fieldEls.get(key);
  if (!f) return;
  f.status.className = 'status ' + (cls || '');
  if (f.status.textContent !== text) f.status.textContent = text || '';
  clearTimeout(f.statusTimer);
  if (cls === 'saved') f.statusTimer = setTimeout(() => { f.status.textContent = ''; }, 2500);
}

// Keep drafts (including invalid and failed edits) separate from the send queue.
const dirty = new Map();
let saveTimer = null;
let savingConfig = false;

function commitNumber(def) {
  const k = fid(def);
  const f = fieldEls.get(k);
  clearTimeout(f.validationTimer);
  const { input } = f;
  if (readField(def) === null) {
    input.setAttribute('aria-invalid', 'true');
    setStatus(k, 'error', `Enter a whole number from ${def.min} to ${def.max}.`);
  } else if (dirty.has(k)) {
    flushConfig();
  }
}

function onFieldChange(def) {
  const k = fid(def);
  const f = fieldEls.get(k);
  f.revision++;
  f.edited = true;
  clearTimeout(f.validationTimer);
  f.input.removeAttribute('aria-invalid');
  const v = readField(def);
  if (v === null) {
    dirty.delete(k);
    setStatus(k, '', 'Not saved');
    f.validationTimer = setTimeout(() => commitNumber(def), 700);
    return;
  }
  dirty.set(k, { value: v, revision: f.revision });
  setStatus(k, 'saving', 'Auto-saving…');
  clearTimeout(saveTimer);
  saveTimer = setTimeout(() => { saveTimer = null; flushConfig(); }, 500);
}

async function flushConfig() {
  clearTimeout(saveTimer);
  saveTimer = null;
  if (savingConfig || !dirty.size) return;
  savingConfig = true;
  configRequest++; // discard refreshes started before this write
  const batch = new Map(dirty);
  dirty.clear();
  const partial = {};
  for (const [k, { value }] of batch) {
    const [sec, key] = k.split('.');
    (partial[sec] = partial[sec] || {})[key] = value;
  }
  try {
    const saved = await api('PUT', '/api/config', partial);
    for (const [k, { value, revision }] of batch) {
      const f = fieldEls.get(k);
      if (revision !== f.revision) continue;
      const got = saved[f.def.sec][f.def.key];
      f.edited = false;
      if (got !== value) {
        writeField(f.def, got);
        setStatus(k, 'adjusted', `Adjusted to ${got}`);
      } else setStatus(k, 'saved', 'Saved automatically');
    }
  } catch (e) {
    for (const [k, { revision }] of batch) {
      const f = fieldEls.get(k);
      if (revision !== f.revision) continue;
      setStatus(k, 'error', `Not saved: ${e.message} `);
      const retry = document.createElement('button');
      retry.textContent = 'Retry';
      retry.setAttribute('aria-label', `Retry saving ${f.def.label}`);
      retry.addEventListener('click', () => onFieldChange(f.def));
      f.status.append(retry);
    }
  } finally {
    savingConfig = false;
    if (dirty.size && !saveTimer) flushConfig();
  }
}

async function loadConfig() {
  if (savingConfig) return;
  const request = ++configRequest;
  try {
    const cfg = await api('GET', '/api/config');
    if (request !== configRequest) return;
    for (const [k, { def, input, edited }] of fieldEls) {
      if (edited || document.activeElement === input) continue;
      if (input.disabled) setStatus(k, '', '');
      writeField(def, cfg[def.sec][def.key]);
    }
  } catch (e) {
    if (request !== configRequest) return;
    for (const [k, f] of fieldEls) {
      if (f.input.disabled) setStatus(k, 'error', `Could not load: ${e.message}`);
    }
  }
}

async function loadMics() {
  const request = ++micRequest;
  const { input } = fieldEls.get('mic.match');
  const help = $(input.id + '-help');
  try {
    const list = await api('GET', '/api/mics');
    if (request !== micRequest) return;
    mics = Array.isArray(list) ? list : [];
    help.textContent = mics.length ? fieldEls.get('mic.match').def.help : 'No microphone inputs detected.';
  } catch (e) {
    if (request === micRequest) help.textContent = `Could not refresh inputs: ${e.message}`;
    return;
  }
  if (input.disabled) return;
  if (document.activeElement === input) {
    input.onblur = () => { input.onblur = null; fillMicOptions(input.value); };
  } else fillMicOptions(input.value);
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
    $('connection-info').textContent = e.message;
    return;
  }
  const d = st.device || {};
  if (d.connected) {
    const extra = [d.serial && `Serial: ${d.serial}`, d.transport && `Transport: ${d.transport}`,
      typeof d.brightness === 'number' ? `Brightness: ${d.brightness}` : null]
      .filter(Boolean).join(' · ');
    setDD('st-device', pill('Connected', 'on'));
    $('connection-info').textContent = extra || 'Connected';
  } else {
    $('connection-info').textContent = 'Connect the Car Thing via USB.';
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
let mirrorSocket = null;
let mirrorRetry;
let mirrorPaused = false;

function stopMirror(message = 'Connecting…') {
  clearTimeout(mirrorRetry);
  if (mirrorSocket) mirrorSocket.close();
  mirrorSocket = null;
  if (mirrorUrl) URL.revokeObjectURL(mirrorUrl);
  mirrorUrl = null;
  $('mirror-img').hidden = true;
  $('mirror-placeholder').hidden = false;
  $('mirror-placeholder').textContent = sessionDead ? 'Session expired' : mirrorPaused ? 'Mirror paused' : message;
  $('mirror-state').textContent = '';
}

function syncMirror() {
  if (document.hidden || !mirrorVisible || sessionDead || mirrorPaused) return stopMirror();
  if (mirrorSocket) return;
  clearTimeout(mirrorRetry);
  const ws = new WebSocket(`ws://${location.host}/api/device/mirror`, ['tuxthing', TOKEN]);
  mirrorSocket = ws;
  ws.onmessage = ({ data }) => {
    if (ws !== mirrorSocket) return;
    if (mirrorUrl) URL.revokeObjectURL(mirrorUrl);
    mirrorUrl = URL.createObjectURL(new Blob([data], { type: 'image/jpeg' }));
    $('mirror-img').src = mirrorUrl;
    $('mirror-img').hidden = false;
    $('mirror-placeholder').hidden = true;
    $('mirror-state').textContent = 'Up to 5 fps';
  };
  ws.onclose = ({ code }) => {
    if (ws !== mirrorSocket) return;
    stopMirror(code === 4004 ? 'Not connected' : 'Screen unavailable');
    mirrorRetry = setTimeout(syncMirror, 2000);
  };
}

$('pause').addEventListener('click', () => {
  mirrorPaused = !mirrorPaused;
  $('pause').textContent = mirrorPaused ? 'Resume mirror' : 'Pause mirror';
  syncMirror();
});

new IntersectionObserver((entries) => {
  mirrorVisible = entries[entries.length - 1].isIntersecting;
  syncMirror();
}).observe($('mirror-frame'));

// ---------------------------------------------------------------- macros

const SLOTS = ['1', '3', '4'];
const macroEls = {};
let savedMacros = null;
let savingMacros = false;
let testingMacro = null;

function buildMacros() {
  const host = $('macro-rows');
  $('macros-status').setAttribute('role', 'status');
  for (const slot of SLOTS) {
    const row = document.createElement('div');
    row.className = 'macro';
    row.innerHTML = `
      <div class="slot">Button ${slot}</div>
      <label>Label<input type="text" aria-label="Label for button ${slot}" placeholder="On-screen name" maxlength="40"></label>
      <label>Command<input type="text" aria-label="Command for button ${slot}" placeholder="e.g. discord" spellcheck="false" maxlength="4000"></label>
      <div class="btns">
        <button data-k="test" aria-label="Test saved command for button ${slot}">Test</button>
        <button data-k="clear" aria-label="Clear button ${slot} fields">Clear</button>
      </div>
      <div class="result" role="status" id="macro-result-${slot}"></div>`;
    const [label, command] = row.querySelectorAll('input');
    const result = row.querySelector('.result');
    const test = row.querySelector('[data-k=test]');
    const clear = row.querySelector('[data-k=clear]');
    const fields = { label, command, result, test, clear, revision: 0 };
    macroEls[slot] = fields;
    function edited() {
      fields.revision++;
      result.textContent = '';
      command.removeAttribute('aria-invalid');
      updateMacroControls();
    }
    for (const control of [label, command, test, clear]) {
      control.setAttribute('aria-describedby', `${result.id} macros-status`);
    }
    for (const inp of [label, command]) inp.addEventListener('input', edited);
    test.addEventListener('click', () => testMacro(slot));
    clear.addEventListener('click', () => {
      label.value = '';
      command.value = '';
      edited();
      label.focus();
    });
    host.append(row);
  }
  $('macros-save').addEventListener('click', saveMacros);
  const discard = document.createElement('button');
  discard.id = 'macros-discard';
  discard.textContent = 'Discard changes';
  discard.addEventListener('click', () => {
    for (const slot of Object.keys(changedMacros())) {
      fillMacro(slot);
      macroEls[slot].result.textContent = '';
      macroEls[slot].command.removeAttribute('aria-invalid');
    }
    updateMacroControls();
    setMacrosStatus('', 'Changes discarded.');
  });
  $('macros-save').after(discard);
  updateMacroControls();
}

function setMacrosStatus(cls, text) {
  const s = $('macros-status');
  s.className = 'status ' + cls;
  if (s.textContent !== text) s.textContent = text;
}

function changedMacros() {
  const out = {};
  for (const slot of SLOTS) {
    const { label, command } = macroEls[slot];
    const saved = savedMacros[slot];
    if (label.value !== saved.label || command.value !== saved.command) {
      out[slot] = { label: label.value.trim(), command: command.value };
    }
  }
  return out;
}

function updateMacroControls() {
  const changes = savedMacros && changedMacros();
  const dirty = changes && Object.keys(changes).length > 0;
  $('macros-save').disabled = !dirty || savingMacros || !!testingMacro;
  $('macros-discard').disabled = !dirty || savingMacros;
  for (const slot of SLOTS) {
    const { label, command, test, clear } = macroEls[slot];
    label.disabled = command.disabled = !savedMacros;
    clear.disabled = !savedMacros || (!label.value && !command.value);
    test.disabled = !savedMacros || savingMacros || !!testingMacro || !!changes[slot] || !command.value.trim();
    test.title = changes?.[slot] ? 'Save changes before testing' : 'Run the saved command on this PC';
  }
  if (!savedMacros) setMacrosStatus('', 'Loading macros…');
  else if (savingMacros) setMacrosStatus('saving', 'Saving macros…');
  else if (dirty) setMacrosStatus('adjusted', 'Unsaved changes. Save before testing.');
  else setMacrosStatus('saved', 'No unsaved changes.');
}

function fillMacro(slot) {
  const { label, command } = savedMacros[slot];
  macroEls[slot].label.value = label;
  macroEls[slot].command.value = command;
}

async function loadMacros() {
  try {
    savedMacros = await api('GET', '/api/macros');
    SLOTS.forEach(fillMacro);
    updateMacroControls();
  } catch (e) {
    setMacrosStatus('error', `Could not load macros: ${e.message}`);
  }
}

async function saveMacros() {
  if (!savedMacros || savingMacros || testingMacro) return;
  const changes = changedMacros();
  const revisions = {};
  for (const [slot, value] of Object.entries(changes)) {
    const { command, result, revision } = macroEls[slot];
    if (value.label && !value.command.trim() && !savedMacros[slot].command) {
      command.setAttribute('aria-invalid', 'true');
      result.className = 'result error';
      result.textContent = 'Enter a command or clear both fields to remove this macro.';
      command.focus();
      return;
    }
    revisions[slot] = revision;
  }
  savingMacros = true;
  updateMacroControls();
  try {
    const saved = await api('PUT', '/api/macros', changes);
    for (const slot of Object.keys(changes)) {
      savedMacros[slot] = saved[slot];
      if (macroEls[slot].revision === revisions[slot]) fillMacro(slot);
    }
  } catch (e) {
    savingMacros = false;
    updateMacroControls();
    setMacrosStatus('error', `Macros not saved: ${e.message}`);
    return;
  }
  savingMacros = false;
  updateMacroControls();
}

async function testMacro(slot) {
  const { result: el, revision, test } = macroEls[slot];
  if (test.disabled) return;
  testingMacro = slot;
  updateMacroControls();
  el.className = 'result';
  el.textContent = 'Running saved command…';
  try {
    const r = await api('POST', `/api/macros/test/${slot}`, { expected: savedMacros[slot].command });
    if (revision !== macroEls[slot].revision) return;
    if (r.phase === 'not_set') {
      el.className = 'result error';
      el.textContent = r.message || 'No saved command for this button.';
    } else if (r.phase === 'failed') {
      el.className = 'result error';
      el.textContent = `Failed${r.code != null ? ' (exit code ' + r.code + ')' : ''}.`;
    } else if (r.phase === 'started') {
      el.className = 'result ok';
      el.textContent = 'Command started.';
    } else {
      el.className = 'result ok';
      el.textContent = `Result: ${r.phase || JSON.stringify(r)}${r.code != null ? ' (exit code ' + r.code + ')' : ''}`;
    }
  } catch (e) {
    if (revision !== macroEls[slot].revision) return;
    el.className = 'result error';
    el.textContent = e.message;
  } finally {
    testingMacro = null;
    updateMacroControls();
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
    const previous = box.scrollTop;
    const text = lines.join('\n');
    if (box.textContent !== text) box.textContent = text;
    box.scrollTop = $('logs-scroll').checked ? box.scrollHeight : previous;
  } catch (e) {
    box.textContent = 'Could not load logs: ' + e.message;
  }
}

// ---------------------------------------------------------------- navigation and search

function trackNav() {
  const links = [...document.querySelectorAll('#nav a[href^="#"]')];
  const pages = links.map(link => ({ link, id: link.hash.slice(1), name: link.textContent }));
  const search = $('search');
  const rail = document.querySelector('aside');
  const jumps = [...document.querySelectorAll('.jump')];
  const motion = matchMedia('(prefers-reduced-motion: reduce)');

  // Account for font scaling, wrapping and the mobile tabs above the section links.
  function measureNav() {
    const offset = getComputedStyle(rail).position === 'sticky' ? $('nav').offsetTop : 0;
    const style = document.documentElement.style;
    style.setProperty('--rail-offset', `${-offset}px`);
    style.setProperty('--tabs-height', `${offset ? rail.offsetHeight - offset : 0}px`);
    style.setProperty('--jump-height', `${Math.max(...jumps.map(el => el.offsetHeight))}px`);
  }
  const sizes = new ResizeObserver(measureNav);
  for (const el of [rail, $('nav'), ...jumps]) sizes.observe(el);
  const keywords = {
    overview: 'live screen mirror status connection player version preview',
    knob: 'volume audio output stream playback skip',
    idle: 'idle dim clock backlight wake timer',
    mic: 'mic input mute audio',
    features: 'features lyrics stats cpu gpu memory',
    macros: 'commands buttons shortcuts shell',
    device: 'usb adb reinstall loader reboot stock restore restart connection serial transport',
    logs: 'errors journal diagnostics troubleshooting'
  };
  const index = [...links, ...document.querySelectorAll('.jump a')].map(link => {
    const target = $(link.hash.slice(1));
    return { target, label: link.textContent, terms: keywords[target.id] || '' };
  });
  for (const def of FIELDS) {
    const input = fieldEls.get(fid(def)).input;
    const target = input.closest('section');
    index.push({ target, input, label: def.label, terms: [def.help, def.unit, def.key, def.sec].join(' ') });
  }

  function showPage(focus = true) {
    const target = $(location.hash.slice(1));
    const page = pages.find(p => $(p.id).contains(target)) || pages[0];
    search.value = '';
    $('results').hidden = true;
    $('heading').textContent = page.name;
    document.title = `${page.name} · TuxThing settings`;
    $('save-hint').hidden = !$(page.id).querySelector('.fields');
    for (const p of pages) {
      $(p.id).hidden = p !== page;
      if (p === page) p.link.setAttribute('aria-current', 'page');
      else p.link.removeAttribute('aria-current');
    }
    measureNav();
    if (page.id === 'system') loadLogs();
    if (target?.matches('section.card')) {
      target.tabIndex = -1;
      if (focus) target.focus({ preventScroll: true });
      target.scrollIntoView({ behavior: focus && !motion.matches ? 'smooth' : 'instant' });
    } else if (focus) {
      $('heading').focus({ preventScroll: true });
      window.scrollTo({ top: 0, behavior: motion.matches ? 'instant' : 'smooth' });
    }
  }

  function filter() {
    const query = search.value.toLowerCase().trim();
    if (!query) {
      showPage(false);
      window.scrollTo(0, 0);
      return;
    }
    for (const p of pages) {
      $(p.id).hidden = true;
      p.link.removeAttribute('aria-current');
    }
    $('heading').textContent = 'Search results';
    $('save-hint').hidden = true;
    $('results').hidden = false;
    $('matches').replaceChildren();
    const words = query.split(/\s+/);
    for (const { target, label, input, terms } of index) {
      const page = pages.find(p => $(p.id).contains(target));
      const text = `${page.name} ${label} ${terms}`.toLowerCase();
      if (!words.every(w => text.includes(w))) continue;
      const button = document.createElement('button');
      button.textContent = target.id === page.id ? label : `${page.name}  /  ${label}`;
      button.onclick = () => {
        const hash = '#' + target.id;
        if (location.hash !== hash) history.pushState(null, '', hash);
        showPage();
        if (input) {
          input.focus({ preventScroll: true });
          input.scrollIntoView({ block: 'center', behavior: motion.matches ? 'instant' : 'smooth' });
        }
      };
      $('matches').append(button);
    }
    const n = $('matches').childElementCount;
    $('count').textContent = n ? `${n} ${n === 1 ? 'match' : 'matches'}` : 'No matches. Try “volume”, “sleep” or “lyrics”.';
    window.scrollTo(0, 0);
  }
  search.addEventListener('input', filter);
  search.addEventListener('focus', () => {
    if (search.getBoundingClientRect().top < 0) window.scrollTo(0, 0);
  });
  search.addEventListener('keydown', e => {
    if (e.key === 'Enter' && !$('results').hidden) $('matches').firstElementChild?.click();
  });
  document.addEventListener('keydown', e => {
    if (e.ctrlKey || e.metaKey || e.altKey || $('confirm').open) return;
    if (e.key === '/' && !e.target.matches('input, textarea, select')) {
      e.preventDefault();
      search.focus();
      search.select();
    } else if (e.key === 'Escape' && !$('results').hidden) {
      e.preventDefault();
      showPage();
    }
  });
  for (const link of [...links, ...document.querySelectorAll('.jump a')]) link.addEventListener('click', e => {
    if (e.ctrlKey || e.metaKey || e.altKey || e.shiftKey) return;
    e.preventDefault();
    if (location.hash !== link.hash) history.pushState(null, '', link.hash);
    showPage();
  });
  document.querySelector('.skip').onclick = e => {
    e.preventDefault();
    $('heading').focus();
  };
  window.addEventListener('hashchange', () => showPage());
  showPage(false);
}

// ---------------------------------------------------------------- boot + timers

buildFields();
buildMacros();
buildActions();
trackNav();
$('logs-refresh').addEventListener('click', loadLogs);

async function refreshAll() {
  await Promise.all([loadConfig(), loadStatus(), loadMics(), loadMacros()]);
}
refreshAll();

window.addEventListener('beforeunload', (e) => {
  const pendingConfig = [...fieldEls.values()].some(f => f.edited);
  const pendingMacros = savingMacros || (savedMacros && Object.keys(changedMacros()).length);
  if (!pendingConfig && !pendingMacros) return;
  e.preventDefault();
  e.returnValue = true;
});

window.addEventListener('focus', () => { if (!sessionDead) { loadConfig(); loadStatus(); loadMics(); } });
document.addEventListener('visibilitychange', syncMirror);
window.addEventListener('pagehide', () => stopMirror());
window.addEventListener('pageshow', syncMirror);

setInterval(() => { if (!document.hidden && !sessionDead) loadStatus(); }, 3000);
setInterval(() => { if (!document.hidden && !sessionDead && !$('system').hidden && $('logs-auto').checked) loadLogs(); }, 5000);
