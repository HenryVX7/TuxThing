'use strict';
// v6: hello.config.pages (feature toggles) and the lyrics "disabled" status. Run: node --test web/test/
const test = require('node:test');
const assert = require('node:assert');
const CTP = require('../controls.js');

const T0 = 1000000;
const SERVER_T0 = 1797444437563;
const SPOT = 'org.mpris.MediaPlayer2.spotify';

function mkState() {
  return {
    type: 'state', serverTime: SERVER_T0, volume: { level: 40, muted: false }, volumeAck: 0,
    players: [{ id: SPOT, name: 'Spotify' }], pinned: null,
    player: { id: SPOT, name: 'Spotify', status: 'Playing', title: 'Song', artist: 'A', lengthMs: 200000,
      positionMs: 1000, positionAt: SERVER_T0, rate: 1, canSeek: true }
  };
}
function hello(pages) {
  const cfg = { volumeStep: 2 };
  if (pages !== undefined) cfg.pages = pages;
  return { type: 'hello', serverTime: SERVER_T0, config: cfg };
}
function setup(pages) {
  const ctl = CTP.createControls({ now: T0 });
  ctl.onMessage(hello(pages), T0);
  ctl.onMessage(mkState(), T0);
  ctl.takeCommands();
  return ctl;
}
function swipe(ctl, dx, t) {
  ctl.pointerDown(400, 240, null, null, t);
  ctl.pointerMove(400 + dx / 2, 241, t + 40);
  return ctl.pointerUp(400 + dx, 241, t + 120);
}

test('normalizePages: canonical order, unknown names dropped, nowplaying always kept, legacy → all', () => {
  assert.deepStrictEqual(CTP.normalizePages(['nowplaying', 'lyrics', 'stats']), ['nowplaying', 'lyrics', 'stats']);
  assert.deepStrictEqual(CTP.normalizePages(['stats', 'nowplaying']), ['nowplaying', 'stats']);
  assert.deepStrictEqual(CTP.normalizePages(['lyrics', 'bogus']), ['nowplaying', 'lyrics']);
  assert.deepStrictEqual(CTP.normalizePages([]), ['nowplaying']);
  assert.deepStrictEqual(CTP.normalizePages(undefined), ['nowplaying', 'lyrics', 'stats']);
  assert.deepStrictEqual(CTP.normalizePages('lyrics'), ['nowplaying', 'lyrics', 'stats']);
});

test('neighborPage / pageDirection within an enabled subset', () => {
  const p = ['nowplaying', 'lyrics'];
  assert.strictEqual(CTP.neighborPage('nowplaying', 1, p), 'lyrics');
  assert.strictEqual(CTP.neighborPage('nowplaying', -1, p), 'lyrics');
  assert.strictEqual(CTP.neighborPage('lyrics', 1, p), 'nowplaying');
  assert.strictEqual(CTP.neighborPage('stats', 1, p), 'nowplaying'); // not in list → first
  assert.strictEqual(CTP.pageDirection('nowplaying', 'stats', ['nowplaying', 'stats']), 1);
  assert.strictEqual(CTP.pageDirection('nowplaying', 'stats'), -1); // all pages: wrap backwards
});

test('older server without pages → all three pages', () => {
  const ctl = setup(undefined);
  assert.deepStrictEqual(ctl.render(T0).pages, ['nowplaying', 'lyrics', 'stats']);
});

test('stats disabled: carousel is nowplaying ⇄ lyrics; wraps; swipe direction is reported', () => {
  const ctl = setup(['nowplaying', 'lyrics']);
  assert.deepStrictEqual(ctl.render(T0).pages, ['nowplaying', 'lyrics']);
  assert.strictEqual(swipe(ctl, -120, T0 + 100), 'swipe-next');
  assert.strictEqual(ctl.getPage(), 'lyrics');
  assert.strictEqual(ctl.render(T0 + 300).pageDir, 1);
  assert.strictEqual(swipe(ctl, -120, T0 + 1000), 'swipe-next'); // wraps (no stats)
  assert.strictEqual(ctl.getPage(), 'nowplaying');
  assert.strictEqual(swipe(ctl, 120, T0 + 2000), 'swipe-prev');  // previous == lyrics too
  assert.strictEqual(ctl.getPage(), 'lyrics');
  assert.strictEqual(ctl.render(T0 + 2200).pageDir, -1);          // …but animates as "previous"
  const cmds = ctl.takeCommands().filter((c) => c.type === 'subscribe').map((c) => c.topics);
  assert.deepStrictEqual(cmds, [['lyrics'], [], ['lyrics']]);
  // setPage to a disabled page is refused
  ctl.setPage('stats', T0 + 3000);
  assert.strictEqual(ctl.getPage(), 'lyrics');
});

test('only nowplaying enabled: no page drags, swipes do nothing', () => {
  const ctl = setup(['nowplaying']);
  ctl.pointerDown(400, 240, null, null, T0);
  ctl.pointerMove(340, 241, T0 + 40);
  assert.strictEqual(ctl.render(T0 + 40).drag, null);
  ctl.pointerUp(200, 241, T0 + 100);
  assert.strictEqual(ctl.getPage(), 'nowplaying');
  ctl.pageStep(1, T0 + 200);
  assert.strictEqual(ctl.getPage(), 'nowplaying');
  assert.deepStrictEqual(ctl.takeCommands(), []);
});

test('a fresh hello that disables the current page moves to nowplaying (one subscribe)', () => {
  const ctl = setup(['nowplaying', 'lyrics', 'stats']);
  ctl.setPage('stats', T0);
  assert.deepStrictEqual(ctl.takeCommands(), [{ type: 'subscribe', topics: ['stats'] }]);
  ctl.onMessage(hello(['nowplaying', 'lyrics']), T0 + 1000);
  assert.strictEqual(ctl.getPage(), 'nowplaying');
  assert.deepStrictEqual(ctl.render(T0 + 1000).pages, ['nowplaying', 'lyrics']);
  assert.deepStrictEqual(ctl.takeCommands(), [{ type: 'subscribe', topics: [] }]);
  // re-enabling doesn't move us
  ctl.setPage('lyrics', T0 + 2000);
  ctl.takeCommands();
  ctl.onMessage(hello(['nowplaying', 'lyrics', 'stats']), T0 + 3000);
  assert.strictEqual(ctl.getPage(), 'lyrics');
  assert.deepStrictEqual(ctl.takeCommands(), [{ type: 'subscribe', topics: ['lyrics'] }]);
});

test('lyrics status "disabled" (with or without trackKey) shows "Lyrics are turned off"', () => {
  const ctl = setup(['nowplaying', 'lyrics', 'stats']);
  ctl.setPage('lyrics', T0);
  ctl.onMessage({ type: 'lyrics', status: 'disabled' }, T0);
  let L = ctl.render(T0).lyrics;
  assert.strictEqual(L.status, 'disabled');
  assert.strictEqual(L.text, 'Lyrics are turned off');
  // lyrics come back on
  ctl.onMessage({ type: 'lyrics', trackKey: SPOT + '|Song|A', status: 'loading' }, T0 + 10);
  assert.strictEqual(ctl.render(T0 + 10).lyrics.status, 'loading');
  ctl.onMessage({ type: 'lyrics', trackKey: SPOT + '|Song|A', status: 'disabled' }, T0 + 20);
  assert.strictEqual(ctl.render(T0 + 20).lyrics.text, 'Lyrics are turned off');
  // and when the lyrics page itself is disabled the model says so too
  const c2 = setup(['nowplaying', 'stats']);
  L = c2.render(T0).lyrics;
  assert.strictEqual(L.status, 'disabled');
});
