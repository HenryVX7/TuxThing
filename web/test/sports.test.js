'use strict';
const test = require('node:test');
const assert = require('node:assert');
const CTP = require('../controls.js');

const T0 = 1000000;
const SERVER_T0 = 1797444430000;
const SPOT = 'org.mpris.MediaPlayer2.spotify';
const MIN = 60000;

function side(abbr, score, over) {
  return Object.assign({ abbr, score, color: '336699', logoUrl: '/sports/logo/nfl/' + abbr.toLowerCase(),
    record: '5-3', winner: false }, over || {});
}
function game(id, over) {
  return Object.assign({ id, league: 'nfl', state: 'in', start: SERVER_T0, period: '3rd', clock: '6:05', channel: 'ESPN',
    away: side('BUF', 10), home: side('CHI', 17), situation: null, staleSince: null }, over || {});
}
const sports = (...games) => ({ type: 'sports', serverTime: SERVER_T0, games });
function state(status, over) {
  return Object.assign({ type: 'state', serverTime: SERVER_T0, tzOffsetMinutes: 0, volume: { level: 40, muted: false },
    volumeAck: 0, players: [{ id: SPOT, name: 'Spotify' }], pinned: null,
    player: { id: SPOT, name: 'Spotify', status, title: 'Song', artist: 'A', lengthMs: 200000,
      positionMs: 1000, positionAt: SERVER_T0, rate: 1, canSeek: true } }, over || {});
}
function setup(opts) {
  opts = opts || {};
  const ctl = CTP.createControls(Object.assign({ now: T0, device: true }, opts.controls));
  ctl.onMessage({ type: 'hello', serverTime: SERVER_T0, config: { pages: opts.pages || ['nowplaying', 'lyrics'] } }, T0);
  ctl.onMessage(state(opts.status || 'Playing'), T0);
  ctl.onMessage({ type: 'lyrics', trackKey: SPOT + '|Song|A', status: 'ok', lines: [{ t: 0, text: 'la' }] }, T0);
  if (opts.games) ctl.onMessage(sports(...opts.games), T0);
  if (opts.open) ctl.setPage('sports', T0);
  ctl.takeCommands();
  return ctl;
}
const shown = (ctl, now) => ctl.render(now || T0).sports.game;
function swipe(ctl, dx, dy, now, ms) {
  const dt = ms || 150;
  ctl.pointerDown(400, 240, null, null, now);
  ctl.pointerMove(400 + dx / 2, 240 + dy / 2, now + dt / 2);
  return ctl.pointerUp(400 + dx, 240 + dy, now + dt);
}
const topics = (ctl) => ctl.takeCommands().filter((c) => c.type === 'subscribe').map((c) => c.topics);

// ---- carousel

test('the page is in the carousel exactly while there is a game, before discord, and never opens by itself', () => {
  const ctl = setup();
  assert.deepStrictEqual(ctl.render(T0).pages, ['nowplaying', 'lyrics']);
  assert.ok(ctl.onMessage(sports(game('a')), T0));
  ctl.onMessage({ type: 'discord', status: 'connected', call: { kind: 'group', participants: [] } }, T0);
  assert.deepStrictEqual(ctl.render(T0).pages, ['nowplaying', 'lyrics', 'sports', 'discord']);
  assert.strictEqual(ctl.getPage(), 'nowplaying');
  assert.strictEqual(ctl.render(T0).toast, null);
  ctl.onMessage(sports(), T0);
  assert.deepStrictEqual(ctl.render(T0).pages, ['nowplaying', 'lyrics', 'discord']);
});

test('the page leaving under the user shows Now Playing and does not come back by itself', () => {
  const ctl = setup({ games: [game('a')] });
  ctl.setPage('lyrics', T0);
  ctl.setPage('sports', T0);
  ctl.onMessage(sports(), T0 + 10);
  assert.strictEqual(ctl.getPage(), 'nowplaying');
  ctl.onMessage(sports(game('a')), T0 + 20);
  assert.strictEqual(ctl.getPage(), 'nowplaying');
});

