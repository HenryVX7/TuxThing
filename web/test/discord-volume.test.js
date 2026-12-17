'use strict';
// v7.1: per-person volume on the Discord page (selection, knob, local mute). Run: node --test web/test/
const test = require('node:test');
const assert = require('node:assert');
const CTP = require('../controls.js');

const T0 = 1000000;
const SERVER_T0 = 1797444437563;
const SPOT = 'org.mpris.MediaPlayer2.spotify';
const NAMES = ['Alex Rivera', 'Brook', 'Casey Lin', 'Devon', 'Emery Stone', 'Finley', 'Gray Moss', 'Harper', 'Indigo Vale'];

function mkState(status) {
  return {
    type: 'state', serverTime: SERVER_T0, volume: { level: 40, muted: false }, volumeAck: 0,
    players: [{ id: SPOT, name: 'Spotify' }], pinned: null,
    player: { id: SPOT, name: 'Spotify', status: status || 'Playing', title: 'Song', artist: 'A', lengthMs: 200000,
      positionMs: 1000, positionAt: SERVER_T0, rate: 1, canSeek: true }
  };
}
function people(n, over) {
  const out = [];
  for (let i = 0; i < n; i++) {
    out.push(Object.assign({ id: 'u' + i, name: NAMES[i % NAMES.length], avatarUrl: null, self: i === 0,
      muted: false, deafened: false, speaking: false, volume: 100, localMute: false }, (over && over[i]) || {}));
  }
  return out;
}
function call(n, over) {
  return { type: 'discord', status: 'connected', call: { kind: 'server', channel: 'Lounge', participants: people(n, over) } };
}
/** Controls on the discord page with an n-person call (paused music unless status given). */
function setup(n, status, over) {
  const ctl = CTP.createControls({ now: T0, device: true });
  ctl.onMessage({ type: 'hello', serverTime: SERVER_T0, config: { volumeStep: 2 } }, T0);
  ctl.onMessage(mkState(status || 'Paused'), T0);
  ctl.onMessage(call(n || 3, over), T0);
  ctl.setPage('discord', T0);
  ctl.takeCommands();
  return ctl;
}
function tapTile(ctl, i, t) {
  ctl.pointerDown(300, 200, 'dc-tile-' + i, null, t);
  return ctl.pointerUp(300, 200, t + 50);
}
function swipe(ctl, dx, t) {
  ctl.pointerDown(400, 240, null, null, t);
  ctl.pointerMove(400 + dx / 2, 241, t + 40);
  return ctl.pointerUp(400 + dx, 241, t + 120);
}
function press(ctl, code, t, holdMs) {
  ctl.keyDown(code, false, t);
  if (holdMs) ctl.tick(t + holdMs);
  ctl.keyUp(code, t + (holdMs || 50));
}
function sel(ctl, t) { return ctl.render(t).discord.selected; }
function userCmds(ctl) { return ctl.takeCommands().filter((c) => c.type === 'discord_user'); }

test('normalizeDiscord: volume clamped 0..200 (default 100), localMute; yourself never adjustable', () => {
  const d = CTP.normalizeDiscord(call(4, [{ volume: 50, localMute: true }, { volume: 250 }, { volume: -3, localMute: 1 }, { volume: 'x' }]));
  const p = d.call.participants;
  assert.deepStrictEqual(p.map((x) => x.volume), [100, 200, 0, 100]);
  assert.deepStrictEqual(p.map((x) => x.localMute), [false, false, true, false]);
});

test('tap selects; tap again clears; another person moves it; yourself and empty slots do nothing', () => {
  const ctl = setup(3);
  assert.strictEqual(sel(ctl, T0), null);
  assert.strictEqual(tapTile(ctl, 0, T0 + 100), null); // yourself
  assert.strictEqual(sel(ctl, T0 + 200), null);
  assert.strictEqual(tapTile(ctl, 4, T0 + 300), null); // empty slot
  assert.strictEqual(tapTile(ctl, 1, T0 + 400), 'tile-select');
  let s = sel(ctl, T0 + 500);
  assert.strictEqual(s.id, 'u1');
  assert.strictEqual(s.name, 'Brook');
  assert.strictEqual(s.percentText, '100%');
  assert.strictEqual(s.frac, 0.5);
  assert.strictEqual('mutedText' in s, false); // no text: the tile's red speaker-off badge shows it
  const tiles = ctl.render(T0 + 500).discord.tiles;
  assert.deepStrictEqual(tiles.map((x) => (x ? x.selected : null)), [false, true, false, null, null, null]);
  assert.strictEqual(tapTile(ctl, 2, T0 + 600), 'tile-select');
  assert.strictEqual(sel(ctl, T0 + 700).id, 'u2');
  assert.strictEqual(tapTile(ctl, 0, T0 + 800), null); // tapping yourself keeps the selection
  assert.strictEqual(sel(ctl, T0 + 900).id, 'u2');
  assert.strictEqual(tapTile(ctl, 2, T0 + 1000), 'tile-deselect');
  assert.strictEqual(sel(ctl, T0 + 1100), null);
  assert.strictEqual(ctl.getPage(), 'discord');
});

