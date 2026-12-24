'use strict';
const test = require('node:test');
const assert = require('node:assert');
const CTP = require('../controls.js');

const T0 = 1000000;
const SERVER_T0 = 1797444437563;
const SECOND = 1000;
const MIN = 60 * SECOND;
const DROP = T0 + 20 * MIN;

const hello = (now) => ({ type: 'hello', serverTime: SERVER_T0 + now - T0, config: { pages: ['nowplaying', 'lyrics'] } });
function state(status, now, over) {
  const at = SERVER_T0 + now - T0;
  return Object.assign({
    type: 'state', serverTime: at, tzOffsetMinutes: 0, volume: { level: 40, muted: false }, volumeAck: 0,
    players: [{ id: 'a', name: 'A' }], pinned: null,
    player: { id: 'a', name: 'A', status, title: 'Song', artist: 'X', lengthMs: 3600000,
      positionMs: 60000, positionAt: at, rate: 1, canSeek: true }
  }, over || {});
}
const lyrics = { type: 'lyrics', trackKey: 'a|Song|X', status: 'ok', lines: [{ t: 0, text: 'la' }] };
const call = {
  type: 'discord', status: 'connected',
  call: { kind: 'group', participants: [{ id: 'me', name: 'Me', self: true }, { id: 'you', name: 'You', speaking: true }] }
};
const team = (abbr) => ({ abbr, score: 3, color: '336699', logoUrl: null, record: null, winner: false });
const games = (now) => ({
  type: 'sports', serverTime: SERVER_T0 + now - T0,
  games: [{ id: 'g', league: 'nfl', state: 'in', start: SERVER_T0, period: '3rd', clock: '6:05', channel: null,
    away: team('BUF'), home: team('CHI'), situation: null, staleSince: null }]
});

function look(ctl, now) {
  const m = ctl.render(now);
  return {
    view: m.view, playing: m.playing, dimmed: m.dimmed, quiet: m.quiet, connected: m.connected,
    people: m.discord.active ? m.discord.count : 0,
    game: m.sports.game ? (m.sports.game.stale ? 'grey' : 'live') : null
  };
}
function pass(ctl, from, to) {
  for (let now = from + 100; now <= to; now += 100) ctl.tick(now);
}

function gap(scene, away) {
  const ctl = CTP.createControls({ device: true, now: T0 });
  const receive = (now) => {
    ctl.onMessage(hello(now), now);
    ctl.onMessage(state(scene.status, now), now);
    ctl.onMessage(lyrics, now);
    if (scene.call) ctl.onMessage(call, now);
    if (scene.page === 'sports') ctl.onMessage(games(now), now);
  };
  receive(T0);
  if (scene.page) ctl.setPage(scene.page, T0);
  const start = DROP - (scene.idleMs || 0);
  ctl.pointerDown(1, 1, null, null, start);
  ctl.pointerUp(1, 1, start);
  pass(ctl, start, DROP);
  const before = look(ctl, DROP);
  ctl.onDisconnect(DROP);
  const at = {};
  let now = DROP;
  for (const mark of [15 * SECOND - 100, 15 * SECOND, 5 * MIN, away]) {
    if (DROP + mark <= now) continue;
    pass(ctl, now, DROP + mark);
    now = DROP + mark;
    at[mark] = look(ctl, now);
  }
  receive(now + 100);
  return { ctl, before, at, back: look(ctl, now + 100), end: now + 100 };
}

const show = (view, over) => Object.assign({
  view, playing: false, dimmed: false, quiet: false, connected: false, people: 0, game: null
}, over || {});
const live = (view, over) => show(view, Object.assign({ connected: true }, over));