test('the topic is sent with lyrics, only while the page is on screen, and again after a reconnect', () => {
  const ctl = setup({ games: [game('a')] });
  ctl.setPage('lyrics', T0);
  assert.deepStrictEqual(topics(ctl), []);
  ctl.setPage('sports', T0);
  assert.deepStrictEqual(topics(ctl), [['lyrics', 'sports']]);
  ctl.onMessage(sports(game('a')), T0);
  assert.deepStrictEqual(topics(ctl), []);
  ctl.onDisconnect(T0 + 10);
  ctl.onMessage({ type: 'hello', serverTime: SERVER_T0 }, T0 + 20);
  assert.deepStrictEqual(topics(ctl), [['lyrics', 'sports']]);
  ctl.setPage('nowplaying', T0 + 30);
  assert.deepStrictEqual(topics(ctl), [['lyrics']]);
  ctl.setPage('sports', T0 + 40);
  topics(ctl);
  ctl.onMessage(sports(), T0 + 50);
  assert.deepStrictEqual(topics(ctl), [['lyrics']]);

  const plain = setup({ pages: ['nowplaying'], games: [game('a')] });
  plain.setPage('sports', T0);
  assert.deepStrictEqual(topics(plain), [['sports']]);
});

// ---- moving between games

test('swipe up and down moves between games in order and wraps; sideways still changes page', () => {
  const ctl = setup({ games: [game('a'), game('b'), game('c')], open: true });
  assert.strictEqual(shown(ctl).id, 'a');
  assert.strictEqual(swipe(ctl, 5, -120, T0 + 100), 'game-next');
  assert.strictEqual(shown(ctl).id, 'b');
  assert.strictEqual(swipe(ctl, 0, 120, T0 + 400), 'game-prev');
  assert.strictEqual(swipe(ctl, 0, 120, T0 + 700), 'game-prev');
  assert.strictEqual(shown(ctl).id, 'c');
  assert.strictEqual(ctl.render(T0 + 900).sports.dir, -1);
  assert.strictEqual(ctl.getPage(), 'sports');
  assert.strictEqual(swipe(ctl, 0, -200, T0 + 1000, 900), 'game-next');
  assert.strictEqual(shown(ctl).id, 'a');
  assert.strictEqual(swipe(ctl, 200, 20, T0 + 3000), 'swipe-prev');
  assert.strictEqual(ctl.getPage(), 'lyrics');
});

test('short, slow or single-game vertical moves do nothing', () => {
  const ctl = setup({ games: [game('a'), game('b')], open: true });
  assert.strictEqual(swipe(ctl, 0, -40, T0 + 100), null);
  assert.strictEqual(swipe(ctl, 0, -100, T0 + 400, 700), null);
  assert.strictEqual(shown(ctl).id, 'a');
  const one = setup({ games: [game('a')], open: true });
  assert.strictEqual(swipe(one, 0, -150, T0 + 100), null);
});

test('vertical swipes on other pages never change the game', () => {
  const ctl = setup({ games: [game('a'), game('b')] });
  assert.strictEqual(swipe(ctl, 0, -150, T0 + 100), null);
  ctl.setPage('sports', T0 + 400);
  assert.strictEqual(shown(ctl).id, 'a');
});

test('a wake-only swipe does not change the game', () => {
  const ctl = setup({ games: [game('a'), game('b')], open: true, status: 'Paused' });
  ctl.tick(T0 + 601000);
  assert.strictEqual(ctl.isDimmed(), true);
  assert.strictEqual(swipe(ctl, 0, -150, T0 + 602000), null);
  assert.strictEqual(shown(ctl, T0 + 602200).id, 'a');
  assert.strictEqual(ctl.isDimmed(), false);
});

test('tapping cycles only when the fallback is switched on', () => {
  assert.strictEqual(CTP.SPORTS_TAP_CYCLES, false);
  const off = setup({ games: [game('a'), game('b')], open: true });
  assert.strictEqual(swipe(off, 0, 0, T0 + 100), null);
  assert.strictEqual(shown(off).id, 'a');
  const on = setup({ games: [game('a'), game('b')], open: true, controls: { sportsTapCycles: true } });
  assert.strictEqual(swipe(on, 0, 0, T0 + 100), 'game-next');
  assert.strictEqual(shown(on).id, 'b');
  swipe(on, 0, 0, T0 + 400);
  assert.strictEqual(shown(on).id, 'a');
});

test('the preview step works on the sports page only', () => {
  const ctl = setup({ games: [game('a'), game('b')] });
  assert.strictEqual(ctl.gameStep(1, T0), false);
  ctl.setPage('sports', T0);
  assert.strictEqual(ctl.gameStep(1, T0), true);
  assert.strictEqual(shown(ctl).id, 'b');
});

test('the game on screen stays when others come or go; when it ends its neighbour takes over', () => {
  const ctl = setup({ games: [game('a'), game('b'), game('c')], open: true });
  ctl.gameStep(1, T0);
  ctl.onMessage(sports(game('x'), game('a'), game('b'), game('c')), T0);
  assert.strictEqual(shown(ctl).id, 'b');
  assert.strictEqual(ctl.render(T0).sports.index, 2);
  ctl.onMessage(sports(game('x'), game('a'), game('c')), T0);
  assert.strictEqual(shown(ctl).id, 'c');
  ctl.onMessage(sports(game('x')), T0);
  assert.strictEqual(shown(ctl).id, 'x');
});