test('tile taps do nothing off the discord page', () => {
  const ctl = setup(3);
  ctl.setPage('nowplaying', T0 + 10);
  assert.strictEqual(tapTile(ctl, 1, T0 + 100), null);
  ctl.setPage('discord', T0 + 200);
  assert.strictEqual(sel(ctl, T0 + 300), null);
});

test('knob: ±5 per detent, clamped 0..200, optimistic, sent immediately; music volume untouched', () => {
  const ctl = setup(3, 'Paused', [{}, { volume: 190 }]);
  tapTile(ctl, 1, T0 + 100);
  ctl.takeCommands();
  ctl.knob(1, T0 + 200);
  assert.deepStrictEqual(userCmds(ctl), [{ type: 'discord_user', id: 'u1', volume: 195 }]);
  ctl.knob(1, T0 + 210);
  ctl.knob(1, T0 + 220); // already 200: nothing more to send
  assert.deepStrictEqual(userCmds(ctl), [{ type: 'discord_user', id: 'u1', volume: 200 }]);
  let s = sel(ctl, T0 + 230);
  assert.strictEqual(s.volume, 200);
  assert.strictEqual(s.frac, 1);
  assert.strictEqual(s.percentText, '200%');
  assert.strictEqual(ctl.render(T0 + 230).volume.visible, false); // music volume overlay stays hidden
  assert.deepStrictEqual(ctl.pendingVolume(), []);
  for (let i = 0; i < 45; i++) ctl.knob(-1, T0 + 300 + i);
  const cmds = userCmds(ctl);
  assert.strictEqual(cmds.length, 40);
  assert.deepStrictEqual(cmds[cmds.length - 1], { type: 'discord_user', id: 'u1', volume: 0 });
  assert.strictEqual(sel(ctl, T0 + 400).volume, 0);
  assert.strictEqual(sel(ctl, T0 + 400).percentText, '0%');
});

test('without a selection the knob keeps controlling music volume', () => {
  const ctl = setup(3);
  ctl.knob(1, T0 + 100);
  const cmds = ctl.takeCommands();
  assert.strictEqual(cmds.length, 1);
  assert.strictEqual(cmds[0].type, 'volume_step');
  assert.strictEqual(ctl.render(T0 + 100).volume.visible, true);
});

test('knob press toggles local mute; long press does nothing; turning never unmutes', () => {
  const ctl = setup(3);
  tapTile(ctl, 2, T0 + 100);
  press(ctl, 'Enter', T0 + 200);
  assert.deepStrictEqual(userCmds(ctl), [{ type: 'discord_user', id: 'u2', mute: true }]);
  let s = sel(ctl, T0 + 300);
  assert.strictEqual(s.localMute, true);
  assert.strictEqual('mutedText' in s, false);
  assert.strictEqual(ctl.render(T0 + 300).discord.tiles[2].localMute, true);
  // turning while muted changes the volume only
  ctl.knob(1, T0 + 400);
  assert.deepStrictEqual(userCmds(ctl), [{ type: 'discord_user', id: 'u2', volume: 105 }]);
  assert.strictEqual(sel(ctl, T0 + 410).localMute, true);
  // long press: nothing (no seek, no play/pause, no mute toggle)
  press(ctl, 'Enter', T0 + 500, 1000);
  assert.deepStrictEqual(ctl.takeCommands(), []);
  assert.strictEqual(ctl.isSeeking(), false);
  assert.strictEqual(sel(ctl, T0 + 1600).id, 'u2');
  // the server confirms; a second short press unmutes
  ctl.onMessage(call(3, [{}, {}, { localMute: true, volume: 105 }]), T0 + 1700);
  press(ctl, 'Enter', T0 + 1800);
  assert.deepStrictEqual(userCmds(ctl), [{ type: 'discord_user', id: 'u2', mute: false }]);
  assert.strictEqual(sel(ctl, T0 + 1900).localMute, false);
  // without a selection Enter is play/pause again
  tapTile(ctl, 2, T0 + 2000);
  press(ctl, 'Enter', T0 + 2100);
  assert.deepStrictEqual(ctl.takeCommands(), [{ type: 'play_pause' }]);
});

