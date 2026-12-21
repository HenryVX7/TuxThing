'use strict';
// Run: node --test web/test/
const test = require('node:test');
const assert = require('node:assert');
const CTP = require('../controls.js');

const T0 = 1000000;
const SERVER_T0 = 1797444437563;

test('device recovery waits through failed retries and ignores stale health replies', () => {
  const ctl = CTP.createControls({ device: true, now: T0 });
  ctl.onHello({}, T0);
  ctl.onDisconnect(T0 + 1000);
  ctl.onDisconnect(T0 + 12000);
  assert.strictEqual(ctl.recoveryDue(T0 + 15000), false);
  assert.strictEqual(ctl.recoveryDue(T0 + 16000), true);
  ctl.onHello({}, T0 + 16100);
  assert.strictEqual(ctl.recoveryDue(T0 + 16200), false);
  ctl.onDisconnect(T0 + 16300);
  assert.strictEqual(ctl.recoveryDue(T0 + 16400), false);
  assert.strictEqual(CTP.createControls({ now: T0 }).recoveryDue(T0 + 60000), false);
});

function mkPlayer(over) {
  return Object.assign({
    id: 'org.mpris.MediaPlayer2.spotify', name: 'Spotify', status: 'Playing',
    title: 'Song', artist: 'Artist', album: 'Album',
    artUrl: '/art?u=x', iconUrl: '/icon/org.mpris.MediaPlayer2.spotify',
    lengthMs: 200000, positionMs: 60000, positionAt: SERVER_T0, rate: 1.0,
    canSeek: true, canGoNext: true, canGoPrevious: true, canPlayPause: true
  }, over || {});
}

function mkState(over) {
  return Object.assign({
    type: 'state', serverTime: SERVER_T0,
    volume: { level: 40, muted: false }, volumeAck: 0,
    players: [{ id: 'org.mpris.MediaPlayer2.spotify', name: 'Spotify' },
      { id: 'org.mpris.MediaPlayer2.firefox', name: 'Firefox' }],
    pinned: null, player: mkPlayer()
  }, over || {});
}

// Connected controller with a playing player; server time == SERVER_T0 at local T0.
function setup(opts) {
  opts = opts || {};
  const ctl = CTP.createControls({ device: !!opts.device, now: T0 });
  ctl.onHello({ type: 'hello', serverTime: SERVER_T0, config: CTP.DEFAULT_CONFIG }, T0);
  ctl.onState(mkState(opts.state), T0);
  ctl.takeCommands();
  return ctl;
}

function types(cmds) { return cmds.map((c) => c.type); }

// ------------------------------------------------------------------ keys

test('Enter short press → play_pause on keyup', () => {
  const ctl = setup();
  assert.strictEqual(ctl.keyDown('Enter', false, T0), true);
  assert.deepStrictEqual(ctl.takeCommands(), []);
  ctl.tick(T0 + 200);
  ctl.keyUp('Enter', T0 + 300);
  assert.deepStrictEqual(ctl.takeCommands(), [{ type: 'play_pause' }]);
  assert.strictEqual(ctl.isSeeking(), false);
});

test('Digit2 short → play_pause, long → mute_toggle', () => {
  const ctl = setup();
  ctl.keyDown('Digit2', false, T0);
  ctl.keyUp('Digit2', T0 + 100);
  assert.deepStrictEqual(ctl.takeCommands(), [{ type: 'play_pause' }]);

  ctl.keyDown('Digit2', false, T0 + 1000);
  ctl.tick(T0 + 1599);
  assert.deepStrictEqual(ctl.takeCommands(), []);
  ctl.tick(T0 + 1600);
  assert.deepStrictEqual(ctl.takeCommands(), [{ type: 'mute_toggle' }]);
  assert.strictEqual(ctl.render(T0 + 1600).volume.visible, true);
  ctl.keyUp('Digit2', T0 + 2500); // swallowed
  assert.deepStrictEqual(ctl.takeCommands(), []);
});