test('until the user picks one, opening the page starts at the first team of the list', () => {
  const ctl = setup({ games: [game('b')], open: true });
  ctl.setPage('nowplaying', T0);
  ctl.onMessage(sports(game('a'), game('b')), T0);
  ctl.setPage('sports', T0);
  assert.strictEqual(shown(ctl).id, 'a');
  ctl.gameStep(1, T0);
  ctl.setPage('nowplaying', T0);
  ctl.onMessage(sports(game('a'), game('b')), T0);
  ctl.setPage('sports', T0);
  assert.strictEqual(shown(ctl).id, 'b');
});

test('the knob stays volume and the buttons keep their jobs', () => {
  const ctl = setup({ games: [game('a')], open: true });
  ctl.knob(1, T0);
  ctl.keyDown('Enter', false, T0 + 10);
  ctl.keyUp('Enter', T0 + 50);
  ctl.keyDown('KeyM', false, T0 + 60);
  ctl.keyUp('KeyM', T0 + 90);
  assert.deepStrictEqual(ctl.takeCommands().map((c) => c.type), ['volume_step', 'play_pause', 'mic_toggle']);
  ctl.keyDown('Escape', false, T0 + 100);
  assert.strictEqual(ctl.getPage(), 'nowplaying');
});

// ---- rolling digits

const scored = (away, home, over) => game('a', Object.assign({ away: side('BUF', away), home: side('CHI', home) }, over || {}));
const delays = (from, to) => CTP.scoreRoll(from, to).digits.map((d) => d.delay);

test('only the digits that change roll, units first, in one step from old to new', () => {
  assert.deepStrictEqual(CTP.scoreRoll('20', '27').digits, [{ from: '2', to: '2', delay: null }, { from: '0', to: '7', delay: 0 }]);
  const both = CTP.scoreRoll('27', '30');
  assert.deepStrictEqual(both.digits.map((d) => d.from + d.to), ['23', '70']);
  assert.ok(both.digits[0].delay > 0 && both.digits[1].delay === 0);
  assert.deepStrictEqual(delays('128', '138').map((d) => d === null), [true, false, true]);
  assert.strictEqual(both.shift, null);
});

test('a new leading digit comes last, once the others have made room; a lost one leaves before they close up', () => {
  for (const [from, to] of [['9', '10'], ['99', '100'], ['8', '101']]) {
    const more = CTP.scoreRoll(from, to);
    assert.deepStrictEqual([more.digits[0].from, more.digits[0].to, more.up], ['', '1', true]);
    assert.deepStrictEqual([more.shift.short, more.shift.back, more.shift.delay], [from.length, false, 0]);
    assert.ok(more.digits[0].delay >= more.shift.ms);
    const less = CTP.scoreRoll(to, from);
    assert.deepStrictEqual([less.digits[0].from, less.digits[0].to, less.up, less.shift.back], ['1', '', false, true]);
    assert.ok(less.shift.delay >= less.digits[0].delay + less.rollMs);
    assert.strictEqual(less.shift.delay + less.shift.ms, less.ms);
  }
});

test('every roll ends in under a second; what is not a plain score does not roll', () => {
  for (const [from, to] of [['0', '7'], ['27', '30'], ['99', '100'], ['100', '99'], ['999', '0'], ['128', '249']]) {
    const r = CTP.scoreRoll(from, to);
    assert.ok(r.ms < 1000, from + ' ' + to);
    for (const d of r.digits) if (d.delay !== null) assert.ok(d.delay + r.rollMs <= r.ms);
  }
  for (const [from, to] of [['7', '7'], ['', '7'], ['7', ''], ['-1', '3'], ['1.5', '3'], ['999', '1000']]) {
    assert.strictEqual(CTP.scoreRoll(from, to), null);
  }
});