test('Escape clears the selection and stays on the page; next Escape goes back as usual', () => {
  const ctl = setup(3);
  tapTile(ctl, 1, T0 + 100);
  press(ctl, 'Escape', T0 + 200);
  assert.strictEqual(sel(ctl, T0 + 300), null);
  assert.strictEqual(ctl.getPage(), 'discord');
  assert.deepStrictEqual(ctl.takeCommands(), []);
  press(ctl, 'Escape', T0 + 400);
  assert.strictEqual(ctl.getPage(), 'nowplaying');
});

test('selection clears on page swipe, person leaving, roster group change, reconnecting, call end', () => {
  // swipe to another page
  let ctl = setup(3);
  tapTile(ctl, 1, T0 + 100);
  assert.strictEqual(swipe(ctl, -200, T0 + 200), 'swipe-next');
  assert.notStrictEqual(ctl.getPage(), 'discord');
  ctl.setPage('discord', T0 + 500);
  assert.strictEqual(sel(ctl, T0 + 600), null);

  // they leave
  ctl = setup(3);
  tapTile(ctl, 2, T0 + 100);
  const msg = call(3);
  msg.call.participants.splice(2, 1);
  ctl.onMessage(msg, T0 + 200);
  assert.strictEqual(sel(ctl, T0 + 300), null);
  ctl.knob(1, T0 + 400);
  assert.strictEqual(ctl.takeCommands()[0].type, 'volume_step');

  // someone else leaving keeps it
  ctl = setup(4);
  tapTile(ctl, 3, T0 + 100);
  const m2 = call(4);
  m2.call.participants.splice(1, 1);
  ctl.onMessage(m2, T0 + 200);
  assert.strictEqual(sel(ctl, T0 + 300).id, 'u3');

  // roster arrows move to another group
  ctl = setup(9);
  tapTile(ctl, 2, T0 + 100);
  ctl.pointerDown(780, 240, 'roster-next', null, T0 + 200);
  assert.strictEqual(ctl.pointerUp(780, 240, T0 + 250), 'roster-next');
  assert.strictEqual(sel(ctl, T0 + 300), null);
  ctl.rosterStep(-1, T0 + 400);
  assert.strictEqual(sel(ctl, T0 + 500), null);

  // the person is reflowed onto another roster group (people before them leave)
  ctl = setup(9);
  ctl.rosterStep(1, T0 + 10);
  tapTile(ctl, 1, T0 + 100); // slot 7 = u7 (Harper)
  assert.strictEqual(sel(ctl, T0 + 150).id, 'u7');
  const m3 = call(9);
  m3.call.participants.splice(1, 4); // 5 left → one group; rosterPage clamps to 0
  ctl.onMessage(m3, T0 + 200);
  assert.strictEqual(ctl.render(T0 + 300).discord.rosterPages, 1);
  assert.strictEqual(sel(ctl, T0 + 300), null);

  // reconnecting / call end
  ctl = setup(3);
  tapTile(ctl, 1, T0 + 100);
  ctl.onMessage({ type: 'discord', status: 'reconnecting', call: null }, T0 + 200);
  assert.strictEqual(ctl.getPage(), 'discord');
  assert.strictEqual(sel(ctl, T0 + 300), null);
  ctl.onMessage(call(3), T0 + 400);
  assert.strictEqual(sel(ctl, T0 + 500), null); // never comes back by itself
  assert.strictEqual(tapTile(ctl, 1, T0 + 600), 'tile-select');
  ctl.onMessage({ type: 'discord', status: 'connected', call: null }, T0 + 700);
  assert.strictEqual(ctl.getPage(), 'nowplaying');
  assert.strictEqual(ctl.render(T0 + 800).discord.selected, null);
});

