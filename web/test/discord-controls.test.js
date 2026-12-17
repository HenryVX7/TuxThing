'use strict';
// v7.2: Discord call controls (M = Discord mute, deafen, hold-to-leave, move sheet). Run: node --test web/test/
const test = require('node:test');
const assert = require('node:assert');
const CTP = require('../controls.js');

const T0 = 1000000;
const SERVER_T0 = 1797444437563;
const SPOT = 'org.mpris.MediaPlayer2.spotify';
const NAMES = ['Alex Rivera', 'Brook', 'Casey Lin', 'Devon'];
const ALL = { selfMute: true, deafen: true, leave: true, move: true };

function mkState() {
  return {
    type: 'state', serverTime: SERVER_T0, volume: { level: 40, muted: false }, volumeAck: 0,
    players: [{ id: SPOT, name: 'Spotify' }], pinned: null,
    mic: { present: true, muted: false, name: 'Mic' },
    player: { id: SPOT, name: 'Spotify', status: 'Paused', title: 'Song', artist: 'A', lengthMs: 200000,
      positionMs: 1000, positionAt: SERVER_T0, rate: 1, canSeek: true }
  };
}
function call(opts) {
  const o = opts || {};
  const parts = [];
  for (let i = 0; i < (o.n || 3); i++) {
    parts.push({ id: 'u' + i, name: NAMES[i % NAMES.length], avatarUrl: null, self: i === 0,
      muted: i === 0 && !!(o.me && o.me.mute), deafened: i === 0 && !!(o.me && o.me.deaf), speaking: false,
      volume: 100, localMute: false });
  }
  return {
    type: 'discord', status: 'connected', caps: o.caps === undefined ? ALL : o.caps,
    call: { kind: o.kind || 'server', channel: o.channel || 'Lounge', participants: parts,
      me: o.me || { mute: false, deaf: false } }
  };
}
function setup(opts) {
  const ctl = CTP.createControls({ now: T0, device: true });
  ctl.onMessage({ type: 'hello', serverTime: SERVER_T0, config: { volumeStep: 2 } }, T0);
  ctl.onMessage(mkState(), T0);
  ctl.onMessage(call(opts), T0);
  ctl.setPage('discord', T0);
  ctl.takeCommands();
  return ctl;
}
function tap(ctl, zone, t) {
  ctl.pointerDown(300, 200, zone, null, t);
  return ctl.pointerUp(300, 200, t + 50);
}
function press(ctl, code, t) {
  ctl.keyDown(code, false, t);
  ctl.keyUp(code, t + 50);
}
function cmds(ctl) { return ctl.takeCommands().filter((c) => c.type !== 'subscribe' && c.type !== 'backlight'); }
function dm(ctl, t) { return ctl.render(t).discord; }

test('normalize: caps only literal true; me; channels', () => {
  assert.deepStrictEqual(CTP.normalizeCaps({ selfMute: 1, deafen: true, leave: 'yes' }),
    { selfMute: false, deafen: true, leave: false, move: false });
  assert.deepStrictEqual(CTP.normalizeDiscord({ type: 'discord', status: 'off', call: null }).caps,
    { selfMute: false, deafen: false, leave: false, move: false });
  const d = CTP.normalizeDiscord(call({ me: { mute: true, deaf: 1 } }));
  assert.deepStrictEqual(d.call.me, { mute: true, deaf: false });
  assert.deepStrictEqual(CTP.normalizeDiscord(Object.assign(call(), { call: Object.assign(call().call, { me: null }) })).call.me,
    { mute: false, deaf: false });
  assert.deepStrictEqual(CTP.normalizeChannels([{ id: 'c1', name: 'A' }, { id: 5 }, null, { id: 'c2' }, { id: '' }]),
    [{ id: 'c1', name: 'A' }, { id: 'c2', name: 'Voice channel' }]);
  assert.deepStrictEqual(CTP.normalizeChannels('x'), []);
});

