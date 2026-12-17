'use strict';
// v2: pages, gestures, mic, macros, lyrics, stats. Run: node --test web/test/
const test = require('node:test');
const assert = require('node:assert');
const CTP = require('../controls.js');

const T0 = 1000000;
const SERVER_T0 = 1797444437563;
const SPOT = 'org.mpris.MediaPlayer2.spotify';
const BAR = { left: 472, width: 300 };

function mkPlayer(over) {
  return Object.assign({
    id: SPOT, name: 'Spotify', status: 'Playing',
    title: 'Song', artist: 'Artist', album: 'Album',
    artUrl: '/art?u=x', iconUrl: null,
    lengthMs: 200000, positionMs: 60000, positionAt: SERVER_T0, rate: 1.0,
    canSeek: true, canGoNext: true, canGoPrevious: true, canPlayPause: true
  }, over || {});
}

function mkState(over) {
  return Object.assign({
    type: 'state', serverTime: SERVER_T0,
    volume: { level: 40, muted: false }, volumeAck: 0,
    players: [{ id: SPOT, name: 'Spotify' }], pinned: null,
    mic: { present: true, muted: false, name: 'USBMIC+' },
    player: mkPlayer()
  }, over || {});
}

function setup(opts) {
  opts = opts || {};
  const ctl = CTP.createControls({ device: !!opts.device, now: T0 });
  ctl.onMessage({ type: 'hello', serverTime: SERVER_T0, config: CTP.DEFAULT_CONFIG }, T0);
  ctl.onMessage(mkState(opts.state), T0);
  ctl.takeCommands();
  return ctl;
}

function swipe(ctl, dx, now, dy) {
  ctl.pointerDown(400, 240, null, null, now);
  ctl.pointerMove(400 + dx / 2, 240 + (dy || 0) / 2, now + 50);
  return ctl.pointerUp(400 + dx, 240 + (dy || 0), now + 150);
}

// ------------------------------------------------------------------ pages

test('classifySwipe thresholds', () => {
  const cs = CTP.classifySwipe;
  assert.strictEqual(cs(-80, 5, 200), 1);    // left → next
  assert.strictEqual(cs(80, -5, 200), -1);   // right → previous
  assert.strictEqual(cs(-59, 0, 200), 0);    // too short
  assert.strictEqual(cs(-80, 0, 600), 0);    // too slow
  assert.strictEqual(cs(-80, 60, 200), 0);   // too vertical
  assert.strictEqual(cs(-100, 60, 200), 1);  // slope 0.6 ok
});

test('swipes cycle pages with wrap and send subscribe on every change', () => {
  const ctl = setup();
  assert.strictEqual(swipe(ctl, -100, T0 + 1000), 'swipe-next');
  assert.strictEqual(ctl.getPage(), 'lyrics');
  assert.deepStrictEqual(ctl.takeCommands(), [{ type: 'subscribe', topics: ['lyrics'] }]);
  swipe(ctl, -100, T0 + 2000);
  assert.strictEqual(ctl.render(T0 + 2200).view, 'stats');
  assert.deepStrictEqual(ctl.takeCommands(), [{ type: 'subscribe', topics: ['stats'] }]);
  swipe(ctl, -100, T0 + 3000); // wraps
  assert.strictEqual(ctl.getPage(), 'nowplaying');
  assert.deepStrictEqual(ctl.takeCommands(), [{ type: 'subscribe', topics: [] }]);
  swipe(ctl, 100, T0 + 4000); // right from nowplaying wraps to stats
  assert.strictEqual(ctl.getPage(), 'stats');
  // a vertical drag is not a swipe
  assert.strictEqual(swipe(ctl, 10, T0 + 5000, 120), null);
  assert.strictEqual(ctl.getPage(), 'stats');
});

test('Back → nowplaying from any page; pageStep for preview keys', () => {
  const ctl = setup();
  ctl.pageStep(1, T0 + 100);
  ctl.pageStep(1, T0 + 200);
  assert.strictEqual(ctl.getPage(), 'stats');
  ctl.pageStep(-1, T0 + 300);
  assert.strictEqual(ctl.getPage(), 'lyrics');
  ctl.takeCommands();
  ctl.keyDown('Escape', false, T0 + 400);
  ctl.keyUp('Escape', T0 + 450);
  assert.strictEqual(ctl.getPage(), 'nowplaying');
  assert.deepStrictEqual(ctl.takeCommands(), [{ type: 'subscribe', topics: [] }]);
  // Back on nowplaying sends nothing
  ctl.keyDown('Escape', false, T0 + 500);
  assert.deepStrictEqual(ctl.takeCommands(), []);
});