test('long press fires at threshold without keyup, keyup swallowed (Enter → seek)', () => {
  const ctl = setup();
  ctl.keyDown('Enter', false, T0);
  ctl.tick(T0 + 600);
  assert.strictEqual(ctl.isSeeking(), true);
  ctl.keyUp('Enter', T0 + 900);
  assert.deepStrictEqual(ctl.takeCommands(), []);
  assert.strictEqual(ctl.isSeeking(), true);
});

test('long press detected on keyup even if tick was late', () => {
  const ctl = setup();
  ctl.keyDown('Digit2', false, T0);
  ctl.keyUp('Digit2', T0 + 700);
  assert.deepStrictEqual(ctl.takeCommands(), [{ type: 'mute_toggle' }]);
});

test('repeat keydowns are ignored', () => {
  const ctl = setup();
  ctl.keyDown('Digit3', false, T0);
  ctl.keyDown('Digit3', true, T0 + 500);
  ctl.keyDown('Digit3', true, T0 + 550);
  ctl.keyUp('Digit3', T0 + 580);
  assert.deepStrictEqual(ctl.takeCommands(), [{ type: 'next' }]);

  ctl.keyDown('Digit2', false, T0 + 1000);
  ctl.keyDown('Digit2', true, T0 + 1100);
  ctl.keyUp('Digit2', T0 + 1200);
  assert.deepStrictEqual(ctl.takeCommands(), [{ type: 'play_pause' }]);
});

test('buttons 1/3 map to previous/next; unknown keys not handled', () => {
  const ctl = setup();
  ctl.keyDown('Digit1', false, T0); ctl.keyUp('Digit1', T0 + 50);
  ctl.keyDown('Digit3', false, T0 + 100); ctl.keyUp('Digit3', T0 + 150);
  assert.deepStrictEqual(types(ctl.takeCommands()), ['previous', 'next']);
  assert.strictEqual(ctl.keyDown('KeyQ', false, T0), false);
});

// ------------------------------------------------------------------ wheel

test('wheel direction rule', () => {
  const wd = CTP.wheelDirection;
  assert.strictEqual(wd(0, 100), -1);   // deltaY > 0 → DOWN
  assert.strictEqual(wd(0, -100), 1);   // deltaY < 0 → UP
  assert.strictEqual(wd(100, 0), 1);    // |dx|>|dy|, dx > 0 → UP
  assert.strictEqual(wd(-100, 0), -1);  // dx < 0 → DOWN
  assert.strictEqual(wd(50, 80), -1);   // |dy| wins → DOWN
  assert.strictEqual(wd(-80, 50), -1);  // |dx| wins, dx<0 → DOWN
  assert.strictEqual(wd(80, 80), -1);   // tie → Y rule
  assert.strictEqual(wd(0, 0), 0);      // no movement ignored
});

test('one wheel event = one volume_step', () => {
  const ctl = setup();
  ctl.wheel(0, -53, T0);
  ctl.wheel(0, 53, T0 + 10);
  const cmds = ctl.takeCommands();
  assert.deepStrictEqual(cmds, [
    { type: 'volume_step', id: 1, steps: 1 },
    { type: 'volume_step', id: 2, steps: -1 }
  ]);
});

// ------------------------------------------------------------------ volume

test('volume display = level + pending steps; acks drop pending', () => {
  const ctl = setup();
  ctl.knob(1, T0); ctl.knob(1, T0 + 10); ctl.knob(1, T0 + 20);
  assert.strictEqual(ctl.volumeDisplay().level, 46);
  assert.strictEqual(ctl.render(T0 + 20).volume.visible, true);
  // server applied id 1 → level 42
  ctl.onState(mkState({ volume: { level: 42, muted: false }, volumeAck: 1 }), T0 + 30);
  assert.strictEqual(ctl.volumeDisplay().level, 46);
  assert.strictEqual(ctl.pendingVolume().length, 2);
  ctl.onState(mkState({ volume: { level: 46, muted: false }, volumeAck: 3 }), T0 + 40);
  assert.strictEqual(ctl.volumeDisplay().level, 46);
  assert.strictEqual(ctl.pendingVolume().length, 0);
});