test('controls are shown per cap; DMs and group calls have no move', () => {
  let c = dm(setup(), T0).controls;
  assert.deepStrictEqual(c, { move: true, mute: true, muteOn: false, deafen: true, deafOn: false, leave: true, leaveHolding: false, any: true });
  c = dm(setup({ caps: { leave: true, move: true } }), T0).controls;
  assert.strictEqual(c.deafen, false);
  assert.strictEqual(c.mute, false);
  assert.strictEqual(c.move && c.leave, true);
  c = dm(setup({ kind: 'dm' }), T0).controls;
  assert.strictEqual(c.move, false);
  c = dm(setup({ kind: 'group' }), T0).controls;
  assert.strictEqual(c.move, false);
  c = dm(setup({ caps: null }), T0).controls;
  assert.strictEqual(c.any, false);
});

test('M on the Discord page toggles your Discord mute (with a toast), never the system mic', () => {
  const ctl = setup();
  press(ctl, 'KeyM', T0 + 100);
  assert.deepStrictEqual(cmds(ctl), [{ type: 'discord_self', mute: true }]);
  let m = ctl.render(T0 + 150);
  assert.strictEqual(m.toast, 'Muted in Discord');
  assert.notStrictEqual(m.toastKind, 'mic-muted'); // not the big system-mic toast
  assert.strictEqual(m.discord.tiles[0].muted, true); // optimistic on your own tile
  // the server confirms; the next press unmutes
  ctl.onMessage(call({ me: { mute: true, deaf: false } }), T0 + 200);
  press(ctl, 'KeyM', T0 + 300);
  assert.deepStrictEqual(cmds(ctl), [{ type: 'discord_self', mute: false }]);
  assert.strictEqual(ctl.render(T0 + 350).toast, 'Unmuted in Discord');
  assert.strictEqual(ctl.render(T0 + 350).discord.tiles[0].muted, false);
  // never confirmed: falls back to the server's value
  assert.strictEqual(ctl.render(T0 + 300 + CTP.DISCORD_OPTIMISTIC_MS + 10).discord.tiles[0].muted, true);
});

test('M keeps toggling the Linux mic without the cap, on other pages, or while reconnecting', () => {
  let ctl = setup({ caps: { leave: true, move: true } });
  press(ctl, 'KeyM', T0 + 100);
  assert.deepStrictEqual(cmds(ctl), [{ type: 'mic_toggle' }]);

  ctl = setup();
  ctl.setPage('nowplaying', T0 + 50);
  ctl.takeCommands();
  press(ctl, 'KeyM', T0 + 100);
  assert.deepStrictEqual(cmds(ctl), [{ type: 'mic_toggle' }]);

  ctl = setup();
  ctl.onMessage({ type: 'discord', status: 'reconnecting', call: null, caps: ALL }, T0 + 50);
  ctl.takeCommands();
  assert.strictEqual(ctl.getPage(), 'discord');
  press(ctl, 'KeyM', T0 + 100);
  assert.deepStrictEqual(cmds(ctl), [{ type: 'mic_toggle' }]);
});

test('deafen button toggles deaf', () => {
  const ctl = setup();
  assert.strictEqual(tap(ctl, 'dc-deafen', T0 + 100), 'deafen');
  assert.deepStrictEqual(cmds(ctl), [{ type: 'discord_self', deaf: true }]);
  const d = dm(ctl, T0 + 200);
  assert.strictEqual(d.controls.deafOn, true);
  assert.strictEqual(d.tiles[0].deafened, true);
  assert.strictEqual(ctl.render(T0 + 200).toast, 'Deafened in Discord');
  ctl.onMessage(call({ me: { mute: false, deaf: true } }), T0 + 300);
  tap(ctl, 'dc-deafen', T0 + 400);
  assert.deepStrictEqual(cmds(ctl), [{ type: 'discord_self', deaf: false }]);
  // without the cap the zone does nothing
  const off = setup({ caps: { leave: true } });
  assert.strictEqual(tap(off, 'dc-deafen', T0 + 100), null);
  assert.deepStrictEqual(cmds(off), []);
});