const SCENES = [
  {
    name: 'playing', status: 'Playing',
    before: live('nowplaying', { playing: true }),
    until15s: show('nowplaying', { playing: true }),
    after15s: show('nowplaying'),
    after5min: show('clock', { quiet: true }),
    back: live('nowplaying', { playing: true })
  },
  {
    name: 'paused', status: 'Paused',
    before: live('nowplaying'),
    until15s: show('nowplaying'),
    after15s: show('nowplaying'),
    after5min: show('clock', { quiet: true }),
    back: live('clock', { quiet: true })
  },
  {
    name: 'lyrics while playing', status: 'Playing', page: 'lyrics',
    before: live('lyrics', { playing: true }),
    until15s: show('lyrics', { playing: true }),
    after15s: show('lyrics', { quiet: true }),
    after5min: show('lyrics', { quiet: true }),
    back: live('lyrics', { playing: true })
  },
  {
    name: 'Discord call while playing', status: 'Playing', page: 'discord', call: true,
    before: live('discord', { playing: true, people: 2 }),
    until15s: show('discord', { playing: true, people: 2 }),
    after15s: show('discord', { people: 2 }),
    after5min: show('clock', { quiet: true, people: 2 }),
    back: live('discord', { playing: true, people: 2 })
  },
  {
    name: 'sports while playing', status: 'Playing', page: 'sports',
    before: live('sports', { playing: true, game: 'live' }),
    until15s: show('sports', { playing: true, game: 'live' }),
    after15s: show('sports', { quiet: true, game: 'grey' }),
    after5min: show('clock', { quiet: true }),
    back: live('nowplaying', { playing: true, game: 'live' })
  },
  {
    name: 'idle clock', status: 'Paused', idleMs: MIN,
    before: live('clock', { quiet: true }),
    until15s: show('clock', { quiet: true }),
    after15s: show('clock', { quiet: true }),
    after5min: show('clock', { quiet: true }),
    back: live('clock', { quiet: true })
  },
  {
    name: 'dimmed', status: 'Paused', idleMs: 11 * MIN,
    before: live('clock', { dimmed: true, quiet: true }),
    until15s: show('clock', { dimmed: true, quiet: true }),
    after15s: show('clock', { dimmed: true, quiet: true }),
    after5min: show('clock', { dimmed: true, quiet: true }),
    back: live('clock', { dimmed: true, quiet: true })
  }
];

for (const scene of SCENES) {
  test('connection lost: ' + scene.name, () => {
    const g = gap(scene, 5 * MIN);
    assert.deepStrictEqual(g.before, scene.before, 'before');
    assert.deepStrictEqual(g.at[15 * SECOND - 100], scene.until15s, 'just before 15 s');
    assert.deepStrictEqual(g.at[15 * SECOND], scene.after15s, 'after 15 s');
    assert.deepStrictEqual(g.at[5 * MIN], scene.after5min, 'after 5 min');
    assert.deepStrictEqual(g.back, scene.back, 'on return');
  });
}

test('a lost song gives way to the clock 30 s after it counts as stopped, then dims', () => {
  const ctl = CTP.createControls({ device: true, now: T0 });
  ctl.onMessage(hello(T0), T0);
  ctl.onMessage(state('Playing', T0), T0);
  ctl.onDisconnect(T0);
  pass(ctl, T0, T0 + 44900);
  assert.strictEqual(look(ctl, T0 + 44900).view, 'nowplaying');
  assert.strictEqual(ctl.render(T0 + 44900).positionMs, 75000);
  pass(ctl, T0 + 44900, T0 + 45000);
  assert.strictEqual(look(ctl, T0 + 45000).view, 'clock');
  pass(ctl, T0 + 45000, T0 + 614900);
  assert.strictEqual(look(ctl, T0 + 614900).dimmed, false);
  pass(ctl, T0 + 614900, T0 + 615000);
  assert.strictEqual(look(ctl, T0 + 615000).dimmed, true);
  const back = T0 + 700000;
  ctl.onMessage(hello(back), back);
  ctl.onMessage(state('Playing', back), back);
  assert.deepStrictEqual(look(ctl, back), live('nowplaying', { playing: true }));
  assert.strictEqual(ctl.render(back).positionMs, 60000);
  assert.deepStrictEqual(ctl.takeCommands().filter((c) => c.type === 'backlight').pop(), { type: 'backlight', on: true });
});

test('a connection back within 15 s leaves the song playing', () => {
  const ctl = CTP.createControls({ device: true, now: T0 });
  ctl.onMessage(hello(T0), T0);
  ctl.onMessage(state('Playing', T0), T0);
  ctl.onDisconnect(T0);
  pass(ctl, T0, T0 + 14000);
  ctl.onMessage(hello(T0 + 14000), T0 + 14000);
  pass(ctl, T0 + 14000, T0 + 60000);
  assert.deepStrictEqual(look(ctl, T0 + 60000), live('nowplaying', { playing: true }));
  assert.strictEqual(ctl.render(T0 + 60000).positionMs, 120000);
});

function lostCall(status) {
  const ctl = CTP.createControls({ device: true, now: T0 });
  ctl.onMessage(hello(T0), T0);
  ctl.onMessage(state(status, T0), T0);
  ctl.onMessage(call, T0);
  ctl.setPage('discord', T0);
  pass(ctl, T0, DROP);
  assert.deepStrictEqual(look(ctl, DROP), live('discord', { playing: status === 'Playing', people: 2 }));
  ctl.onDisconnect(DROP);
  return ctl;
}

