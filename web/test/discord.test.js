'use strict';
// v7: Discord voice page (dynamic page, linger, roster paging, no-dim). Run: node --test web/test/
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
function setup(pages, status) {
  const ctl = CTP.createControls({ now: T0, device: true });
  const cfg = { volumeStep: 2 };
  if (pages) cfg.pages = pages;
  ctl.onMessage({ type: 'hello', serverTime: SERVER_T0, config: cfg }, T0);
  ctl.onMessage(mkState(status), T0);
  ctl.takeCommands();
  return ctl;
}
function people(n, speaking) {
  const out = [];
  for (let i = 0; i < n; i++) {
    out.push({ id: 'u' + i, name: NAMES[i % NAMES.length], avatarUrl: i % 2 ? '/art?u=x' + i : null,
      self: i === 0, muted: false, deafened: false, speaking: !!(speaking && speaking.indexOf(i) >= 0) });
  }
  return out;
}
function call(n, speaking, extra) {
  const c = Object.assign({ kind: 'server', channel: 'Lounge', participants: people(n, speaking) }, extra || {});
  return { type: 'discord', status: 'connected', call: c };
}
const OFF = { type: 'discord', status: 'off', call: null };
const NOCALL = { type: 'discord', status: 'connected', call: null };
const RECONNECTING = { type: 'discord', status: 'reconnecting', call: null };
function swipe(ctl, dx, t) {
  ctl.pointerDown(400, 240, null, null, t);
  ctl.pointerMove(400 + dx / 2, 241, t + 40);
  return ctl.pointerUp(400 + dx, 241, t + 120);
}
function tap(ctl, zone, t) {
  ctl.pointerDown(30, 240, zone, null, t);
  return ctl.pointerUp(30, 240, t + 50);
}
function tileNames(m) {
  return m.discord.tiles.map((x) => (x ? x.name : null));
}

test('PAGE_TOPICS has an (empty) entry for discord; it is never an enabled page', () => {
  assert.deepStrictEqual(CTP.PAGE_TOPICS.discord, []);
  assert.deepStrictEqual(CTP.normalizePages(['nowplaying', 'discord']), ['nowplaying']);
});

test('page appears only with a call or while reconnecting, and never opens by itself', () => {
  const ctl = setup();
  assert.deepStrictEqual(ctl.render(T0).pages, ['nowplaying', 'lyrics', 'stats']);
  ctl.onMessage(NOCALL, T0 + 10);
  assert.deepStrictEqual(ctl.render(T0 + 10).pages, ['nowplaying', 'lyrics', 'stats']);
  assert.ok(ctl.onMessage(call(2, [1]), T0 + 20));
  const m = ctl.render(T0 + 20);
  assert.deepStrictEqual(m.pages, ['nowplaying', 'lyrics', 'stats', 'discord']);
  assert.strictEqual(m.page, 'nowplaying');
  assert.strictEqual(m.discord.active, true);
  ctl.onMessage(RECONNECTING, T0 + 30);
  assert.deepStrictEqual(ctl.render(T0 + 30).pages, ['nowplaying', 'lyrics', 'stats', 'discord']);
  assert.strictEqual(ctl.getPage(), 'nowplaying');
  ctl.onMessage(OFF, T0 + 40);
  assert.deepStrictEqual(ctl.render(T0 + 40).pages, ['nowplaying', 'lyrics', 'stats']);
});

test('discord page sits after the enabled pages; swipes reach it and wrap', () => {
  const ctl = setup(['nowplaying', 'stats']);
  ctl.onMessage(call(3), T0);
  assert.deepStrictEqual(ctl.render(T0).pages, ['nowplaying', 'stats', 'discord']);
  assert.strictEqual(swipe(ctl, 200, T0 + 100), 'swipe-prev'); // wraps backwards onto discord
  assert.strictEqual(ctl.getPage(), 'discord');
  // no subscribe topics for discord
  const sub = ctl.takeCommands().filter((c) => c.type === 'subscribe');
  assert.deepStrictEqual(sub[sub.length - 1], { type: 'subscribe', topics: [] });
  swipe(ctl, -200, T0 + 400);
  assert.strictEqual(ctl.getPage(), 'nowplaying');
});

test('call ends while shown → back to the page shown before it', () => {
  const ctl = setup();
  ctl.onMessage(call(2), T0);
  ctl.setPage('lyrics', T0 + 10);
  ctl.setPage('discord', T0 + 20);
  assert.strictEqual(ctl.getPage(), 'discord');
  ctl.onMessage(NOCALL, T0 + 30);
  assert.strictEqual(ctl.getPage(), 'lyrics');
  assert.deepStrictEqual(ctl.render(T0 + 30).pages, ['nowplaying', 'lyrics', 'stats']);
  const sub = ctl.takeCommands().filter((c) => c.type === 'subscribe');
  assert.deepStrictEqual(sub[sub.length - 1].topics, ['lyrics']);
});