test('leave: a tap or an early release never leaves; a 1 s hold does, once', () => {
  const ctl = setup();
  assert.strictEqual(tap(ctl, 'dc-leave', T0 + 100), 'leave-cancel');
  ctl.pointerDown(700, 30, 'dc-leave', null, T0 + 200);
  ctl.tick(T0 + 700);
  assert.strictEqual(dm(ctl, T0 + 700).controls.leaveHolding, true);
  assert.strictEqual(ctl.pointerUp(700, 30, T0 + 1100), 'leave-cancel'); // 900 ms
  assert.strictEqual(dm(ctl, T0 + 1100).controls.leaveHolding, false);
  assert.deepStrictEqual(cmds(ctl), []);

  ctl.pointerDown(700, 30, 'dc-leave', null, T0 + 2000);
  ctl.tick(T0 + 2000 + CTP.DISCORD_LEAVE_HOLD_MS);
  assert.deepStrictEqual(cmds(ctl), [{ type: 'discord_leave' }]);
  assert.strictEqual(dm(ctl, T0 + 3050).controls.leaveHolding, false);
  ctl.tick(T0 + 3500);
  assert.strictEqual(ctl.pointerUp(700, 30, T0 + 3600), 'leave');
  assert.deepStrictEqual(cmds(ctl), []); // only once
  assert.strictEqual(ctl.getPage(), 'discord'); // the page goes when the server ends the call
});

test('leave: a late tick still counts a full hold; sliding off or cancel aborts', () => {
  let ctl = setup();
  ctl.pointerDown(700, 30, 'dc-leave', null, T0 + 100);
  assert.strictEqual(ctl.pointerUp(700, 30, T0 + 1150), 'leave');
  assert.deepStrictEqual(cmds(ctl), [{ type: 'discord_leave' }]);

  ctl = setup();
  ctl.pointerDown(700, 30, 'dc-leave', null, T0 + 100);
  ctl.pointerMove(700, 80, T0 + 300);
  ctl.tick(T0 + 1300);
  assert.deepStrictEqual(cmds(ctl), []);
  ctl.pointerUp(700, 80, T0 + 1400);

  ctl = setup();
  ctl.pointerDown(700, 30, 'dc-leave', null, T0 + 100);
  ctl.pointerCancel(T0 + 300);
  ctl.tick(T0 + 1300);
  assert.deepStrictEqual(cmds(ctl), []);

  ctl = setup({ caps: { move: true } }); // no leave cap
  ctl.pointerDown(700, 30, 'dc-leave', null, T0 + 100);
  ctl.tick(T0 + 1300);
  ctl.pointerUp(700, 30, T0 + 1400);
  assert.deepStrictEqual(cmds(ctl), []);
});

test('leave: the first touch on a dimmed screen only wakes it', () => {
  const ctl = setup();
  ctl.setPage('nowplaying', T0);
  ctl.tick(T0 + 700000); // not on the discord page: dims
  ctl.setPage('discord', T0 + 700000); // this input wakes
  assert.strictEqual(ctl.isDimmed(), false);
  ctl.takeCommands();
  // dim again from the discord page is impossible during a call; force it via nowplaying
  const c2 = setup();
  c2.setPage('nowplaying', T0);
  c2.tick(T0 + 700000);
  assert.strictEqual(c2.isDimmed(), true);
  c2.pointerDown(700, 30, 'dc-leave', null, T0 + 700100);
  c2.tick(T0 + 701500);
  c2.pointerUp(700, 30, T0 + 701600);
  assert.deepStrictEqual(cmds(c2), []);
});

function sheet(ctl, t) { return dm(ctl, t).sheet; }
function chans(n) {
  const out = [];
  for (let i = 0; i < n; i++) out.push({ id: 'c' + i, name: 'Room ' + i });
  return out;
}