for (const status of ['Playing', 'Paused']) {
  test('a lost Discord call gives way to the clock after 45 s and is back with the PC: ' + status, () => {
    const ctl = lostCall(status);
    pass(ctl, DROP, DROP + 44800);
    assert.strictEqual(look(ctl, DROP + 44800).view, 'discord');
    pass(ctl, DROP + 44800, DROP + 45000);
    assert.strictEqual(look(ctl, DROP + 45000).view, 'clock');
    const back = DROP + 11 * MIN;
    pass(ctl, DROP + 45000, back);
    assert.strictEqual(look(ctl, back).dimmed, true);
    ctl.onMessage(hello(back), back);
    ctl.onMessage(state(status, back), back);
    ctl.onMessage(call, back);
    assert.deepStrictEqual(look(ctl, back), live('discord', { playing: status === 'Playing', people: 2 }));
    assert.deepStrictEqual(ctl.takeCommands().filter((c) => c.type === 'backlight').pop(), { type: 'backlight', on: true });
    pass(ctl, back, back + 20 * MIN);
    assert.strictEqual(look(ctl, back + 20 * MIN).view, 'discord');
  });
}

test('a call that ended while the PC was away does not come back', () => {
  const ctl = lostCall('Paused');
  const back = DROP + 5 * MIN;
  pass(ctl, DROP, back);
  ctl.onMessage(hello(back), back);
  ctl.onMessage(state('Paused', back), back);
  ctl.onMessage({ type: 'discord', status: 'connected', call: null }, back);
  pass(ctl, back, back + 100);
  assert.deepStrictEqual(look(ctl, back + 100), live('clock', { quiet: true }));
});

test('a call is on screen again after the page reloads itself or the service starts again', () => {
  const none = { type: 'discord', status: 'off', call: null };
  const back = DROP + 11 * MIN;
  const reload = (ctl) => CTP.createControls({ device: true, now: back, resume: JSON.parse(JSON.stringify(ctl.recoveryState())) });
  for (const start of [(ctl) => ctl, reload]) {
    for (const wait of [0, 40 * SECOND, 70 * SECOND]) {
      const old = lostCall('Paused');
      pass(old, DROP, back);
      const ctl = start(old);
      ctl.onMessage(hello(back), back);
      ctl.onMessage(state('Paused', back), back);
      if (wait) ctl.onMessage(none, back);
      pass(ctl, back, back + wait);
      ctl.onMessage(call, back + wait);
      const seen = look(ctl, back + wait);
      if (wait > MIN) assert.notStrictEqual(seen.view, 'discord');
      else assert.deepStrictEqual(seen, live('discord', { people: 2 }));
    }
  }
});

test('a page chosen while the PC was away wins over the returning call', () => {
  const ctl = lostCall('Paused');
  ctl.setPage('nowplaying', DROP + SECOND);
  const back = DROP + 20 * SECOND;
  ctl.onMessage(hello(back), back);
  ctl.onMessage(state('Paused', back), back);
  ctl.onMessage(call, back);
  assert.strictEqual(look(ctl, back).view, 'nowplaying');
});

test('a touch shows a lost call for 30 s more', () => {
  const ctl = lostCall('Paused');
  const touch = DROP + 5 * MIN;
  pass(ctl, DROP, touch);
  ctl.pointerDown(1, 1, null, null, touch);
  ctl.pointerUp(1, 1, touch);
  assert.strictEqual(look(ctl, touch).view, 'discord');
  pass(ctl, touch, touch + 29900);
  assert.strictEqual(look(ctl, touch + 29900).view, 'discord');
  pass(ctl, touch + 29900, touch + 30000);
  assert.strictEqual(look(ctl, touch + 30000).view, 'clock');
});

test('lyrics of a lost song stay up and dim after ten minutes', () => {
  const g = gap(SCENES[2], 11 * MIN);
  assert.deepStrictEqual(g.at[11 * MIN], show('lyrics', { dimmed: true, quiet: true }));
  assert.deepStrictEqual(g.back, SCENES[2].back);
});

test('lyrics of a lost song rest until they are scrolled', () => {
  const ctl = CTP.createControls({ device: true, now: T0 });
  ctl.onMessage(hello(T0), T0);
  ctl.onMessage(state('Paused', T0), T0);
  ctl.onMessage(lyrics, T0);
  ctl.setPage('lyrics', T0);
  ctl.setLyricsGeometry('a|Song|X', { centerY: 185, top: 78, left: 20, width: 760, height: 370, tops: [0], heights: [56] });
  assert.strictEqual(look(ctl, T0).quiet, false);
  ctl.onDisconnect(T0);
  assert.strictEqual(look(ctl, T0).quiet, true);
  ctl.pointerDown(400, 200, null, null, T0 + 100);
  ctl.pointerMove(400, 260, T0 + 200);
  ctl.pointerUp(400, 260, T0 + 5000);
  assert.strictEqual(look(ctl, T0 + 5000).quiet, false);
  pass(ctl, T0 + 5000, T0 + 30000);
  assert.strictEqual(look(ctl, T0 + 30000).quiet, true);
});