test('basketball keeps three places: 99 to 100 rolls without a shift, other leagues still make room', () => {
  const roll = (league, from, to) => {
    const ctl = setup({ games: [scored(from, 0, { league })], open: true });
    ctl.onMessage(sports(scored(to, 0, { league })), T0 + 10);
    return shown(ctl, T0 + 10).away;
  };
  for (const league of ['nba', 'wnba']) {
    const more = roll(league, 99, 100).roll;
    assert.deepStrictEqual([more.shift, more.digits.map((d) => d.from + d.to)], [null, ['1', '90', '90']]);
    const less = roll(league, 100, 99).roll;
    assert.deepStrictEqual([less.shift, less.up], [null, false]);
    assert.ok(less.ms < 1000 && less.digits.every((d) => d.delay + less.rollMs <= less.ms));
    const low = roll(league, 8, 10);
    assert.deepStrictEqual([low.slots, low.roll.digits.map((d) => d.delay === null)], [3, [true, false, false]]);
  }
  for (const league of ['nfl', 'nhl', 'mlb', 'mls']) {
    const away = roll(league, 99, 100);
    assert.deepStrictEqual([away.slots, away.roll], [0, Object.assign({ turn: away.roll.turn, elapsed: 0 }, CTP.scoreRoll('99', '100'))]);
    assert.ok(away.roll.shift);
  }
});

test('only the side that scored rolls; a second change starts over from the last score; a correction rolls down', () => {
  const ctl = setup({ games: [game('a')], open: true });
  ctl.onMessage(sports(scored(10, 24)), T0 + 100);
  const first = shown(ctl, T0 + 100).home;
  assert.deepStrictEqual([first.score, first.roll.up, first.roll.elapsed], ['24', true, 0]);
  assert.strictEqual(shown(ctl, T0 + 100).away.roll, null);
  assert.strictEqual(shown(ctl, T0 + 150).home.roll.elapsed, 50);
  ctl.onMessage(sports(scored(10, 25)), T0 + 400);
  const second = shown(ctl, T0 + 400).home.roll;
  assert.notStrictEqual(second.turn, first.roll.turn);
  assert.deepStrictEqual(second.digits.map((d) => d.from + d.to), ['22', '45']);
  assert.strictEqual(shown(ctl, T0 + 400 + second.ms).home.roll, null);
  assert.strictEqual(shown(ctl, T0 + 400 + second.ms).home.score, '25');
  ctl.onMessage(sports(scored(10, 17)), T0 + 5000);
  assert.strictEqual(shown(ctl, T0 + 5000).home.roll.up, false);
});

test('no roll on arrival, on opening the page, on switching games, at the start or on a stale refresh', () => {
  const quiet = (ctl, now) => {
    const g = shown(ctl, now);
    assert.deepStrictEqual([g.away.roll, g.home.roll], [null, null]);
  };
  const ctl = setup({ games: [game('a')] });
  ctl.onMessage(sports(scored(11, 17)), T0 + 10);
  ctl.setPage('sports', T0 + 20);
  quiet(ctl, T0 + 20);
  ctl.onMessage(sports(scored(11, 17)), T0 + 25);
  quiet(ctl, T0 + 25);
  for (const away of [11, 12]) {
    ctl.onMessage(sports(scored(away, 17, { staleSince: SERVER_T0 })), T0 + 30);
    quiet(ctl, T0 + 30);
  }
  ctl.onMessage(sports(scored(12, 17), game('b', { away: side('BUF', 99) })), T0 + 40);
  quiet(ctl, T0 + 40);
  ctl.gameStep(1, T0 + 50);
  quiet(ctl, T0 + 50);
  ctl.onMessage(sports(scored(12, 17), game('b', { away: side('BUF', 100) })), T0 + 60);
  assert.ok(shown(ctl, T0 + 60).away.roll);
  ctl.gameStep(1, T0 + 70);
  quiet(ctl, T0 + 70);
  ctl.onMessage(sports(scored(14, 17)), T0 + 75);
  ctl.setPage('nowplaying', T0 + 76);
  ctl.setPage('sports', T0 + 77);
  quiet(ctl, T0 + 77);
  ctl.onMessage(sports(game('b')), T0 + 80);
  quiet(ctl, T0 + 80);
  const start = setup({ games: [game('a', { state: 'pre', away: side('BUF', null), home: side('CHI', null) })], open: true });
  start.onMessage(sports(scored(0, 0)), T0 + 10);
  quiet(start, T0 + 10);
});

// ---- what the page shows

test('live: period over clock, a period alone when there is no clock, scores as text', () => {
  const ctl = setup({ games: [game('a')], open: true });
  let g = shown(ctl);
  assert.deepStrictEqual([g.top, g.main, g.kind, g.away.score, g.home.score], ['3rd', '6:05', 'clock', '10', '17']);
  assert.deepStrictEqual([g.away.record, g.home.record], ['', '']);
  assert.deepStrictEqual([g.away.lost, g.home.lost], [false, false]);
  ctl.onMessage(sports(game('a', { period: 'Halftime', clock: null })), T0);
  g = shown(ctl);
  assert.deepStrictEqual([g.top, g.main, g.kind], ['', 'Halftime', 'word']);
});

