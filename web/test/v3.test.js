'use strict';
// v3 polish: lyric glide lead time, page-drag decisions. Run: node --test web/test/
const test = require('node:test');
const assert = require('node:assert');
const CTP = require('../controls.js');

const T0 = 1000000;
const SERVER_T0 = 1797444437563;
const SPOT = 'org.mpris.MediaPlayer2.spotify';
const BAR = { left: 472, width: 300 };

function mkPlayer(over) {
  return Object.assign({
    id: SPOT, name: 'Spotify', status: 'Playing', title: 'Song', artist: 'Artist', album: 'Album',
    artUrl: null, iconUrl: null, lengthMs: 200000, positionMs: 60000, positionAt: SERVER_T0, rate: 1.0,
    canSeek: true, canGoNext: true, canGoPrevious: true, canPlayPause: true
  }, over || {});
}
function mkState(over) {
  return Object.assign({
    type: 'state', serverTime: SERVER_T0, volume: { level: 40, muted: false }, volumeAck: 0,
    players: [{ id: SPOT, name: 'Spotify' }], pinned: null,
    mic: { present: true, muted: false }, player: mkPlayer()
  }, over || {});
}
function setup(opts) {
  opts = opts || {};
  const ctl = CTP.createControls({ now: T0 });
  ctl.onMessage({ type: 'hello', serverTime: SERVER_T0 }, T0);
  ctl.onMessage(mkState(opts.state), T0);
  ctl.takeCommands();
  return ctl;
}

// ------------------------------------------------------------------ lyrics lead

test('lyric lead: a line becomes current LYRICS_LEAD_MS before its timestamp', () => {
  assert.strictEqual(CTP.LYRICS_LEAD_MS, 250);
  const lines = [{ t: 1000 }, { t: 5000 }];
  assert.strictEqual(CTP.lyricsIndexAt(lines, 749), -1);
  assert.strictEqual(CTP.lyricsIndexAt(lines, 750), 0);
  assert.strictEqual(CTP.lyricsIndexAt(lines, 4749), 0);
  assert.strictEqual(CTP.lyricsIndexAt(lines, 4750), 1);
});

test('lyric lead applied to the render model (extrapolated position)', () => {
  const ctl = setup();
  ctl.setPage('lyrics', T0);
  const key = SPOT + '|Song|Artist';
  ctl.onMessage({ type: 'lyrics', trackKey: key, status: 'ok', lines: [{ t: 50000, text: 'a' }, { t: 61000, text: 'b' }] }, T0);
  // position 60000 at T0, playing → 61000 is reached at T0+1000; current switches at T0+750
  assert.strictEqual(ctl.render(T0 + 749).lyrics.index, 0);
  assert.strictEqual(ctl.render(T0 + 750).lyrics.index, 1);
});

// ------------------------------------------------------------------ drag decisions

test('dragAxis locks after DRAG_LOCK_PX to the dominant axis', () => {
  assert.strictEqual(CTP.dragAxis(5, 3), null);
  assert.strictEqual(CTP.dragAxis(-12, 4), 'x');
  assert.strictEqual(CTP.dragAxis(12, 12), 'y');
  assert.strictEqual(CTP.dragAxis(3, -15), 'y');
});

test('dragDecision: flick, >30% of width, or snap back', () => {
  const dd = CTP.dragDecision;
  assert.strictEqual(dd(-80, 0, 200, 800), 1);     // quick flick left → next
  assert.strictEqual(dd(80, 0, 200, 800), -1);     // quick flick right → prev
  assert.strictEqual(dd(-200, 0, 1500, 800), 0);   // slow, < 30 % → snap back
  assert.strictEqual(dd(-241, 0, 1500, 800), 1);   // slow, > 30 % → next
  assert.strictEqual(dd(250, 30, 3000, 800), -1);
  assert.strictEqual(dd(-30, 0, 100, 800), 0);     // too short for anything
});

test('pageDirection / neighborPage wrap the right way', () => {
  assert.strictEqual(CTP.pageDirection('nowplaying', 'lyrics'), 1);
  assert.strictEqual(CTP.pageDirection('lyrics', 'stats'), 1);
  assert.strictEqual(CTP.pageDirection('stats', 'nowplaying'), 1);   // wrap forward
  assert.strictEqual(CTP.pageDirection('nowplaying', 'stats'), -1);  // wrap backward
  assert.strictEqual(CTP.pageDirection('lyrics', 'nowplaying'), -1); // Back from lyrics
  assert.strictEqual(CTP.pageDirection('stats', 'stats'), 0);
  assert.strictEqual(CTP.neighborPage('stats', 1), 'nowplaying');
  assert.strictEqual(CTP.neighborPage('nowplaying', -1), 'stats');
});

test('render.drag follows the finger once locked horizontal; release commits or cancels', () => {
  const ctl = setup();
  ctl.pointerDown(600, 200, null, null, T0);
  ctl.pointerMove(595, 202, T0 + 20);
  assert.strictEqual(ctl.render(T0 + 20).drag, null); // not locked yet
  ctl.pointerMove(560, 205, T0 + 60);
  assert.deepStrictEqual(ctl.render(T0 + 60).drag, { dx: -40 });
  ctl.pointerMove(280, 210, T0 + 1500);            // slow drag to 40 %
  assert.deepStrictEqual(ctl.render(T0 + 1500).drag, { dx: -320 });
  assert.strictEqual(ctl.pointerUp(280, 210, T0 + 1600), 'swipe-next');
  assert.strictEqual(ctl.getPage(), 'lyrics');
  assert.strictEqual(ctl.render(T0 + 1600).drag, null);

  // slow short drag snaps back, page unchanged
  ctl.pointerDown(300, 200, null, null, T0 + 5000);
  ctl.pointerMove(400, 200, T0 + 5800);
  assert.strictEqual(ctl.pointerUp(400, 200, T0 + 5900), 'drag-cancel');
  assert.strictEqual(ctl.getPage(), 'lyrics');

  // wrap backwards by dragging right from nowplaying
  ctl.setPage('nowplaying', T0 + 6000);
  ctl.pointerDown(100, 200, null, null, T0 + 7000);
  ctl.pointerMove(400, 200, T0 + 7900);
  assert.deepStrictEqual(ctl.render(T0 + 7900).drag, { dx: 300 });
  assert.strictEqual(ctl.pointerUp(400, 200, T0 + 8000), 'swipe-prev');
  assert.strictEqual(ctl.getPage(), 'stats');
});

test('vertical gestures never drag pages', () => {
  const ctl = setup();
  ctl.pointerDown(400, 100, null, null, T0);
  ctl.pointerMove(402, 130, T0 + 50);
  ctl.pointerMove(500, 140, T0 + 100); // later horizontal drift doesn't re-lock
  assert.strictEqual(ctl.render(T0 + 100).drag, null);
  assert.strictEqual(ctl.pointerUp(500, 140, T0 + 150), null);
  assert.strictEqual(ctl.getPage(), 'nowplaying');
});

test('a wake-only touch never drags', () => {
  const ctl = setup({ state: { player: mkPlayer({ status: 'Paused' }) } });
  ctl.tick(T0 + 30000); // auto-clock
  ctl.pointerDown(600, 200, null, null, T0 + 31000);
  ctl.pointerMove(300, 200, T0 + 31100);
  assert.strictEqual(ctl.render(T0 + 31100).drag, null);
  assert.strictEqual(ctl.pointerUp(300, 200, T0 + 31200), null);
  assert.strictEqual(ctl.getPage(), 'nowplaying');
  assert.strictEqual(ctl.render(T0 + 31200).view, 'nowplaying');
});