test('move: tap opens the sheet, list arrives, pick, confirm, move', () => {
  const ctl = setup();
  tap(ctl, 'dc-tile-1', T0 + 50); // someone selected
  assert.ok(dm(ctl, T0 + 60).selected);
  assert.strictEqual(tap(ctl, 'dc-move', T0 + 100), 'move-open');
  assert.deepStrictEqual(cmds(ctl), [{ type: 'discord_channels' }]);
  assert.strictEqual(dm(ctl, T0 + 150).selected, null); // the sheet clears the selection
  let s = sheet(ctl, T0 + 150);
  assert.strictEqual(s.mode, 'loading');
  assert.strictEqual(s.message, 'Loading…');

  ctl.onMessage({ type: 'discord_channels', channels: chans(2) }, T0 + 200);
  s = sheet(ctl, T0 + 250);
  assert.strictEqual(s.mode, 'list');
  assert.strictEqual(s.title, 'Move to…');
  assert.deepStrictEqual(s.rows, ['Room 0', 'Room 1', null, null, null]);
  assert.strictEqual(s.pageText, '');
  assert.strictEqual(tap(ctl, 'dc-sheet-row-3', T0 + 300), null); // empty row
  assert.strictEqual(tap(ctl, 'dc-sheet', T0 + 320), null);       // inside, on nothing
  assert.strictEqual(tap(ctl, 'dc-sheet-row-1', T0 + 400), 'move-pick');
  s = sheet(ctl, T0 + 450);
  assert.strictEqual(s.mode, 'confirm');
  assert.strictEqual(s.title, 'Move to Room 1?');
  assert.strictEqual(tap(ctl, 'dc-sheet-cancel', T0 + 500), 'move-back');
  assert.strictEqual(sheet(ctl, T0 + 550).mode, 'list');
  tap(ctl, 'dc-sheet-row-0', T0 + 600);
  assert.deepStrictEqual(cmds(ctl), []); // nothing until confirmed
  assert.strictEqual(tap(ctl, 'dc-sheet-ok', T0 + 700), 'move');
  assert.deepStrictEqual(cmds(ctl), [{ type: 'discord_move', id: 'c0' }]);
  assert.strictEqual(sheet(ctl, T0 + 750), null);
  assert.strictEqual(ctl.render(T0 + 750).toast, 'Moving to Room 0…');
});

test('move: paging, empty list, and late or stray channel lists', () => {
  const ctl = setup();
  ctl.onMessage({ type: 'discord_channels', channels: chans(3) }, T0 + 10); // not asked: ignored
  assert.strictEqual(sheet(ctl, T0 + 20), null);
  tap(ctl, 'dc-move', T0 + 100);
  ctl.onMessage({ type: 'discord_channels', channels: chans(7) }, T0 + 200);
  let s = sheet(ctl, T0 + 250);
  assert.strictEqual(s.pageText, '1 / 2');
  assert.strictEqual(s.canPrev, false);
  assert.strictEqual(s.canNext, true);
  assert.strictEqual(tap(ctl, 'dc-sheet-next', T0 + 300), 'move-page');
  s = sheet(ctl, T0 + 350);
  assert.deepStrictEqual(s.rows, ['Room 5', 'Room 6', null, null, null]);
  tap(ctl, 'dc-sheet-row-1', T0 + 400);
  assert.strictEqual(sheet(ctl, T0 + 450).title, 'Move to Room 6?');
  assert.strictEqual(tap(ctl, 'dc-sheet-row-0', T0 + 500), null); // rows aren't shown while confirming

  const e = setup();
  tap(e, 'dc-move', T0 + 100);
  e.onMessage({ type: 'discord_channels', channels: [] }, T0 + 200);
  assert.strictEqual(sheet(e, T0 + 250).message, 'No other voice channels');
});