test('volume display clamps to 0..100 (per step, like the server)', () => {
  const ctl = setup({ state: { volume: { level: 98, muted: false } } });
  ctl.knob(1, T0); ctl.knob(1, T0 + 1); ctl.knob(1, T0 + 2);
  assert.strictEqual(ctl.volumeDisplay().level, 100);
  ctl.knob(-1, T0 + 3);
  assert.strictEqual(ctl.volumeDisplay().level, 98); // 100 (capped) − 2

  const low = setup({ state: { volume: { level: 2, muted: false } } });
  low.knob(-1, T0); low.knob(-1, T0 + 1);
  assert.strictEqual(low.volumeDisplay().level, 0);
});

test('stale / out-of-order acks do not resurrect or double-count', () => {
  const ctl = setup();
  ctl.knob(1, T0); ctl.knob(1, T0 + 1); ctl.knob(1, T0 + 2); // ids 1..3
  ctl.onState(mkState({ volume: { level: 46, muted: false }, volumeAck: 3 }), T0 + 10);
  assert.strictEqual(ctl.volumeDisplay().level, 46);
  // an older state (ack 1) arrives late: pending already gone, show server level
  ctl.onState(mkState({ volume: { level: 42, muted: false }, volumeAck: 1 }), T0 + 11);
  assert.strictEqual(ctl.pendingVolume().length, 0);
  assert.strictEqual(ctl.volumeDisplay().level, 42);
  // then a fresh one
  ctl.onState(mkState({ volume: { level: 46, muted: false }, volumeAck: 3 }), T0 + 12);
  assert.strictEqual(ctl.volumeDisplay().level, 46);
});

test('turning up while muted shows unmuted; external change shows overlay', () => {
  const ctl = setup({ state: { volume: { level: 30, muted: true } } });
  assert.strictEqual(ctl.volumeDisplay().muted, true);
  ctl.knob(1, T0);
  assert.deepStrictEqual(ctl.volumeDisplay(), { level: 32, muted: false });

  const c2 = setup();
  assert.strictEqual(c2.render(T0 + 5000).volume.visible, false);
  c2.onState(mkState({ volume: { level: 55, muted: false } }), T0 + 5000);
  assert.strictEqual(c2.render(T0 + 5000).volume.visible, true);
  assert.strictEqual(c2.render(T0 + 5000 + 1500).volume.visible, false);
});

test('pending volume cleared on disconnect / new hello; no sends while disconnected', () => {
  const ctl = setup();
  ctl.knob(1, T0);
  assert.deepStrictEqual(ctl.takeCommands(), [{ type: 'volume_step', id: 1, steps: 1 }]);
  ctl.onDisconnect(T0 + 1);
  assert.strictEqual(ctl.pendingVolume().length, 0);
  ctl.knob(1, T0 + 2);
  assert.deepStrictEqual(ctl.takeCommands(), []);
  assert.strictEqual(ctl.render(T0 + 2).volume.visible, true);
  // reconnect: ids keep increasing, old acks (0) don't eat new pending steps
  ctl.onHello({ type: 'hello', serverTime: SERVER_T0 }, T0 + 3);
  assert.deepStrictEqual(ctl.takeCommands(), [{ type: 'subscribe', topics: ['lyrics'] }]);
  ctl.knob(1, T0 + 4);
  assert.deepStrictEqual(ctl.takeCommands(), [{ type: 'volume_step', id: 2, steps: 1 }]);
  ctl.onState(mkState({ volumeAck: 0 }), T0 + 5);
  assert.strictEqual(ctl.volumeDisplay().level, 42);
});