test('current subscription re-sent after every hello', () => {
  const ctl = setup();
  ctl.setPage('stats', T0 + 100);
  ctl.takeCommands();
  ctl.onDisconnect(T0 + 200);
  ctl.onMessage({ type: 'hello', serverTime: SERVER_T0 + 1000 }, T0 + 1200);
  assert.deepStrictEqual(ctl.takeCommands(), [{ type: 'subscribe', topics: ['stats'] }]);
});

test('auto-clock only from nowplaying; lyrics/stats stay put; dim on every page', () => {
  const ctl = setup({ device: true, state: { player: mkPlayer({ status: 'Paused' }) } });
  ctl.setPage('lyrics', T0);
  ctl.tick(T0 + 60000);
  assert.strictEqual(ctl.render(T0 + 60000).view, 'lyrics');
  ctl.takeCommands();
  ctl.tick(T0 + 600000);
  assert.strictEqual(ctl.isDimmed(), true);
  assert.deepStrictEqual(ctl.takeCommands(), [{ type: 'backlight', on: false }]);
  // swipe while dimmed is wake-only
  swipe(ctl, -100, T0 + 700000);
  assert.strictEqual(ctl.getPage(), 'lyrics');
  assert.deepStrictEqual(ctl.takeCommands(), [{ type: 'backlight', on: true }]);

  const c2 = setup({ state: { player: mkPlayer({ status: 'Paused' }) } });
  c2.tick(T0 + 30000);
  assert.strictEqual(c2.render(T0 + 30000).view, 'clock');
  // swipe on auto-clock only wakes (back to nowplaying, no page change)
  swipe(c2, -100, T0 + 31000);
  assert.strictEqual(c2.getPage(), 'nowplaying');
  assert.strictEqual(c2.render(T0 + 31200).view, 'nowplaying');
  assert.deepStrictEqual(c2.takeCommands(), []);
});

test('long-press knob on lyrics page does not enter seek mode; knob = volume there', () => {
  const ctl = setup();
  ctl.setPage('lyrics', T0);
  ctl.takeCommands();
  ctl.keyDown('Enter', false, T0 + 100);
  ctl.tick(T0 + 800);
  ctl.keyUp('Enter', T0 + 900);
  assert.strictEqual(ctl.isSeeking(), false);
  ctl.knob(1, T0 + 1000);
  assert.deepStrictEqual(ctl.takeCommands().map((c) => c.type), ['volume_step']);
});

test('page change leaves seek mode keeping position', () => {
  const ctl = setup();
  ctl.keyDown('Enter', false, T0);
  ctl.tick(T0 + 600);
  ctl.keyUp('Enter', T0 + 650);
  ctl.knob(1, T0 + 1000);
  ctl.knob(1, T0 + 1050); // throttled → pending
  ctl.takeCommands();
  swipe(ctl, -100, T0 + 1060);
  assert.strictEqual(ctl.isSeeking(), false);
  assert.deepStrictEqual(ctl.takeCommands(), [
    { type: 'seek_to', position_ms: 71050 },
    { type: 'subscribe', topics: ['lyrics'] }
  ]);
});

// ------------------------------------------------------------------ buttons

test('long-press 1/3/4 → macro; short presses unchanged', () => {
  const ctl = setup();
  for (const [code, slot] of [['Digit1', 1], ['Digit3', 3], ['Digit4', 4]]) {
    ctl.keyDown(code, false, T0);
    ctl.tick(T0 + 600);
    assert.deepStrictEqual(ctl.takeCommands(), [{ type: 'macro', slot: slot }]);
    ctl.keyUp(code, T0 + 900);
    assert.deepStrictEqual(ctl.takeCommands(), []);
  }
  ctl.keyDown('Digit1', false, T0 + 2000); ctl.keyUp('Digit1', T0 + 2100);
  ctl.keyDown('Digit3', false, T0 + 2200); ctl.keyUp('Digit3', T0 + 2300);
  ctl.keyDown('Digit4', false, T0 + 2400); ctl.keyUp('Digit4', T0 + 2500);
  assert.deepStrictEqual(ctl.takeCommands().map((c) => c.type), ['previous', 'next', 'cycle_player']);
});