test('pregame: start time in the clock format, records, channel, no scores', () => {
  const start = SERVER_T0 + 20 * MIN;
  const ctl = setup({ games: [game('a', { state: 'pre', start, period: null, clock: null })], open: true });
  const g = shown(ctl);
  assert.deepStrictEqual([g.main, g.sub, g.kind], [CTP.formatClock(start, 0), 'ESPN', 'start']);
  assert.deepStrictEqual([g.away.score, g.home.score, g.away.record], ['', '', '5-3']);
});

test('final: the loser dims, a draw dims neither', () => {
  const ctl = setup({ open: true, games: [game('a', { state: 'post', period: 'Final/OT', clock: null, home: side('CHI', 17, { winner: true }) })] });
  let g = shown(ctl);
  assert.deepStrictEqual([g.main, g.away.lost, g.home.lost], ['Final/OT', true, false]);
  ctl.onMessage(sports(game('a', { state: 'post', period: 'Final', away: side('BUF', 1), home: side('CHI', 1) })), T0);
  g = shown(ctl);
  assert.deepStrictEqual([g.main, g.away.lost, g.home.lost], ['Final', false, false]);
});

test('delayed: the status replaces the clock', () => {
  const ctl = setup({ games: [game('a', { state: 'delayed', period: 'Postponed', clock: '3:00' })], open: true });
  const g = shown(ctl);
  assert.deepStrictEqual([g.top, g.main, g.stale], ['', 'Postponed', false]);
});

test('stale: the age by server time stands where the clock was', () => {
  const ctl = setup({ games: [game('a', { staleSince: SERVER_T0 - 2 * MIN })], open: true });
  const g = shown(ctl, T0 + 5000);
  assert.deepStrictEqual([g.stale, g.top, g.main, g.kind], [true, '3rd', '2 min ago', 'age']);
  assert.strictEqual(shown(ctl, T0 + MIN).main, '3 min ago');
  assert.strictEqual(CTP.formatAge(59999), '<1 min ago');
  ctl.onMessage(sports(game('a', { state: 'pre', staleSince: SERVER_T0 - MIN })), T0);
  assert.deepStrictEqual([shown(ctl).main, shown(ctl).sub], [CTP.formatClock(SERVER_T0, 0), '1 min ago']);
});

test('situation: possession marks a side, bases and outs go to the line, nothing after the final', () => {
  const situation = { text: '2-1 · Foul ball.', possession: 'home', bases: [false, true, false], outs: 1, balls: 2, strikes: 1 };
  const ctl = setup({ games: [game('a', { situation })], open: true });
  let g = shown(ctl);
  assert.deepStrictEqual([g.away.ball, g.home.ball], [false, true]);
  assert.deepStrictEqual([g.text, g.bases, g.outs], ['2-1 · Foul ball.', [false, true, false], 1]);
  ctl.onMessage(sports(game('a', { state: 'post', situation })), T0);
  g = shown(ctl);
  assert.deepStrictEqual([g.text, g.bases, g.outs, g.home.ball], ['', null, null, false]);
});

test('with the PC gone the score greys, then leaves after five minutes', () => {
  const ctl = setup({ games: [game('a')], open: true });
  ctl.onDisconnect(T0);
  ctl.tick(T0 + 5000);
  assert.strictEqual(shown(ctl, T0 + 5000).stale, false);
  assert.strictEqual(shown(ctl, T0 + 2 * MIN).main, '2 min ago');
  ctl.tick(T0 + CTP.SPORTS_OFFLINE_DROP_MS - 1);
  assert.strictEqual(ctl.getPage(), 'sports');
  ctl.tick(T0 + CTP.SPORTS_OFFLINE_DROP_MS);
  assert.strictEqual(ctl.getPage(), 'nowplaying');
  assert.strictEqual(shown(ctl, T0 + CTP.SPORTS_OFFLINE_DROP_MS), null);
});

test('odd messages never throw: bad games are dropped, bad fields fall back', () => {
  const n = CTP.normalizeSports;
  for (const bad of [null, {}, { games: null }, { games: 'x' }, { games: [null, 3, {}, { id: 'a' }, { id: 'a', state: 'halted' }] }]) {
    assert.deepStrictEqual(n(bad), []);
  }
  const g = n({ games: [{ id: 'a', state: 'in', away: { score: '7', color: 'red;' }, situation: { bases: [1], outs: 9 } }, { id: 'a', state: 'in' }] });
  assert.strictEqual(g.length, 1);
  assert.deepStrictEqual([g[0].away.score, g[0].away.abbr, g[0].home.score], [null, '?', null]);
  assert.match(g[0].away.color, /^[0-9a-f]{6}$/);
  assert.deepStrictEqual([g[0].situation.bases, g[0].situation.outs], [null, 3]);
  const ctl = setup({ games: [{ id: 'a', state: 'in' }], open: true });
  assert.strictEqual(shown(ctl).main, 'Live');
});