test('move: the sheet closes on outside tap, Escape, page change, call change, error toast, timeout', () => {
  let ctl = setup();
  tap(ctl, 'dc-move', T0 + 100);
  assert.strictEqual(tap(ctl, null, T0 + 200), 'move-close');
  assert.strictEqual(ctl.getPage(), 'discord');

  tap(ctl, 'dc-move', T0 + 300);
  press(ctl, 'Escape', T0 + 400);
  assert.strictEqual(sheet(ctl, T0 + 500), null);
  assert.strictEqual(ctl.getPage(), 'discord'); // Back only closed the sheet

  tap(ctl, 'dc-move', T0 + 600);
  ctl.setPage('nowplaying', T0 + 700);
  ctl.setPage('discord', T0 + 800);
  assert.strictEqual(sheet(ctl, T0 + 800), null);

  tap(ctl, 'dc-move', T0 + 900);
  ctl.onMessage(call({ channel: 'Elsewhere' }), T0 + 1000);
  assert.strictEqual(sheet(ctl, T0 + 1000), null);

  tap(ctl, 'dc-move', T0 + 1100);
  ctl.onMessage({ type: 'toast', text: "Couldn't load channels" }, T0 + 1200);
  assert.strictEqual(sheet(ctl, T0 + 1200), null);

  tap(ctl, 'dc-move', T0 + 1300);
  ctl.tick(T0 + 1350 + CTP.DISCORD_SHEET_LOAD_MS - 1);
  assert.notStrictEqual(sheet(ctl, T0 + 1350), null);
  ctl.tick(T0 + 1350 + CTP.DISCORD_SHEET_LOAD_MS);
  assert.strictEqual(sheet(ctl, T0 + 1300 + CTP.DISCORD_SHEET_LOAD_MS), null);

  ctl = setup();
  tap(ctl, 'dc-move', T0 + 100);
  ctl.onMessage({ type: 'discord', status: 'off', call: null, caps: ALL }, T0 + 200);
  assert.strictEqual(sheet(ctl, T0 + 200), null);
});

test('move: swipes do not change page while the sheet is open; no move in DMs', () => {
  const ctl = setup();
  tap(ctl, 'dc-move', T0 + 100);
  ctl.pointerDown(400, 240, null, null, T0 + 200);
  ctl.pointerMove(300, 241, T0 + 240);
  assert.strictEqual(ctl.render(T0 + 240).drag, null);
  assert.strictEqual(ctl.pointerUp(200, 241, T0 + 300), null);
  assert.strictEqual(ctl.getPage(), 'discord');
  assert.notStrictEqual(sheet(ctl, T0 + 300), null);

  const d = setup({ kind: 'dm' });
  assert.strictEqual(tap(d, 'dc-move', T0 + 100), null);
  assert.deepStrictEqual(cmds(d), []);
});

test('mute button toggles your Discord mute, like deafen', () => {
  const ctl = setup();
  assert.strictEqual(dm(ctl, T0 + 50).controls.mute, true);
  assert.strictEqual(tap(ctl, 'dc-mute', T0 + 100), 'self-mute');
  assert.deepStrictEqual(cmds(ctl), [{ type: 'discord_self', mute: true }]);
  assert.strictEqual(dm(ctl, T0 + 200).controls.muteOn, true);
  assert.strictEqual(ctl.render(T0 + 200).toast, 'Muted in Discord');
  ctl.onMessage(call({ me: { mute: true, deaf: false } }), T0 + 300);
  tap(ctl, 'dc-mute', T0 + 400);
  assert.deepStrictEqual(cmds(ctl), [{ type: 'discord_self', mute: false }]);
  // without the cap the button is hidden and the zone does nothing
  const off = setup({ caps: { leave: true } });
  assert.strictEqual(dm(off, T0 + 50).controls.mute, false);
  assert.strictEqual(tap(off, 'dc-mute', T0 + 100), null);
  assert.deepStrictEqual(cmds(off), []);
});
