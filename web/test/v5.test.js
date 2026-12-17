'use strict';
// v5: the knob follows the current player's stream. Run: node --test web/test/
const test = require('node:test');
const assert = require('node:assert');
const CTP = require('../controls.js');

const T0 = 1000000;
const SERVER_T0 = 1797444437563;
const SPOT = 'org.mpris.MediaPlayer2.spotify';
const FF = 'org.mpris.MediaPlayer2.firefox.instance_1_23';

function spotVol(over) {
  return Object.assign({ level: 76, muted: false, target: 'player', playerId: SPOT, name: 'Spotify',
    iconUrl: '/icon/' + SPOT }, over || {});
}
function mkState(over) {
  return Object.assign({
    type: 'state', serverTime: SERVER_T0, volume: spotVol(), volumeAck: 0,
    players: [{ id: SPOT, name: 'Spotify' }, { id: FF, name: 'Mozilla firefox' }], pinned: null,
    player: { id: SPOT, name: 'Spotify', status: 'Playing', title: 'Song', artist: 'A', lengthMs: 200000,
      positionMs: 1000, positionAt: SERVER_T0, rate: 1, canSeek: true }
  }, over || {});
}
function setup(stateOver) {
  const ctl = CTP.createControls({ now: T0 });
  ctl.onMessage({ type: 'hello', serverTime: SERVER_T0 }, T0);
  ctl.onMessage(mkState(stateOver), T0);
  ctl.takeCommands();
  return ctl;
}

test('normalizeVolume: player / system / legacy (no target) / junk', () => {
  assert.deepStrictEqual(CTP.normalizeVolume(spotVol()),
    { level: 76, muted: false, target: 'player', playerId: SPOT, name: 'Spotify', iconUrl: '/icon/' + SPOT });
  assert.deepStrictEqual(CTP.normalizeVolume({ level: 40, muted: true, target: 'system', playerId: null, name: 'System', iconUrl: null }),
    { level: 40, muted: true, target: 'system', playerId: null, name: 'System', iconUrl: null });
  // older server: only level/muted → system
  assert.deepStrictEqual(CTP.normalizeVolume({ level: 40, muted: false }),
    { level: 40, muted: false, target: 'system', playerId: null, name: 'System', iconUrl: null });
  // player without a name/icon
  const p = CTP.normalizeVolume({ level: 10, target: 'player', playerId: FF, name: '', iconUrl: null });
  assert.strictEqual(p.name, 'Player');
  assert.strictEqual(p.iconUrl, null);
  // system ignores stray player fields; missing level keeps the previous one
  const s = CTP.normalizeVolume({ target: 'weird', playerId: FF, iconUrl: '/x' }, 33);
  assert.deepStrictEqual(s, { level: 33, muted: false, target: 'system', playerId: null, name: 'System', iconUrl: null });
});

test('render model exposes target, playerId, name and iconUrl', () => {
  const ctl = setup();
  let v = ctl.render(T0).volume;
  assert.strictEqual(v.target, 'player');
  assert.strictEqual(v.playerId, SPOT);
  assert.strictEqual(v.name, 'Spotify');
  assert.strictEqual(v.iconUrl, '/icon/' + SPOT);
  assert.strictEqual(v.level, 76);
  ctl.onMessage(mkState({ volume: { level: 30, muted: true, target: 'system', playerId: null, name: 'System', iconUrl: null } }), T0 + 10);
  v = ctl.render(T0 + 10).volume;
  assert.deepStrictEqual([v.target, v.playerId, v.name, v.iconUrl, v.level, v.muted], ['system', null, 'System', null, 30, true]);
});

test('older states without target still render (as system)', () => {
  const ctl = setup({ volume: { level: 55, muted: false } });
  const v = ctl.render(T0).volume;
  assert.deepStrictEqual([v.target, v.name, v.iconUrl, v.level], ['system', 'System', null, 55]);
  ctl.knob(1, T0 + 10);
  assert.strictEqual(ctl.render(T0 + 10).volume.level, 57);
});