test('tints: white text reads on every colour, about half strength, dark colours stay visible', () => {
  assert.deepStrictEqual(CTP.teamTint('c04020'), [96, 32, 16]);
  for (const hex of ['ffffff', 'ffff00', 'ffb612', '00ffff', 'a7c6ed', 'e31837', '000000', '002a5c']) {
    const tint = CTP.teamTint(hex);
    assert.ok(CTP.whiteContrast(tint) >= 5.5, hex + ' ' + tint);
  }
  assert.ok(CTP.teamTint('002a5c')[2] > 0x5c / 2);
  assert.deepStrictEqual(CTP.teamTint('000000'), [0, 0, 0]);
});

// ---- idle clock

test('idle clock: one line for live and delayed games, none for a final', () => {
  const ctl = setup({ games: [game('f', { state: 'post' })], status: 'Paused' });
  ctl.tick(T0 + 31000);
  assert.strictEqual(ctl.render(T0 + 31000).view, 'clock');
  assert.strictEqual(ctl.render(T0 + 31000).sports.idle, null);
  ctl.onMessage(sports(game('f', { state: 'post' }), game('a')), T0 + 31000);
  const idle = ctl.render(T0 + 31000).sports.idle;
  assert.deepStrictEqual([idle.id, idle.text, idle.away.score, idle.home.score], ['a', '3rd 6:05', '10', '17']);
  ctl.onMessage(sports(game('a', { staleSince: SERVER_T0 - 2 * MIN })), T0 + 31000);
  assert.strictEqual(ctl.render(T0 + 31000).sports.idle.text, '3rd · 2 min ago');
  ctl.onMessage(sports(game('d', { state: 'delayed', period: 'Delayed', clock: null })), T0 + 31000);
  assert.strictEqual(ctl.render(T0 + 31000).sports.idle.text, 'Delayed');
});

test('idle clock: a game without a score on both sides gets no line and no turn', () => {
  const unplayed = game('u', { state: 'delayed', period: 'Postponed', clock: null, away: side('BUF', null), home: side('CHI', null) });
  const ctl = setup({ games: [unplayed], status: 'Paused' });
  assert.strictEqual(ctl.render(T0).sports.idle, null);
  assert.strictEqual(ctl.render(T0).sports.count, 1);
  ctl.onMessage(sports(game('h', { home: side('CHI', null) })), T0);
  assert.strictEqual(ctl.render(T0).sports.idle, null);
  ctl.onMessage(sports(unplayed, game('a', { away: side('BUF', 0), home: side('CHI', 0) })), T0);
  assert.strictEqual(ctl.render(T0).sports.idle.id, 'a');
  assert.strictEqual(ctl.render(T0 + 10000).sports.idle.id, 'a');
});

test('idle clock: two live games take turns every 10 seconds', () => {
  const ctl = setup({ games: [game('a'), game('f', { state: 'post' }), game('b')], status: 'Paused' });
  const at = (ms) => ctl.render(T0 + ms).sports.idle.id;
  const first = at(0);
  assert.strictEqual(at(9999), first);
  assert.notStrictEqual(at(10000), first);
  assert.notStrictEqual(at(19999), first);
  assert.strictEqual(at(20000), first);
});

const pregame = (id, over) => game(id, Object.assign({ state: 'pre', start: SERVER_T0 + 20 * MIN, period: null, clock: null,
  away: side('BUF', null), home: side('CHI', null) }, over || {}));

test('idle clock: a pregame game shows both teams and its start time in the format of the clock', () => {
  const ctl = setup({ games: [pregame('p')], status: 'Paused' });
  ctl.tick(T0 + 31000);
  const m = ctl.render(T0 + 31000);
  assert.strictEqual(m.view, 'clock');
  assert.deepStrictEqual([m.sports.idle.id, m.sports.idle.text, m.sports.idle.stale], ['p', CTP.formatClock(SERVER_T0 + 20 * MIN, 0), false]);
  assert.deepStrictEqual([m.sports.idle.away.abbr, m.sports.idle.away.score, m.sports.idle.home.score], ['BUF', '', '']);
  ctl.onMessage(sports(pregame('p', { start: null })), T0);
  assert.strictEqual(ctl.render(T0).sports.idle, null);
});