test('return target disabled meanwhile → nowplaying; ending while elsewhere does not move', () => {
  const ctl = setup();
  ctl.onMessage(call(2), T0);
  ctl.setPage('stats', T0 + 10);
  ctl.setPage('discord', T0 + 20);
  ctl.onMessage({ type: 'hello', serverTime: SERVER_T0, config: { pages: ['nowplaying', 'lyrics'] } }, T0 + 25);
  assert.strictEqual(ctl.getPage(), 'discord'); // still in the call: stays
  ctl.onMessage(OFF, T0 + 30);
  assert.strictEqual(ctl.getPage(), 'nowplaying');

  const c2 = setup();
  c2.onMessage(call(2), T0);
  c2.setPage('stats', T0 + 10);
  c2.onMessage(OFF, T0 + 20);
  assert.strictEqual(c2.getPage(), 'stats');
});

test('reconnecting keeps the page, clears names and shows the message', () => {
  const ctl = setup();
  ctl.onMessage(call(3, [0]), T0);
  ctl.setPage('discord', T0 + 10);
  ctl.onMessage(RECONNECTING, T0 + 20);
  assert.strictEqual(ctl.getPage(), 'discord');
  const d = ctl.render(T0 + 20).discord;
  assert.strictEqual(d.reconnecting, true);
  assert.strictEqual(d.message, 'Reconnecting to Discord…');
  assert.deepStrictEqual(tileNames({ discord: d }), [null, null, null, null, null, null]);
  assert.strictEqual(d.header, '');
  assert.deepStrictEqual(d.strip, []);
  ctl.onMessage(call(3), T0 + 5000); // came back
  assert.strictEqual(ctl.getPage(), 'discord');
  assert.strictEqual(ctl.render(T0 + 5000).discord.reconnecting, false);
  ctl.onMessage(OFF, T0 + 10000);
  assert.strictEqual(ctl.getPage(), 'nowplaying');
});

test('header: channel name, Direct call, Group call; count text', () => {
  const ctl = setup();
  ctl.onMessage(call(1), T0);
  let d = ctl.render(T0).discord;
  assert.strictEqual(d.header, 'Lounge');
  assert.strictEqual(d.countText, '1 person');
  ctl.onMessage(call(2, [], { kind: 'dm', channel: 'secret title' }), T0);
  d = ctl.render(T0).discord;
  assert.strictEqual(d.header, 'Direct call');
  assert.strictEqual(d.countText, '2 people');
  ctl.onMessage(call(4, [], { kind: 'group', channel: 'private' }), T0);
  assert.strictEqual(ctl.render(T0).discord.header, 'Group call');
});

test('tiles: initials, avatar, self, mute/deafen flags', () => {
  assert.strictEqual(CTP.initialsOf('Alex Rivera'), 'AR');
  assert.strictEqual(CTP.initialsOf('brook'), 'B');
  assert.strictEqual(CTP.initialsOf('Mary Jo Kim'), 'MK');
  assert.strictEqual(CTP.initialsOf('  '), '?');
  const ctl = setup();
  const msg = call(2);
  msg.call.participants[1].muted = true;
  msg.call.participants[1].deafened = true;
  ctl.onMessage(msg, T0);
  const t = ctl.render(T0).discord.tiles;
  assert.strictEqual(t[0].self, true);
  assert.strictEqual(t[0].initials, 'AR');
  assert.strictEqual(t[0].avatarUrl, null);
  assert.strictEqual(t[1].avatarUrl, '/art?u=x1');
  assert.strictEqual(t[1].muted, true);
  assert.strictEqual(t[1].deafened, true);
  assert.strictEqual(t[2], null);
});