// ------------------------------------------------------------------ seek

function enterSeek(ctl, now) {
  ctl.keyDown('Enter', false, now);
  ctl.tick(now + 600);
  assert.strictEqual(ctl.isSeeking(), true);
  ctl.keyUp('Enter', now + 650);
  ctl.takeCommands();
}

test('seek mode: live steps from extrapolated position, throttled, clamped', () => {
  const ctl = setup();
  enterSeek(ctl, T0); // position at entry: 60000 + 600 = 60600
  assert.strictEqual(Math.round(ctl.positionMs(T0 + 600)), 60600);
  const r = ctl.render(T0 + 700);
  assert.strictEqual(r.seeking, true);

  ctl.knob(1, T0 + 1000); // pos 61000 → 66000
  assert.deepStrictEqual(ctl.takeCommands(), [{ type: 'seek_to', position_ms: 66000 }]);
  ctl.knob(1, T0 + 1050); // 66050 → 71050, throttled
  assert.deepStrictEqual(ctl.takeCommands(), []);
  ctl.tick(T0 + 1150); // trailing send
  assert.deepStrictEqual(ctl.takeCommands(), [{ type: 'seek_to', position_ms: 71050 }]);
  // no volume steps while seeking
  ctl.knob(-1, T0 + 1300);
  const cmds = ctl.takeCommands();
  assert.deepStrictEqual(types(cmds), ['seek_to']);

  // clamp at 0
  for (let i = 0; i < 30; i++) ctl.knob(-1, T0 + 2000 + i * 200);
  ctl.tick(T0 + 9000);
  let last = ctl.takeCommands().pop();
  assert.strictEqual(last.position_ms >= 0 && last.position_ms < 2000, true);
  // clamp at length
  const c2 = setup({ state: { player: mkPlayer({ positionMs: 198000 }) } });
  enterSeek(c2, T0);
  c2.knob(1, T0 + 1000);
  assert.deepStrictEqual(c2.takeCommands(), [{ type: 'seek_to', position_ms: 200000 }]);
});

test('seek mode: knob press exits keeping position (flushes pending)', () => {
  const ctl = setup();
  enterSeek(ctl, T0);
  ctl.knob(1, T0 + 1000);
  ctl.knob(1, T0 + 1050);
  ctl.takeCommands();
  ctl.keyDown('Enter', false, T0 + 1060);
  assert.strictEqual(ctl.isSeeking(), false);
  assert.deepStrictEqual(ctl.takeCommands(), [{ type: 'seek_to', position_ms: 71050 }]);
  ctl.keyUp('Enter', T0 + 1100); // no play_pause
  assert.deepStrictEqual(ctl.takeCommands(), []);
});

test('seek mode: back reverts to entry position then exits', () => {
  const ctl = setup();
  enterSeek(ctl, T0);
  ctl.knob(1, T0 + 1000);
  ctl.takeCommands();
  ctl.keyDown('Escape', false, T0 + 1200);
  ctl.keyUp('Escape', T0 + 1250);
  assert.strictEqual(ctl.isSeeking(), false);
  assert.deepStrictEqual(ctl.takeCommands(), [{ type: 'seek_to', position_ms: 60600 }]);
  assert.strictEqual(Math.round(ctl.positionMs(T0 + 1200)), 60600);
});

test('seek mode: exits after seekIdleMs without turning', () => {
  const ctl = setup();
  enterSeek(ctl, T0);
  ctl.knob(1, T0 + 1000);
  ctl.takeCommands();
  ctl.tick(T0 + 5999);
  assert.strictEqual(ctl.isSeeking(), true);
  ctl.tick(T0 + 6000);
  assert.strictEqual(ctl.isSeeking(), false);
  // turning now changes volume again
  ctl.knob(1, T0 + 6100);
  assert.deepStrictEqual(types(ctl.takeCommands()), ['volume_step']);
});