test('macro long-press while auto-clock is wake-only', () => {
  const ctl = setup({ state: { player: mkPlayer({ status: 'Stopped' }) } });
  ctl.tick(T0 + 30000);
  ctl.keyDown('Digit1', false, T0 + 31000);
  ctl.tick(T0 + 32000);
  ctl.keyUp('Digit1', T0 + 32100);
  assert.deepStrictEqual(ctl.takeCommands(), []);
});

// ------------------------------------------------------------------ touch on nowplaying

test('tap art = play_pause; small jitter still a tap; drag is not', () => {
  const ctl = setup();
  ctl.pointerDown(200, 200, 'art', null, T0);
  assert.strictEqual(ctl.pointerUp(205, 210, T0 + 120), 'tap-art');
  assert.deepStrictEqual(ctl.takeCommands(), [{ type: 'play_pause' }]);
  ctl.pointerDown(200, 200, 'art', null, T0 + 1000);
  assert.strictEqual(ctl.pointerUp(240, 200, T0 + 1100), 'drag-cancel'); // short horizontal drag snaps back
  assert.deepStrictEqual(ctl.takeCommands(), []);
  // swipe starting on the art changes page instead
  ctl.pointerDown(300, 200, 'art', null, T0 + 2000);
  assert.strictEqual(ctl.pointerUp(150, 205, T0 + 2200), 'swipe-next');
});

test('unarmed drag starting on the progress bar is a normal page swipe (no seek)', () => {
  const ctl = setup();
  ctl.pointerDown(BAR.left + 150, 240, 'progress', BAR, T0);
  ctl.pointerMove(BAR.left + 60, 240, T0 + 50);
  assert.deepStrictEqual(ctl.render(T0 + 50).drag, { dx: -90 });
  assert.strictEqual(ctl.pointerUp(BAR.left + 40, 240, T0 + 100), 'swipe-next');
  assert.deepStrictEqual(ctl.takeCommands().map((c) => c.type), ['subscribe']);
});

test('progress bar ignores touches when !canSeek or no length (falls back to swipe)', () => {
  const ctl = setup({ state: { player: mkPlayer({ canSeek: false }) } });
  ctl.pointerDown(BAR.left + 150, 240, 'progress', BAR, T0);
  assert.strictEqual(ctl.isScrubbing(), false);
  assert.deepStrictEqual(ctl.takeCommands(), []);
  assert.strictEqual(ctl.pointerUp(BAR.left + 40, 240, T0 + 100), 'swipe-next');

  const c2 = setup({ state: { player: mkPlayer({ lengthMs: null }) } });
  c2.pointerDown(BAR.left + 150, 240, 'progress', BAR, T0);
  assert.strictEqual(c2.isScrubbing(), false);
});

test('tap volume overlay while visible = mute_toggle; ignored when hidden', () => {
  const ctl = setup();
  ctl.pointerDown(400, 240, 'volume', null, T0);
  assert.strictEqual(ctl.pointerUp(400, 240, T0 + 80), null);
  assert.deepStrictEqual(ctl.takeCommands(), []);
  ctl.knob(1, T0 + 1000);
  ctl.takeCommands();
  ctl.pointerDown(400, 240, 'volume', null, T0 + 1200);
  assert.strictEqual(ctl.pointerUp(400, 240, T0 + 1280), 'tap-volume');
  assert.deepStrictEqual(ctl.takeCommands(), [{ type: 'mute_toggle' }]);
  assert.strictEqual(ctl.render(T0 + 2500).volume.visible, true); // overlay kept alive
});

test('touches are input: reset auto-clock timer; tap on auto-clock only wakes', () => {
  const ctl = setup({ state: { player: mkPlayer({ status: 'Paused' }) } });
  ctl.pointerDown(100, 100, null, null, T0 + 20000);
  ctl.pointerUp(100, 100, T0 + 20100);
  ctl.tick(T0 + 30000);
  assert.strictEqual(ctl.render(T0 + 30000).view, 'nowplaying');
  ctl.tick(T0 + 50100);
  assert.strictEqual(ctl.render(T0 + 50100).view, 'clock');
  ctl.pointerDown(200, 200, 'art', null, T0 + 51000);
  ctl.pointerUp(200, 200, T0 + 51050);
  assert.deepStrictEqual(ctl.takeCommands(), []); // no play_pause
  assert.strictEqual(ctl.render(T0 + 51050).view, 'nowplaying');
});

// ------------------------------------------------------------------ mic / toasts