test('speaking highlight lingers 500 ms after speaking stops', () => {
  const ctl = setup();
  ctl.onMessage(call(3, [1]), T0);
  assert.strictEqual(ctl.render(T0).discord.tiles[1].speaking, true);
  ctl.onMessage(call(3, []), T0 + 1000);
  assert.strictEqual(ctl.render(T0 + 1000).discord.tiles[1].speaking, true);
  assert.strictEqual(ctl.render(T0 + 1499).discord.tiles[1].speaking, true);
  assert.strictEqual(ctl.render(T0 + 1500).discord.tiles[1].speaking, false);
  // an unrelated update during the linger keeps the original stop time
  ctl.onMessage(call(3, [1]), T0 + 2000);
  ctl.onMessage(call(3, []), T0 + 2100);
  ctl.onMessage(call(3, [2]), T0 + 2300);
  assert.strictEqual(ctl.render(T0 + 2400).discord.tiles[1].speaking, true);
  assert.strictEqual(ctl.render(T0 + 2600).discord.tiles[1].speaking, false);
  assert.strictEqual(ctl.render(T0 + 2600).discord.tiles[2].speaking, true);
  // never speaking → never highlighted
  assert.strictEqual(ctl.render(T0 + 2600).discord.tiles[0].speaking, false);
});

test('stable slots: someone leaving does not move the others', () => {
  const ctl = setup();
  ctl.onMessage(call(4), T0);
  assert.deepStrictEqual(tileNames(ctl.render(T0)), ['Alex Rivera', 'Brook', 'Casey Lin', 'Devon', null, null]);
  const msg = call(4);
  msg.call.participants.splice(1, 1); // Brook leaves
  ctl.onMessage(msg, T0 + 10);
  assert.deepStrictEqual(tileNames(ctl.render(T0 + 10)), ['Alex Rivera', null, 'Casey Lin', 'Devon', null, null]);
  msg.call.participants.push({ id: 'new', name: 'Nova', avatarUrl: null, self: false, muted: false, deafened: false, speaking: false });
  ctl.onMessage(msg, T0 + 20);
  assert.deepStrictEqual(tileNames(ctl.render(T0 + 20)), ['Alex Rivera', 'Nova', 'Casey Lin', 'Devon', null, null]);
});

test('more than 6: roster pages via arrows, strip names offscreen speakers', () => {
  const ctl = setup();
  ctl.onMessage(call(9, [1, 7]), T0);
  ctl.setPage('discord', T0);
  let d = ctl.render(T0).discord;
  assert.strictEqual(d.rosterPages, 2);
  assert.strictEqual(d.rosterPage, 0);
  assert.strictEqual(d.canPrev, false);
  assert.strictEqual(d.canNext, true);
  assert.strictEqual(d.pageText, '1 / 2');
  assert.strictEqual(d.countText, '9 people');
  assert.deepStrictEqual(d.strip, ['Harper']);
  assert.strictEqual(d.stripText, 'Harper');
  assert.strictEqual(tap(ctl, 'roster-next', T0 + 100), 'roster-next');
  d = ctl.render(T0 + 200).discord;
  assert.strictEqual(d.rosterPage, 1);
  assert.deepStrictEqual(tileNames({ discord: d }), ['Gray Moss', 'Harper', 'Indigo Vale', null, null, null]);
  assert.deepStrictEqual(d.strip, ['Brook']);
  assert.strictEqual(ctl.getPage(), 'discord'); // arrow taps never change the app page
  tap(ctl, 'roster-next', T0 + 300); // no wrap
  assert.strictEqual(ctl.render(T0 + 400).discord.rosterPage, 1);
  tap(ctl, 'roster-prev', T0 + 500);
  assert.strictEqual(ctl.render(T0 + 600).discord.rosterPage, 0);
  // lingering speakers on the other page are in the strip too
  ctl.onMessage(call(9, [1]), T0 + 1000);
  assert.deepStrictEqual(ctl.render(T0 + 1200).discord.strip, ['Harper']);
  assert.deepStrictEqual(ctl.render(T0 + 1500).discord.strip, []);
  // swipes still change pages on the discord page
  assert.strictEqual(swipe(ctl, -200, T0 + 2000), 'swipe-next');
  assert.strictEqual(ctl.getPage(), 'nowplaying');
});

test('roster shrinks back to one page → reflow and clamp', () => {
  const ctl = setup();
  ctl.onMessage(call(8), T0);
  ctl.setPage('discord', T0);
  ctl.rosterStep(1, T0);
  assert.strictEqual(ctl.render(T0).discord.rosterPage, 1);
  const msg = call(8);
  msg.call.participants.splice(0, 3); // 5 left, slots 3..7 → reflow onto one page
  ctl.onMessage(msg, T0 + 10);
  const d = ctl.render(T0 + 10).discord;
  assert.strictEqual(d.rosterPages, 1);
  assert.strictEqual(d.rosterPage, 0);
  assert.deepStrictEqual(tileNames({ discord: d }), ['Devon', 'Emery Stone', 'Finley', 'Gray Moss', 'Harper', null]);
});

