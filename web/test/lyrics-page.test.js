'use strict';
const test = require('node:test');
const assert = require('node:assert');
const CTP = require('../controls.js');

const T0 = 1000000;
const SERVER_T0 = 1797444437563;
const SPOT = 'org.mpris.MediaPlayer2.spotify';
const SUBSCRIBE = { type: 'subscribe', topics: ['lyrics'] };

function state(title, over) {
  const player = title === null ? null : Object.assign({ id: SPOT, name: 'Spotify', status: 'Playing', title,
    artist: 'A', lengthMs: 200000, positionMs: 1000, positionAt: SERVER_T0, rate: 1, canSeek: true }, over || {});
  return { type: 'state', serverTime: SERVER_T0, volume: { level: 40, muted: false }, volumeAck: 0,
    players: player ? [{ id: SPOT, name: 'Spotify' }] : [], pinned: null, player };
}
function lyrics(title, status) {
  const m = { type: 'lyrics', trackKey: SPOT + '|' + title + '|A', status };
  if (status === 'ok') m.lines = [{ t: 0, text: 'la' }];
  return m;
}
function setup(status) {
  const ctl = CTP.createControls({ now: T0 });
  ctl.onMessage({ type: 'hello', serverTime: SERVER_T0, config: { pages: ['nowplaying', 'lyrics'] } }, T0);
  assert.deepStrictEqual(ctl.takeCommands(), [SUBSCRIBE]);
  ctl.onMessage(state('One'), T0);
  if (status) ctl.onMessage(lyrics('One', status), T0);
  return ctl;
}
const pages = (ctl) => ctl.render(T0).pages;

test('the page shows up once the song turns out to have lyrics', () => {
  const ctl = setup();
  assert.deepStrictEqual(pages(ctl), ['nowplaying']);
  ctl.onMessage(lyrics('One', 'loading'), T0);
  assert.deepStrictEqual(pages(ctl), ['nowplaying']);
  ctl.onMessage(lyrics('One', 'ok'), T0);
  assert.deepStrictEqual(pages(ctl), ['nowplaying', 'lyrics']);
  assert.strictEqual(ctl.getPage(), 'nowplaying');
  ctl.onMessage(state('Two'), T0);
  assert.deepStrictEqual(pages(ctl), ['nowplaying']);
});

test('no lyrics, an empty result, no player or no title: no page, swipes do nothing', () => {
  const ctl = setup('none');
  assert.deepStrictEqual(pages(ctl), ['nowplaying']);
  ctl.pageStep(1, T0);
  ctl.setPage('lyrics', T0);
  assert.strictEqual(ctl.getPage(), 'nowplaying');
  ctl.onMessage(Object.assign(lyrics('One', 'ok'), { lines: [] }), T0);
  assert.deepStrictEqual(pages(ctl), ['nowplaying']);
  ctl.onMessage(state(null), T0);
  assert.deepStrictEqual(pages(ctl), ['nowplaying']);
  ctl.onMessage(state(''), T0);
  assert.deepStrictEqual(pages(ctl), ['nowplaying']);
});

test('on the page: it stays while loading, leaves without lyrics and comes back with them', () => {
  const ctl = setup('ok');
  ctl.setPage('lyrics', T0);
  ctl.onMessage(state('Two'), T0 + 10);
  ctl.onMessage(lyrics('Two', 'loading'), T0 + 20);
  assert.strictEqual(ctl.getPage(), 'lyrics');
  ctl.onMessage(lyrics('Two', 'none'), T0 + 30);
  assert.strictEqual(ctl.getPage(), 'nowplaying');
  assert.strictEqual(ctl.render(T0 + 30).lyrics.text, 'No synced lyrics');
  ctl.onMessage(state('Three'), T0 + 40);
  ctl.onMessage(lyrics('Three', 'loading'), T0 + 40);
  assert.strictEqual(ctl.getPage(), 'nowplaying');
  ctl.onMessage(lyrics('Three', 'ok'), T0 + 50);
  assert.strictEqual(ctl.getPage(), 'lyrics');
});

test('it does not come back after Back, or while the knob seeks', () => {
  const ctl = setup('ok');
  ctl.setPage('lyrics', T0);
  ctl.onMessage(lyrics('One', 'none'), T0 + 10);
  ctl.keyDown('Escape', false, T0 + 20);
  ctl.keyUp('Escape', T0 + 30);
  ctl.onMessage(lyrics('One', 'ok'), T0 + 40);
  assert.strictEqual(ctl.getPage(), 'nowplaying');

  const c2 = setup('ok');
  c2.setPage('lyrics', T0);
  c2.onMessage(lyrics('One', 'none'), T0 + 10);
  c2.keyDown('Enter', false, T0 + 100);
  c2.tick(T0 + 700);
  c2.keyUp('Enter', T0 + 750);
  assert.strictEqual(c2.isSeeking(), true);
  c2.onMessage(lyrics('One', 'ok'), T0 + 800);
  assert.strictEqual(c2.getPage(), 'nowplaying');
  assert.strictEqual(c2.isSeeking(), true);
});

test('leaving while loading takes the page away', () => {
  const ctl = setup('ok');
  ctl.setPage('lyrics', T0);
  ctl.onMessage(state('Two'), T0 + 10);
  ctl.setPage('nowplaying', T0 + 20);
  assert.deepStrictEqual(pages(ctl), ['nowplaying']);
});

test('a failed lookup keeps the page; opening it asks again', () => {
  const ctl = setup('error');
  assert.deepStrictEqual(pages(ctl), ['nowplaying', 'lyrics']);
  ctl.takeCommands();
  ctl.setPage('lyrics', T0);
  assert.deepStrictEqual(ctl.takeCommands(), [SUBSCRIBE]);
});

test('a page restored after a reload stays until the song is known', () => {
  const old = setup('ok');
  old.setPage('lyrics', T0);
  const ctl = CTP.createControls({ device: true, now: T0, resume: old.recoveryState() });
  ctl.onMessage({ type: 'hello', serverTime: SERVER_T0, config: { pages: ['nowplaying', 'lyrics'] } }, T0);
  ctl.onMessage(state('One'), T0);
  assert.strictEqual(ctl.getPage(), 'lyrics');
  ctl.onMessage(lyrics('One', 'none'), T0);
  assert.strictEqual(ctl.getPage(), 'nowplaying');
});