test('optimistic value is kept until the server reports it or 2 s pass', () => {
  const ctl = setup(3);
  tapTile(ctl, 1, T0 + 100);
  for (let i = 0; i < 4; i++) ctl.knob(1, T0 + 200 + i * 10); // 100 → 120
  assert.strictEqual(sel(ctl, T0 + 300).volume, 120);
  // a lagging update (intermediate value) does not pull the bar back
  ctl.onMessage(call(3, [{}, { volume: 105 }]), T0 + 400);
  assert.strictEqual(sel(ctl, T0 + 410).volume, 120);
  // the server reports our value: optimistic dropped, server value shown from now on
  ctl.onMessage(call(3, [{}, { volume: 120 }]), T0 + 500);
  ctl.onMessage(call(3, [{}, { volume: 80 }]), T0 + 600); // changed elsewhere (e.g. in Discord)
  assert.strictEqual(sel(ctl, T0 + 610).volume, 80);
  // never confirmed (e.g. failure toast): the server value comes back after 2 s
  ctl.knob(1, T0 + 1000);
  assert.strictEqual(sel(ctl, T0 + 1000 + CTP.DISCORD_OPTIMISTIC_MS - 1).volume, 85);
  ctl.tick(T0 + 1000 + CTP.DISCORD_OPTIMISTIC_MS);
  assert.strictEqual(sel(ctl, T0 + 1000 + CTP.DISCORD_OPTIMISTIC_MS).volume, 80);
  // the next detent steps from the shown value
  ctl.takeCommands();
  ctl.knob(-1, T0 + 4000);
  assert.deepStrictEqual(userCmds(ctl), [{ type: 'discord_user', id: 'u1', volume: 75 }]);
  // mute is reconciled the same way
  press(ctl, 'Enter', T0 + 5000);
  assert.strictEqual(sel(ctl, T0 + 5100).localMute, true);
  ctl.onMessage(call(3, [{}, { volume: 75 }]), T0 + 5200); // not yet reflected
  assert.strictEqual(sel(ctl, T0 + 5300).localMute, true);
  assert.strictEqual(sel(ctl, T0 + 5000 + 50 + CTP.DISCORD_OPTIMISTIC_MS).localMute, false);
});

test('locally muted people are flagged on their tile without a selection', () => {
  const ctl = setup(3, 'Paused', [{}, { localMute: true, volume: 60 }]);
  const t = ctl.render(T0).discord.tiles;
  assert.strictEqual(t[1].localMute, true);
  assert.strictEqual(t[1].muted, false); // their own mic state is separate
  assert.strictEqual(t[1].volume, 60);
  assert.strictEqual(t[0].localMute, false);
});

test('no auto-dim while someone is selected', () => {
  const ctl = setup(3, 'Paused');
  tapTile(ctl, 1, T0 + 100);
  const dimMs = ctl.getConfig().dimMs;
  for (let t = T0 + 200; t < T0 + dimMs * 2; t += 5000) ctl.tick(t);
  assert.strictEqual(ctl.isDimmed(), false);
  assert.strictEqual(sel(ctl, T0 + dimMs * 2).id, 'u1');
});

test('wake-only: a dimmed screen’s first touch or turn only wakes (no selection, no send)', () => {
  // The discord page never dims during a call, so dim elsewhere and check the first inputs.
  const ctl = CTP.createControls({ now: T0, device: true, resume: { dimmed: true } });
  ctl.onMessage({ type: 'hello', serverTime: SERVER_T0, config: {} }, T0);
  ctl.onMessage(mkState('Paused'), T0);
  ctl.onMessage(call(3), T0);
  ctl.takeCommands();
  assert.strictEqual(ctl.isDimmed(), true);
  assert.strictEqual(tapTile(ctl, 1, T0 + 100), null); // wakes only
  assert.strictEqual(ctl.isDimmed(), false);
  ctl.setPage('discord', T0 + 200);
  assert.strictEqual(sel(ctl, T0 + 300), null);
  ctl.takeCommands();
  // selected, then a knob turn always goes through the wake check first
  tapTile(ctl, 1, T0 + 400);
  assert.strictEqual(sel(ctl, T0 + 500).id, 'u1');
  ctl.knob(1, T0 + 600);
  assert.deepStrictEqual(userCmds(ctl), [{ type: 'discord_user', id: 'u1', volume: 105 }]);
});

test('disconnected: knob/press send nothing and the selection clears', () => {
  const ctl = setup(3);
  tapTile(ctl, 1, T0 + 100);
  ctl.onDisconnect(T0 + 200);
  assert.strictEqual(sel(ctl, T0 + 300), null);
  ctl.knob(1, T0 + 400);
  press(ctl, 'Enter', T0 + 500);
  assert.deepStrictEqual(ctl.takeCommands(), []);
});