test('mic badge + toast on change only (not first state)', () => {
  const ctl = CTP.createControls({ now: T0 });
  ctl.onMessage({ type: 'hello', serverTime: SERVER_T0 }, T0);
  ctl.onMessage(mkState({ mic: { present: true, muted: true } }), T0);
  let r = ctl.render(T0);
  assert.strictEqual(r.micMuted, true);
  assert.strictEqual(r.toast, null);
  ctl.onMessage(mkState({ mic: { present: true, muted: true } }), T0 + 100);
  assert.strictEqual(ctl.render(T0 + 100).toast, null);
  ctl.onMessage(mkState({ mic: { present: true, muted: false } }), T0 + 200);
  r = ctl.render(T0 + 200);
  assert.strictEqual(r.toast, 'Mic live');
  assert.strictEqual(r.toastKind, 'mic-live');
  assert.strictEqual(r.micMuted, false);
  ctl.onMessage(mkState({ mic: { present: true, muted: true } }), T0 + 300);
  assert.strictEqual(ctl.render(T0 + 300).toast, 'Mic muted');
  // not present → no badge even if muted flag set, and no toast for it
  ctl.onMessage(mkState({ mic: { present: false, muted: false } }), T0 + 5000);
  r = ctl.render(T0 + 5000);
  assert.strictEqual(r.micMuted, false);
  assert.strictEqual(r.toast, null);
  ctl.onMessage(mkState({ mic: { present: false, muted: true } }), T0 + 5100);
  assert.strictEqual(ctl.render(T0 + 5100).micMuted, false);
});

test('server toast and macro_result toasts', () => {
  const ctl = setup();
  ctl.onMessage({ type: 'toast', text: 'Mic not connected' }, T0);
  assert.strictEqual(ctl.render(T0).toast, 'Mic not connected');
  ctl.onMessage({ type: 'macro_result', slot: 1, label: 'Open Discord', phase: 'started' }, T0 + 100);
  assert.strictEqual(ctl.render(T0 + 100).toast, '▶ Open Discord');
  ctl.onMessage({ type: 'macro_result', slot: 1, label: 'Open Discord', phase: 'failed', code: 1 }, T0 + 200);
  const r = ctl.render(T0 + 200);
  assert.strictEqual(r.toast, '✗ Open Discord failed');
  assert.strictEqual(r.toastKind, 'error');
  assert.strictEqual(ctl.onMessage({ type: 'weird' }, T0), false);
});

// ------------------------------------------------------------------ lyrics

test('lyricsIndex picks last line with t ≤ position', () => {
  const lines = [{ t: 1000 }, { t: 5000 }, { t: 9000 }];
  assert.strictEqual(CTP.lyricsIndex(lines, 0), -1);
  assert.strictEqual(CTP.lyricsIndex(lines, 1000), 0);
  assert.strictEqual(CTP.lyricsIndex(lines, 4999), 0);
  assert.strictEqual(CTP.lyricsIndex(lines, 5000), 1);
  assert.strictEqual(CTP.lyricsIndex(lines, 99999), 2);
  assert.strictEqual(CTP.lyricsIndex([], 5), -1);
});

test('lyrics model: status texts, trackKey matching, current line follows extrapolated position', () => {
  const ctl = setup();
  ctl.setPage('lyrics', T0);
  const key = SPOT + '|Song|Artist';
  assert.strictEqual(CTP.trackKeyOf(mkPlayer()), key);
  let L = ctl.render(T0).lyrics;
  assert.strictEqual(L.status, 'loading');
  assert.strictEqual(L.text, 'Loading lyrics…');

  ctl.onMessage({ type: 'lyrics', trackKey: 'other|x|y', status: 'ok', lines: [{ t: 0, text: 'nope' }] }, T0);
  assert.strictEqual(ctl.render(T0).lyrics.status, 'loading');

  ctl.onMessage({ type: 'lyrics', trackKey: key, status: 'none' }, T0);
  assert.strictEqual(ctl.render(T0).lyrics.text, 'No synced lyrics');
  ctl.onMessage({ type: 'lyrics', trackKey: key, status: 'error' }, T0);
  assert.strictEqual(ctl.render(T0).lyrics.text, 'Couldn’t load lyrics');

  ctl.onMessage({ type: 'lyrics', trackKey: key, status: 'ok', lines: [
    { t: 70000, text: 'c' }, { t: 50000, text: 'a' }, { t: 61000, text: 'b' }] }, T0);
  L = ctl.render(T0).lyrics; // position 60000 → 'a'
  assert.strictEqual(L.status, 'ok');
  assert.deepStrictEqual(L.lines.map((l) => l.text), ['a', 'b', 'c']);
  assert.strictEqual(L.index, 0);
  assert.strictEqual(ctl.render(T0 + 1000).lyrics.index, 1);  // 61000
  assert.strictEqual(ctl.render(T0 + 10000).lyrics.index, 2); // 70000

  // track changes → old lyrics not shown
  ctl.onMessage(mkState({ player: mkPlayer({ title: 'Next song' }) }), T0 + 20000);
  assert.strictEqual(ctl.render(T0 + 20000).lyrics.status, 'loading');
  // lyrics that raced ahead of the state are kept and shown once the state arrives
  ctl.onMessage({ type: 'lyrics', trackKey: SPOT + '|Third|Artist', status: 'none' }, T0 + 21000);
  ctl.onMessage(mkState({ player: mkPlayer({ title: 'Third' }) }), T0 + 21100);
  assert.strictEqual(ctl.render(T0 + 21100).lyrics.status, 'none');
});