test('seek disabled without canSeek or length', () => {
  const ctl = setup({ state: { player: mkPlayer({ canSeek: false }) } });
  ctl.keyDown('Enter', false, T0);
  ctl.tick(T0 + 700);
  assert.strictEqual(ctl.isSeeking(), false);
  ctl.keyUp('Enter', T0 + 800);
  assert.deepStrictEqual(ctl.takeCommands(), []); // no play_pause either

  const c2 = setup({ state: { player: mkPlayer({ lengthMs: null }) } });
  c2.keyDown('Enter', false, T0);
  c2.tick(T0 + 700);
  assert.strictEqual(c2.isSeeking(), false);
});

test('seek abandoned if track changes; optimistic position kept while seeking', () => {
  const ctl = setup();
  enterSeek(ctl, T0);
  ctl.knob(1, T0 + 1000); // → 66000
  ctl.onState(mkState({ serverTime: SERVER_T0 + 1010 }), T0 + 1010); // stale position 61010
  assert.ok(ctl.positionMs(T0 + 1010) >= 66000);
  ctl.onState(mkState({ player: mkPlayer({ title: 'Other' }) }), T0 + 1100);
  assert.strictEqual(ctl.isSeeking(), false);
});

// ------------------------------------------------------------------ clock / wake / dim

test('recovery preserves the idle clock, backlight and wake-only input', () => {
  const paused = { player: mkPlayer({ status: 'Paused' }) };
  const old = setup({ device: true, state: paused });
  const now = T0 + 600000;
  old.tick(now);
  const ctl = CTP.createControls({ device: true, resume: old.recoveryState(), now });
  ctl.onHello({}, now);
  ctl.onState(mkState(paused), now);
  assert.strictEqual(ctl.render(now).clockAuto, true);
  assert(ctl.takeCommands().some(c => c.type === 'backlight' && !c.on));
  ctl.knob(1, now + 1);
  assert.deepStrictEqual(ctl.takeCommands(), [{ type: 'backlight', on: true }]);
});

test('stalled established socket recovers unless a fresh state arrives', () => {
  const ctl = setup({ device: true });
  ctl.onMessage({ type: 'lyrics', trackKey: CTP.trackKeyOf(mkPlayer()), status: 'ok', lines: [{ t: 0, text: 'la' }] }, T0);
  ctl.pageStep(1, T0 + 5);
  assert.strictEqual(ctl.recoveryDue(T0 + 29999), false);
  assert.strictEqual(ctl.recoveryDue(T0 + 30000), true);
  const fresh = CTP.createControls({ device: true, resume: ctl.recoveryState() });
  assert.strictEqual(fresh.getPage(), 'lyrics');
  ctl.onState(mkState(), T0 + 30001);
  assert.strictEqual(ctl.recoveryDue(T0 + 30002), false);
});

test('auto-clock after 30 s paused, returns to now-playing on play', () => {
  const ctl = setup({ state: { player: mkPlayer({ status: 'Paused' }) } });
  ctl.tick(T0 + 29999);
  assert.strictEqual(ctl.render(T0 + 29999).view, 'nowplaying');
  ctl.tick(T0 + 30000);
  let r = ctl.render(T0 + 30000);
  assert.strictEqual(r.view, 'clock');
  assert.strictEqual(r.clockAuto, true);
  ctl.onState(mkState(), T0 + 40000); // Playing
  r = ctl.render(T0 + 40000);
  assert.strictEqual(r.view, 'nowplaying');
});

test('auto-clock timer is reset by input', () => {
  const ctl = setup({ state: { player: mkPlayer({ status: 'Paused' }) } });
  ctl.knob(1, T0 + 20000);
  ctl.tick(T0 + 30000);
  assert.strictEqual(ctl.render(T0 + 30000).view, 'nowplaying');
  ctl.tick(T0 + 50000);
  assert.strictEqual(ctl.render(T0 + 50000).view, 'clock');
});