test('no auto-dim on the discord page during a call; other pages keep their timers', () => {
  const ctl = setup(undefined, 'Paused');
  const dimMs = ctl.getConfig().dimMs;
  ctl.onMessage(call(2), T0);
  ctl.setPage('discord', T0 + 10);
  let t = T0 + 10;
  for (; t < T0 + dimMs * 2; t += 1000) ctl.tick(t);
  assert.strictEqual(ctl.isDimmed(), false);
  ctl.onMessage(NOCALL, t); // back to nowplaying; timers start from here
  assert.strictEqual(ctl.getPage(), 'nowplaying');
  ctl.tick(t + 1000);
  assert.strictEqual(ctl.isDimmed(), false);
  assert.strictEqual(ctl.render(t + 1000).clockAuto, false);
  ctl.tick(t + ctl.getConfig().autoClockMs + 10);
  assert.strictEqual(ctl.render(t + ctl.getConfig().autoClockMs + 10).clockAuto, true);
  ctl.tick(t + dimMs + 10);
  assert.strictEqual(ctl.isDimmed(), true);
});

test('other pages still dim during a call', () => {
  const ctl = setup(undefined, 'Paused');
  ctl.onMessage(call(2), T0);
  ctl.setPage('stats', T0 + 10);
  ctl.tick(T0 + 10 + ctl.getConfig().dimMs + 10);
  assert.strictEqual(ctl.isDimmed(), true);
  // wake-only rule unchanged: first input only wakes
  assert.strictEqual(swipe(ctl, -200, T0 + 2000000), null);
  assert.strictEqual(ctl.getPage(), 'stats');
});

test('malformed discord messages are tolerated', () => {
  const ctl = setup();
  assert.ok(ctl.onMessage({ type: 'discord' }, T0));
  assert.deepStrictEqual(ctl.render(T0).pages, ['nowplaying', 'lyrics', 'stats']);
  ctl.onMessage({ type: 'discord', status: 'connected', call: { participants: [null, { name: 'Zed' }, 5] } }, T0);
  const d = ctl.render(T0).discord;
  assert.strictEqual(d.header, 'Group call');
  assert.strictEqual(d.count, 1);
  assert.strictEqual(d.tiles[0].name, 'Zed');
  // a call with status "off" is ignored
  ctl.onMessage({ type: 'discord', status: 'off', call: call(2).call }, T0);
  assert.deepStrictEqual(ctl.render(T0).pages, ['nowplaying', 'lyrics', 'stats']);
});

test('song change while on the Discord page shows a track pill; elsewhere it does not', () => {
  const T = 5000000;
  const st = (title, artist) => ({ type: 'state', serverTime: T, volume: { level: 40, muted: false }, volumeAck: 0,
    players: [{ id: 'p', name: 'Music' }], pinned: null,
    player: { id: 'p', name: 'Music', status: 'Playing', title: title, artist: artist, lengthMs: 200000,
      positionMs: 0, positionAt: T, rate: 1, canSeek: true } });
  const call = { type: 'discord', status: 'connected', call: { kind: 'server', channel: 'Room', participants: [
    { id: 'a', name: 'Ann', avatarUrl: null, self: true, muted: false, deafened: false, speaking: false } ] } };
  const ctl = CTP.createControls({ device: true, now: T });
  ctl.onHello({ type: 'hello', serverTime: T, config: CTP.DEFAULT_CONFIG }, T);
  ctl.onMessage(st('One', 'Band'), T);
  ctl.onMessage(call, T);
  ctl.onMessage(st('Two', 'Band'), T + 10);            // not on the Discord page: no pill
  assert.notStrictEqual(ctl.render(T + 20).toastKind, 'track');
  ctl.pageStep(-1, T + 30);
  assert.strictEqual(ctl.getPage(), 'discord');
  ctl.onMessage(st('Three', 'Other Band'), T + 40);
  let r = ctl.render(T + 50);
  assert.strictEqual(r.toastKind, 'track');
  assert.strictEqual(r.toast, 'Three · Other Band');
  assert.strictEqual(ctl.render(T + 3500).toastKind, 'track');   // lasts longer than other toasts
  assert.strictEqual(ctl.render(T + 4100).toast, null);
  ctl.onMessage(st('Three', 'Other Band'), T + 5000);            // same song: nothing new
  assert.strictEqual(ctl.render(T + 5010).toast, null);
  // leaving the Discord page takes the pill with it
  ctl.onMessage(st('Four', 'Band'), T + 6000);
  assert.strictEqual(ctl.render(T + 6010).toastKind, 'track');
  ctl.pageStep(1, T + 6020);
  assert.notStrictEqual(ctl.getPage(), 'discord');
  assert.strictEqual(ctl.render(T + 6030).toast, null);
});