test('lyrics: no player → "Nothing playing"; lyrics model available on every page', () => {
  const ctl = setup({ state: { player: null, players: [] } });
  assert.strictEqual(ctl.render(T0).lyrics.text, 'Nothing playing');
  assert.strictEqual(ctl.render(T0).stats.sample, null);
  ctl.setPage('lyrics', T0);
  assert.strictEqual(ctl.render(T0).view, 'lyrics');
  assert.strictEqual(ctl.render(T0).lyrics.text, 'Nothing playing');
});

// ------------------------------------------------------------------ stats

function statsMsg(i, gpu) {
  return { type: 'stats', t: SERVER_T0 + i * 1000,
    cpu: { load: 10 + i, temp: i % 2 ? null : 50 },
    gpu: gpu === undefined ? { load: 5, temp: 40, vramUsedMb: 1024, vramTotalMb: 8192 } : gpu,
    ram: { usedMb: 4096, totalMb: 16384 } };
}

test('ring buffer keeps last N', () => {
  const r = CTP.createRing(3);
  [1, 2, null, 4, 'x'].forEach((v) => r.push(v));
  assert.deepStrictEqual(r.values(), [null, 4, null]);
  r.clear();
  assert.deepStrictEqual(r.values(), []);
});

test('stats history: 60 samples, resets when page opened, ignored off-page, gpu null', () => {
  const ctl = setup();
  ctl.onMessage(statsMsg(0), T0); // not on stats page → ignored
  ctl.setPage('stats', T0);
  let S = ctl.render(T0).stats;
  assert.strictEqual(S.sample, null);
  assert.deepStrictEqual(S.hist.cpu, []);
  for (let i = 0; i < 70; i++) ctl.onMessage(statsMsg(i), T0 + i * 1000);
  S = ctl.render(T0 + 70000).stats;
  assert.strictEqual(S.hist.cpu.length, 60);
  assert.strictEqual(S.hist.cpu[59], 79);
  assert.strictEqual(S.hist.cpuTemp[59], null);
  assert.strictEqual(S.hist.ram[59], 25);
  assert.strictEqual(S.sample.gpu.load, 5);
  const v = S.version;
  ctl.onMessage(statsMsg(80, null), T0 + 80000);
  S = ctl.render(T0 + 80000).stats;
  assert.strictEqual(S.version, v + 1);
  assert.strictEqual(S.sample.gpu, null);
  assert.strictEqual(S.hist.gpu[59], null);
  // leave and come back: history starts empty
  ctl.setPage('nowplaying', T0 + 81000);
  ctl.setPage('stats', T0 + 82000);
  assert.deepStrictEqual(ctl.render(T0 + 82000).stats.hist.cpu, []);
});

test('stats formatters and sparkline points', () => {
  assert.strictEqual(CTP.formatPct(37.6), '38%');
  assert.strictEqual(CTP.formatPct(null), '—');
  assert.strictEqual(CTP.formatTemp(54.1), '54°C');
  assert.strictEqual(CTP.formatTemp(undefined), '—');
  assert.strictEqual(CTP.formatGb(5120), '5.0 GB');
  assert.strictEqual(CTP.formatGb(128000), '125 GB');
  assert.strictEqual(CTP.formatGb(null), '—');
  assert.strictEqual(CTP.sparkPoints([], 100, 50, 0, 100, 60), '');
  assert.strictEqual(CTP.sparkPoints([0, 100], 100, 50, 0, 100, 3), '50,50 100,0');
  assert.strictEqual(CTP.sparkPoints([null, 50], 100, 50, 0, 100, 3), '100,25');
});