test('idle clock: a stale pregame game keeps its start time and adds the age', () => {
  const ctl = setup({ games: [pregame('p', { staleSince: SERVER_T0 - 2 * MIN })], status: 'Paused' });
  const idle = ctl.render(T0).sports.idle;
  assert.deepStrictEqual([idle.stale, idle.text], [true, CTP.formatClock(SERVER_T0 + 20 * MIN, 0) + ' \u00b7 2 min ago']);
});

test('idle clock: pregame and live games take turns, a game postponed before it started gets none', () => {
  const unplayed = pregame('u', { state: 'delayed', period: 'Postponed' });
  const ctl = setup({ games: [pregame('p'), unplayed, game('a')], status: 'Paused' });
  const turns = [0, 10000, 20000, 30000].map((ms) => ctl.render(T0 + ms).sports.idle.id);
  assert.deepStrictEqual(turns.slice(0, 2).sort(), ['a', 'p']);
  assert.deepStrictEqual(turns.slice(2), turns.slice(0, 2));
});

test('a live game keeps nothing awake: same clock, same dimming, a quiet screen', () => {
  const ctl = setup({ games: [game('a')], status: 'Paused' });
  for (let t = 10000; t < 600000; t += 10000) {
    ctl.onMessage(sports(game('a', { away: side('BUF', t / 10000) })), T0 + t);
    ctl.tick(T0 + t);
  }
  assert.strictEqual(ctl.render(T0 + 599000).clockAuto, true);
  assert.strictEqual(ctl.render(T0 + 599000).quiet, true);
  assert.strictEqual(ctl.isDimmed(), false);
  ctl.tick(T0 + 600000);
  assert.strictEqual(ctl.isDimmed(), true);
  assert.deepStrictEqual(ctl.takeCommands(), [{ type: 'backlight', on: false }]);

  const page = setup({ games: [game('a')], open: true, status: 'Paused' });
  page.tick(T0 + 590000);
  assert.strictEqual(page.getPage(), 'sports');
  assert.strictEqual(page.render(T0 + 590000).quiet, true);
  page.onMessage(sports(scored(10, 24)), T0 + 599000);
  page.tick(T0 + 600000);
  assert.strictEqual(page.isDimmed(), true);
});

test('a picked game that ended while the page was closed no longer counts as picked', () => {
  const ctl = setup({ games: [game('a'), game('b'), game('c')], open: true });
  ctl.gameStep(1, T0);
  ctl.setPage('nowplaying', T0);
  ctl.onMessage(sports(game('a'), game('c')), T0);
  ctl.setPage('sports', T0);
  assert.strictEqual(shown(ctl).id, 'a');
});

test('the game that took the place of a picked one is not picked itself', () => {
  for (const messageBetween of [true, false]) {
    const ctl = setup({ games: [game('a'), game('b'), game('c')], open: true });
    ctl.gameStep(1, T0);
    ctl.onMessage(sports(game('a'), game('c')), T0);
    assert.strictEqual(shown(ctl).id, 'c');
    ctl.setPage('nowplaying', T0);
    if (messageBetween) ctl.onMessage(sports(game('a'), game('c')), T0);
    ctl.setPage('sports', T0);
    assert.strictEqual(shown(ctl).id, 'a');
  }
});

// ---- line score

const NINE = ['1', '2', '3', '4', '5', '6', '7', '8', '9'];
const quarters = (over) => Object.assign({ labels: ['1', '2', '3', '4'], away: [3, 7, 0, 0], home: [7, 3, 0, 7], totals: null }, over || {});
const lineOf = (over, now) => {
  const g = shown(setup({ games: [game('a', Object.assign({ lineScore: quarters() }, over))], open: true }), now);
  return { line: g.lineScore, text: g.text };
};
const row = (line, field) => line.columns.map((c) => c[field]).join(' ');

test('line score: shows exactly when there is no situation line, never before the start', () => {
  const said = { text: '2nd & 7', possession: 'home' };
  for (const over of [{ state: 'post', period: 'Final', clock: null }, { period: 'Halftime', clock: null }, { period: 'End 3rd', clock: null },
    { state: 'delayed', period: 'Delayed' }, {}, { state: 'post', situation: said }, { situation: { text: '', possession: 'home' } }]) {
    const { line, text } = lineOf(over);
    assert.ok(line, JSON.stringify(over));
    assert.strictEqual(text, '');
  }
  for (const over of [{ situation: said }, { state: 'delayed', situation: said }, { situation: { bases: [true, false, false], outs: 1 } },
    { situation: { outs: 0 } }, { state: 'pre' }]) {
    assert.strictEqual(lineOf(over).line, null, JSON.stringify(over));
  }
});