test('pending steps are dropped when the target changes (player → system)', () => {
  const ctl = setup();
  ctl.knob(1, T0); ctl.knob(1, T0 + 1); ctl.knob(1, T0 + 2); // ids 1..3, display 82
  assert.strictEqual(ctl.volumeDisplay().level, 82);
  // id 1 acked on the player stream: 78 + 2 pending
  ctl.onMessage(mkState({ volume: spotVol({ level: 78 }), volumeAck: 1 }), T0 + 10);
  assert.strictEqual(ctl.volumeDisplay().level, 82);
  // the player's stream vanished → system sink at 40, nothing acked further
  ctl.onMessage(mkState({ volume: { level: 40, muted: false, target: 'system', playerId: null, name: 'System', iconUrl: null }, volumeAck: 1 }), T0 + 20);
  assert.strictEqual(ctl.pendingVolume().length, 0);
  assert.strictEqual(ctl.volumeDisplay().level, 40); // not 44 (old steps don't apply to the new baseline)
  // late acks for the dropped ids don't matter; new steps work on the new baseline
  ctl.onMessage(mkState({ volume: { level: 42, muted: false, target: 'system', playerId: null, name: 'System', iconUrl: null }, volumeAck: 3 }), T0 + 30);
  assert.strictEqual(ctl.volumeDisplay().level, 42);
  ctl.knob(-1, T0 + 40);
  assert.strictEqual(ctl.volumeDisplay().level, 40);
  assert.deepStrictEqual(ctl.takeCommands().pop(), { type: 'volume_step', id: 4, steps: -1 });
});

test('pending steps are dropped when playerId changes (Spotify → Firefox); kept while target is stable', () => {
  const ctl = setup();
  ctl.knob(1, T0); ctl.knob(1, T0 + 1); // ids 1, 2
  // same target, unrelated state (e.g. position refresh): pending kept
  ctl.onMessage(mkState(), T0 + 5);
  assert.strictEqual(ctl.pendingVolume().length, 2);
  assert.strictEqual(ctl.volumeDisplay().level, 80);
  ctl.onMessage(mkState({ volume: { level: 20, muted: false, target: 'player', playerId: FF, name: 'Firefox', iconUrl: '/icon/' + FF } }), T0 + 10);
  assert.strictEqual(ctl.pendingVolume().length, 0);
  const v = ctl.render(T0 + 10).volume;
  assert.deepStrictEqual([v.level, v.target, v.playerId, v.name], [20, 'player', FF, 'Firefox']);
});

test('legacy → system with explicit fields is not a target change; system → player is', () => {
  const ctl = setup({ volume: { level: 50, muted: false } });
  ctl.knob(1, T0);
  ctl.onMessage(mkState({ volume: { level: 50, muted: false, target: 'system', playerId: null, name: 'System', iconUrl: null } }), T0 + 5);
  assert.strictEqual(ctl.pendingVolume().length, 1);
  ctl.onMessage(mkState({ volume: spotVol({ level: 70 }) }), T0 + 10);
  assert.strictEqual(ctl.pendingVolume().length, 0);
  assert.strictEqual(ctl.volumeDisplay().level, 70);
});

test('a target switch alone does not pop the overlay; a level change on the same target does', () => {
  const ctl = setup();
  assert.strictEqual(ctl.render(T0 + 5000).volume.visible, false);
  ctl.onMessage(mkState({ volume: { level: 20, muted: false, target: 'player', playerId: FF, name: 'Firefox', iconUrl: null } }), T0 + 5000);
  assert.strictEqual(ctl.render(T0 + 5000).volume.visible, false);
  ctl.onMessage(mkState({ volume: { level: 25, muted: false, target: 'player', playerId: FF, name: 'Firefox', iconUrl: null } }), T0 + 6000);
  assert.strictEqual(ctl.render(T0 + 6000).volume.visible, true);
});

test('muted player: display muted until turned up (unmute rule unchanged)', () => {
  const ctl = setup({ volume: spotVol({ muted: true }) });
  assert.strictEqual(ctl.render(T0).volume.muted, true);
  ctl.knob(-1, T0 + 1);
  assert.strictEqual(ctl.volumeDisplay().muted, true);
  ctl.knob(1, T0 + 2);
  assert.strictEqual(ctl.volumeDisplay().muted, false);
});