test('no player → clock view', () => {
  const ctl = setup({ state: { player: null, players: [] } });
  assert.strictEqual(ctl.render(T0).view, 'clock');
});

test('wake-only when auto-clock: first press only returns to now-playing', () => {
  const ctl = setup({ state: { player: mkPlayer({ status: 'Paused' }) } });
  ctl.tick(T0 + 30000);
  ctl.keyDown('Digit3', false, T0 + 31000);
  ctl.keyUp('Digit3', T0 + 31050);
  assert.deepStrictEqual(ctl.takeCommands(), []);
  assert.strictEqual(ctl.render(T0 + 31050).view, 'nowplaying');
  ctl.keyDown('Digit3', false, T0 + 32000);
  ctl.keyUp('Digit3', T0 + 32050);
  assert.deepStrictEqual(ctl.takeCommands(), [{ type: 'next' }]);
});

test('wake-only when auto-clock: knob turn does not change volume', () => {
  const ctl = setup({ state: { player: mkPlayer({ status: 'Paused' }) } });
  ctl.tick(T0 + 30000);
  ctl.knob(1, T0 + 31000);
  assert.deepStrictEqual(ctl.takeCommands(), []);
  ctl.knob(1, T0 + 31100);
  assert.deepStrictEqual(types(ctl.takeCommands()), ['volume_step']);
});

test('M = mic_toggle on keydown (no clock toggle); holding M does nothing extra', () => {
  const ctl = setup();
  ctl.keyDown('KeyM', false, T0);
  assert.deepStrictEqual(ctl.takeCommands(), [{ type: 'mic_toggle' }]);
  ctl.tick(T0 + 1000);
  ctl.keyUp('KeyM', T0 + 1100);
  assert.deepStrictEqual(ctl.takeCommands(), []);
  assert.strictEqual(ctl.render(T0 + 1100).view, 'nowplaying');
});

test('dim after 10 min idle (device), backlight on with input which is wake-only', () => {
  const ctl = setup({ device: true, state: { player: mkPlayer({ status: 'Paused' }) } });
  ctl.tick(T0 + 599999);
  assert.strictEqual(ctl.isDimmed(), false);
  ctl.tick(T0 + 600000);
  assert.strictEqual(ctl.isDimmed(), true);
  assert.deepStrictEqual(ctl.takeCommands(), [{ type: 'backlight', on: false }]);
  ctl.keyDown('Enter', false, T0 + 700000);
  ctl.keyUp('Enter', T0 + 700100);
  assert.strictEqual(ctl.isDimmed(), false);
  assert.deepStrictEqual(ctl.takeCommands(), [{ type: 'backlight', on: true }]); // no play_pause
  assert.strictEqual(ctl.render(T0 + 700100).view, 'nowplaying');
});

test('dimmed + knob: wake only; playback start undims', () => {
  const ctl = setup({ device: true, state: { player: mkPlayer({ status: 'Paused' }) } });
  ctl.tick(T0 + 600000);
  ctl.takeCommands();
  ctl.knob(-1, T0 + 600500);
  assert.deepStrictEqual(ctl.takeCommands(), [{ type: 'backlight', on: true }]);

  const c2 = setup({ device: true, state: { player: mkPlayer({ status: 'Stopped' }) } });
  c2.tick(T0 + 600000);
  c2.takeCommands();
  c2.onState(mkState(), T0 + 600100);
  assert.strictEqual(c2.isDimmed(), false);
  assert.deepStrictEqual(c2.takeCommands(), [{ type: 'backlight', on: true }]);
});

test('no dim while playing; non-device never sends backlight', () => {
  const ctl = setup({ device: true });
  ctl.tick(T0 + 700000);
  assert.strictEqual(ctl.isDimmed(), false);

  const c2 = setup({ device: false, state: { player: null, players: [] } });
  c2.tick(T0 + 600000);
  assert.strictEqual(c2.isDimmed(), true);
  assert.deepStrictEqual(c2.takeCommands(), []);
});