test('line score: missing or malformed drops the whole of it, never the game', () => {
  const totals = { labels: ['R', 'H', 'E'], away: [1, 2, 3], home: [4, 5, 6] };
  for (const bad of [undefined, null, 'x', [], {}, quarters({ labels: [] }), quarters({ labels: 'abcd' }), quarters({ away: [3, 7, 0] }),
    quarters({ home: null }), quarters({ away: [3, '7', 0, 0] }), quarters({ away: [3, -1, 0, 0] }), quarters({ away: [3, 1.5, 0, 0] }),
    quarters({ away: [3, NaN, 0, 0] }), quarters({ labels: ['1', '2', '3', 4] }), quarters({ labels: ['1', '2', '3', 'fourth'] }),
    quarters({ labels: ['1', '2', '3', ''] }), quarters({ totals: 'x' }), quarters({ totals: Object.assign({}, totals, { away: [1, 2] }) })]) {
    const g = CTP.normalizeSports({ games: [game('a', { lineScore: bad })] });
    assert.strictEqual(g.length, 1);
    assert.strictEqual(g[0].lineScore, null, JSON.stringify(bad));
  }
  const older = quarters();
  delete older.totals;
  assert.strictEqual(CTP.normalizeSports({ games: [game('a', { lineScore: older })] })[0].lineScore.totals, null);
  assert.ok(CTP.normalizeSports({ games: [game('a', { lineScore: quarters({ totals }) })] })[0].lineScore.totals);
});

test('line score: every league shape, away and home in columns, blank for a part not played', () => {
  const over = { state: 'post', period: 'Final', clock: null };
  let line = lineOf(over).line;
  assert.deepStrictEqual([row(line, 'label'), row(line, 'away'), row(line, 'home')], ['1 2 3 4', '3 7 0 0', '7 3 0 7']);
  line = lineOf({ period: 'Halftime', clock: null, lineScore: quarters({ away: [24, 27, null, null], home: [31, 0, null, null] }) }).line;
  assert.deepStrictEqual(line.columns.map((c) => c.home), ['31', '0', '', '']);
  line = lineOf(Object.assign({ lineScore: { labels: ['1', '2', '3', 'OT', 'SO'], away: [1, 0, 2, 0, 0], home: [0, 2, 1, 0, 1] } }, over)).line;
  assert.deepStrictEqual([row(line, 'label'), row(line, 'home')], ['1 2 3 OT SO', '0 2 1 0 1']);
  line = lineOf(Object.assign({ lineScore: { labels: ['1', '2'], away: [1, 0], home: [0, 2], totals: null } }, over)).line;
  assert.deepStrictEqual([row(line, 'label'), line.columns.some((c) => c.total)], ['1 2', false]);
  line = lineOf(Object.assign({ lineScore: { labels: NINE, away: [0, 1, 0, 0, 2, 0, 0, 0, 0], home: [2, 0, 0, 1, 0, 0, 2, 0, null],
    totals: { labels: ['R', 'H', 'E'], away: [3, 8, 1], home: [5, 11, 0] } } }, over)).line;
  assert.strictEqual(line.columns[8].home, '');
  assert.deepStrictEqual(line.columns.filter((c) => c.total).map((c) => c.label + c.home), ['R5', 'H11', 'E0']);
});

test('line score: too many columns keep the last ones and all totals', () => {
  const count = (n, totals) => CTP.lineScoreModel({ labels: Array.from({ length: n }, (_, i) => String(i + 1)), away: Array(n).fill(0),
    home: Array(n).fill(1), totals });
  const rhe = { labels: ['R', 'H', 'E'], away: [0, 1, 2], home: [3, 4, 5] };
  assert.strictEqual(CTP.LINE_COLUMNS_MAX, 16);
  assert.strictEqual(count(13, rhe).columns[0].label, '1');
  const long = count(18, rhe);
  assert.deepStrictEqual([long.columns.length, long.columns[0].label, long.columns[12].label, long.columns[15].label], [16, '6', '18', 'E']);
  assert.deepStrictEqual([count(16).columns[0].label, count(20).columns[0].label], ['1', '5']);
  assert.ok(count(2).columnPx > count(13, rhe).columnPx);
  assert.strictEqual(count(4).columnPx, count(5).columnPx);
});

test('line score: the idle clock line stays as it was', () => {
  const ctl = setup({ games: [game('a', { lineScore: quarters() })], status: 'Paused' });
  assert.deepStrictEqual(Object.keys(ctl.render(T0).sports.idle).sort(), ['away', 'home', 'id', 'stale', 'text']);
});