test('device hello re-asserts backlight on', () => {
  const ctl = CTP.createControls({ device: true, now: T0 });
  ctl.onHello({ type: 'hello', serverTime: SERVER_T0 }, T0);
  assert.deepStrictEqual(ctl.takeCommands(), [{ type: 'backlight', on: true }, { type: 'subscribe', topics: ['lyrics'] }]);
});

// ------------------------------------------------------------------ toast / time

test('button 4 cycles player with toast of predicted then actual name', () => {
  const ctl = setup();
  ctl.keyDown('Digit4', false, T0);
  ctl.keyUp('Digit4', T0 + 50);
  assert.deepStrictEqual(ctl.takeCommands(), [{ type: 'cycle_player' }]);
  assert.strictEqual(ctl.render(T0 + 100).toast, 'Firefox');
  ctl.onState(mkState({ pinned: 'org.mpris.MediaPlayer2.firefox',
    player: mkPlayer({ id: 'org.mpris.MediaPlayer2.firefox', name: 'Firefox' }) }), T0 + 200);
  assert.strictEqual(ctl.render(T0 + 300).toast, 'Firefox');
  assert.strictEqual(ctl.render(T0 + 200 + 2000).toast, null);
  // next press wraps to Spotify (first in list)
  ctl.keyDown('Digit4', false, T0 + 3000);
  ctl.keyUp('Digit4', T0 + 3050);
  assert.strictEqual(ctl.render(T0 + 3050).toast, 'Spotify');
});

test('server time offset and progress extrapolation', () => {
  const ctl = CTP.createControls({ now: T0 });
  ctl.onHello({ type: 'hello', serverTime: SERVER_T0 }, T0);
  assert.strictEqual(ctl.getOffset(), SERVER_T0 - T0);
  ctl.onState(mkState(), T0);
  const r = ctl.render(T0 + 10000);
  assert.strictEqual(r.elapsedText, '1:10');
  assert.strictEqual(r.totalText, '3:20');
  assert.ok(Math.abs(r.progress - 0.35) < 1e-9);
  // paused does not extrapolate
  ctl.onState(mkState({ player: mkPlayer({ status: 'Paused' }) }), T0);
  assert.strictEqual(ctl.render(T0 + 10000).elapsedText, '1:00');
});

test('formatters', () => {
  assert.strictEqual(CTP.formatDuration(0), '0:00');
  assert.strictEqual(CTP.formatDuration(239314), '3:59');
  assert.strictEqual(CTP.formatDuration(3723000), '1:02:03');
  // 2026-12-16T15:07:00Z with explicit offset 0
  const ms = Date.UTC(2026, 11, 16, 15, 7, 0);
  assert.strictEqual(CTP.formatClock(ms, 0), '3:07 PM');
  assert.strictEqual(CTP.formatClock(Date.UTC(2026, 11, 16, 0, 5), 0), '12:05 AM');
  assert.strictEqual(CTP.formatClock(Date.UTC(2026, 11, 16, 12, 0), 0), '12:00 PM');
  assert.strictEqual(CTP.formatDate(ms, 0), 'Wednesday, December 16');
  assert.strictEqual(CTP.formatClock(ms, -300), '10:07 AM');
});

// ------------------------------------------------------------------ timeline visibility

test('timeline hidden when player reports no length, shown once it does', () => {
  const ctl = setup({ state: { player: mkPlayer({ lengthMs: null }) } });
  assert.strictEqual(ctl.render(T0).hasTimeline, false);
  ctl.onState(mkState({ player: mkPlayer({ lengthMs: 0 }) }), T0 + 10);
  assert.strictEqual(ctl.render(T0 + 10).hasTimeline, false);
  ctl.onState(mkState({ player: mkPlayer({ lengthMs: 95000 }) }), T0 + 20);
  assert.strictEqual(ctl.render(T0 + 20).hasTimeline, true);
});
