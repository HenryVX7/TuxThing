'use strict';
// v4: lyric manual scroll / momentum / tap-to-seek, and the armed ("tap to highlight,
// swipe to seek") seekbar. Run: node --test web/test/
const test = require('node:test');
const assert = require('node:assert');
const CTP = require('../controls.js');

const T0 = 1000000;
const SERVER_T0 = 1797444437563;
const SPOT = 'org.mpris.MediaPlayer2.spotify';
const KEY = SPOT + '|Song|Artist';
const BAR = { left: 472, width: 300 };

// 20 lines, t = 2 s + 4 s·i; layout: 60 px boxes stacked (line 7 wraps: 140 px)
const LINES = [];
for (let i = 0; i < 20; i++) LINES.push({ t: 2000 + 4000 * i, text: 'line ' + i });
function mkGeom() {
  const tops = [];
  const heights = [];
  let y = 0;
  for (let i = 0; i < 20; i++) { const h = i === 7 ? 140 : 60; tops.push(y); heights.push(h); y += h; }
  return { centerY: 185, top: 78, left: 20, width: 760, height: 370, tops, heights };
}
const GEOM = mkGeom();
// viewport-relative y → stage y
const SY = (vy) => GEOM.top + vy;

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
    players: [{ id: SPOT, name: 'Spotify' }, { id: 'b', name: 'Other' }], pinned: null,
    mic: { present: true, muted: false }, player: mkPlayer()
  }, over || {});
}
function setup(opts) {
  opts = opts || {};
  const ctl = CTP.createControls({ now: T0 });
  ctl.onMessage({ type: 'hello', serverTime: SERVER_T0 }, T0);
  ctl.onMessage(mkState(opts.state), T0);
  if (opts.lyrics !== false) {
    ctl.setPage('lyrics', T0);
    ctl.onMessage({ type: 'lyrics', trackKey: KEY, status: 'ok', lines: LINES }, T0);
    ctl.setLyricsGeometry(KEY, GEOM);
  }
  ctl.takeCommands();
  return ctl;
}
const sc = (ctl, now) => ctl.render(now).lyrics.scroll;
// following at T0: position 60000 + 250 lead → line 14 (t=58000); centre = 185 - (tops[14] + 30)
const FOLLOW_T0 = 185 - (GEOM.tops[14] + 30);

function vdrag(ctl, x, y0, y1, t, steps, stepMs) {
  ctl.pointerDown(x, y0, null, null, t);
  for (let k = 1; k <= steps; k++) ctl.pointerMove(x, y0 + (y1 - y0) * k / steps, t + k * stepMs);
  return t + steps * stepMs;
}

// ================================================================== pure helpers

test('momentum is closed-form and frame-rate independent', () => {
  const a = CTP.momentumAt(0, 2, 100);
  const h = CTP.momentumAt(0, 2, 50);
  const b = CTP.momentumAt(h.y, h.v, 50);
  assert.ok(Math.abs(a.y - b.y) < 1e-9 && Math.abs(a.v - b.v) < 1e-12);
  // friction 0.95 per 60 Hz frame-equivalent
  assert.ok(Math.abs(CTP.momentumAt(0, 1, 1000 / 60).v - 0.95) < 1e-9);
  const d = CTP.momentumDuration(2);
  assert.ok(Math.abs(Math.abs(CTP.momentumAt(0, 2, d).v) - CTP.MOMENTUM_MIN_V) < 1e-9);
  assert.strictEqual(CTP.momentumDuration(0.01), 0);
});

test('scroll bounds, rubber band, centre offsets, hit-testing on layout boxes', () => {
  const b = CTP.scrollBounds(GEOM);
  assert.strictEqual(b.max, 185 - 30);                                 // first line centred
  assert.strictEqual(b.min, 185 - (GEOM.tops[19] + 30));               // last line centred
  assert.strictEqual(CTP.rubberBand(b.max + 100, b), b.max + 35);
  assert.strictEqual(CTP.rubberBand(b.min - 100, b), b.min - 35);
  assert.strictEqual(CTP.rubberBand(0, b), 0);
  assert.strictEqual(CTP.centerOffset(GEOM, 7), 185 - (GEOM.tops[7] + 70));
  // line 7 is a 140 px (wrapped) box: any y inside it hits it, regardless of visual scale
  const col = -300;
  assert.strictEqual(CTP.lineAtY(GEOM, col, GEOM.tops[7] + col + 1), 7);
  assert.strictEqual(CTP.lineAtY(GEOM, col, GEOM.tops[7] + col + 139), 7);
  assert.strictEqual(CTP.lineAtY(GEOM, col, GEOM.tops[8] + col), 8);
  assert.strictEqual(CTP.lineAtY(GEOM, col, col - 5), -1);
});

test('release velocity uses the last 100 ms and is 0 if the finger stopped', () => {
  const s = [{ t: 0, y: 0 }, { t: 50, y: 10 }, { t: 100, y: 60 }, { t: 150, y: 160 }];
  assert.strictEqual(CTP.releaseVelocity(s, 150), (160 - 10) / 100); // samples within 100 ms: t=50..150
  assert.strictEqual(CTP.releaseVelocity(s, 231), 0);                  // stale
  assert.strictEqual(CTP.releaseVelocity([{ t: 0, y: 0 }, { t: 10, y: 1000 }], 10), 4); // capped
});

// ================================================================== lyric scroll

test('following by default; vertical drag scrolls the column 1:1', () => {
  const ctl = setup();
  let s = sc(ctl, T0);
  assert.strictEqual(s.mode, 'follow');
  assert.strictEqual(s.y, FOLLOW_T0);
  ctl.pointerDown(400, 300, null, null, T0);
  ctl.pointerMove(400, 290, T0 + 20);                  // not locked yet
  assert.strictEqual(sc(ctl, T0 + 20).mode, 'follow');
  ctl.pointerMove(400, 250, T0 + 40);
  s = sc(ctl, T0 + 40);
  assert.strictEqual(s.mode, 'drag');
  assert.strictEqual(s.y, FOLLOW_T0 - 50);             // content stays under the finger
  ctl.pointerMove(400, 330, T0 + 60);
  assert.strictEqual(sc(ctl, T0 + 60).y, FOLLOW_T0 + 30);
  assert.strictEqual(ctl.render(T0 + 60).drag, null);  // not a page drag
  assert.strictEqual(ctl.getPage(), 'lyrics');
});

test('release with velocity → momentum that decelerates, then idle, then resumes after 4 s', () => {
  const ctl = setup();
  const tEnd = vdrag(ctl, 400, 300, 180, T0, 6, 16); // 120 px up in 96 ms
  assert.strictEqual(ctl.pointerUp(400, 180, tEnd), 'lyrics-scroll');
  let s = sc(ctl, tEnd);
  assert.strictEqual(s.mode, 'momentum');
  const y0 = s.y;
  const y1 = ctl.scrollFrame(tEnd + 100).y;
  const y2 = ctl.scrollFrame(tEnd + 200).y;
  assert.ok(y1 < y0 && y2 < y1, 'keeps moving up');
  assert.ok(y0 - y1 > y1 - y2, 'decelerates');
  // eventually stops
  let t = tEnd + 200;
  while (ctl.scrollFrame(t).mode === 'momentum') t += 16;
  s = sc(ctl, t);
  assert.strictEqual(s.mode, 'idle');
  const stopY = s.y;
  // auto-follow does NOT move the column while manual, though the current line advances
  const idxBefore = ctl.render(t).lyrics.index;
  ctl.tick(t + 3990);
  assert.strictEqual(sc(ctl, t + 3990).mode, 'idle');
  assert.strictEqual(sc(ctl, t + 3990).y, stopY);
  assert.ok(ctl.render(t + 3990).lyrics.index > idxBefore);
  ctl.tick(t + 4100);
  assert.strictEqual(sc(ctl, t + 4100).mode, 'follow');
});

test('slow release → idle (no momentum); 4 s resume timer restarted by touches, held touch blocks it', () => {
  const ctl = setup();
  const tEnd = vdrag(ctl, 400, 300, 200, T0, 5, 40);
  ctl.pointerMove(400, 200, tEnd + 200);              // finger rests
  ctl.pointerUp(400, 200, tEnd + 300);
  assert.strictEqual(sc(ctl, tEnd + 300).mode, 'idle');
  const t1 = tEnd + 300;
  ctl.tick(t1 + 3000);
  ctl.pointerDown(100, 400, null, null, t1 + 3000);   // touch and hold
  ctl.tick(t1 + 9000);
  assert.strictEqual(sc(ctl, t1 + 9000).mode, 'idle'); // held: never resumes
  ctl.pointerUp(100, 400, t1 + 9000);                 // tap outside the viewport
  ctl.tick(t1 + 12999);
  assert.strictEqual(sc(ctl, t1 + 12999).mode, 'idle');
  ctl.tick(t1 + 13000);
  assert.strictEqual(sc(ctl, t1 + 13000).mode, 'follow');
});

test('clamp: rubber band while dragging past the first line, eases back to the bound on release', () => {
  const ctl = setup();
  const b = CTP.scrollBounds(GEOM);
  // three slow drags down (340 px each) from line 14 reach past the first line
  let t = T0;
  for (let k = 0; k < 2; k++) { t = vdrag(ctl, 400, 100, 440, t, 4, 300); ctl.pointerUp(400, 440, t + 10); t += 100; }
  const yStart = sc(ctl, t).y;
  assert.strictEqual(yStart, FOLLOW_T0 + 680);
  const tEnd = vdrag(ctl, 400, 100, 440, t, 4, 300);
  const s = sc(ctl, tEnd);
  const raw = yStart + 340;
  assert.ok(raw > b.max);
  assert.strictEqual(s.y, b.max + (raw - b.max) * 0.35, 'resisted overscroll');
  ctl.pointerUp(400, 440, tEnd + 10);
  assert.strictEqual(sc(ctl, tEnd + 10).mode, 'idle');
  assert.strictEqual(sc(ctl, tEnd + 10).y, b.max);
});

test('clamp: momentum hard-stops at the last line', () => {
  const ctl = setup();
  const b = CTP.scrollBounds(GEOM);
  const tEnd = vdrag(ctl, 400, 440, 290, T0, 5, 10); // quick 150 px fling up
  ctl.pointerUp(400, 290, tEnd);
  assert.strictEqual(sc(ctl, tEnd).mode, 'momentum');
  let t = tEnd;
  while (ctl.scrollFrame(t).mode === 'momentum') t += 16;
  assert.strictEqual(sc(ctl, t).y, b.min);
});

test('a touch during momentum stops it and does not select a line', () => {
  const ctl = setup();
  const tEnd = vdrag(ctl, 400, 300, 180, T0, 6, 16);
  ctl.pointerUp(400, 180, tEnd);
  const yAt = sc(ctl, tEnd + 150).y;
  ctl.pointerDown(400, SY(185), null, null, tEnd + 150);
  assert.strictEqual(ctl.pointerUp(400, SY(185), tEnd + 200), 'momentum-stop');
  const s = sc(ctl, tEnd + 400);
  assert.strictEqual(s.mode, 'idle');
  assert.strictEqual(s.y, yAt);                        // frozen where the finger caught it
  assert.strictEqual(s.selected, null);
  assert.deepStrictEqual(ctl.takeCommands(), []);
});

test('tap selects a line (hint), tap another moves selection, tap again seeks to t-200 and resumes', () => {
  const ctl = setup();
  // line 16 is 2 lines below the centred line 14 (centres 60 px apart)
  const y16 = SY(185 + 120);
  assert.strictEqual(tapAt(ctl, y16, T0 + 100), 'tap-select');
  let s = sc(ctl, T0 + 100);
  assert.strictEqual(s.selected, 16);
  assert.strictEqual(s.selectedText, CTP.formatDuration(LINES[16].t));
  assert.strictEqual(s.mode, 'idle');                  // column holds still while selecting
  assert.strictEqual(s.y, FOLLOW_T0 + 0);              // (position at T0+100 still line 14)
  assert.strictEqual(tapAt(ctl, SY(185 + 60), T0 + 300), 'tap-select');
  assert.strictEqual(sc(ctl, T0 + 300).selected, 15);
  assert.deepStrictEqual(ctl.takeCommands(), []);
  assert.strictEqual(tapAt(ctl, SY(185 + 60), T0 + 500), 'tap-seek');
  assert.deepStrictEqual(ctl.takeCommands(), [{ type: 'seek_to', position_ms: LINES[15].t - 200 }]);
  s = sc(ctl, T0 + 560); // (the tap lands on release, T0+560)
  assert.strictEqual(s.mode, 'follow');
  assert.strictEqual(s.selected, null);
  assert.strictEqual(ctl.render(T0 + 560).lyrics.index, 15); // glides to the line we jumped to
  assert.strictEqual(s.y, 185 - (GEOM.tops[15] + 30));
});

// slow drags down until the first line is centred (returns the time afterwards)
function toTop(ctl, t) {
  for (let k = 0; k < 4; k++) { t = vdrag(ctl, 400, 100, 440, t, 4, 300); ctl.pointerUp(400, 440, t + 10); t += 100; }
  return t;
}

test('seek target never negative; tapping empty space clears the selection', () => {
  const ctl = setup();
  const b = CTP.scrollBounds(GEOM);
  let t = toTop(ctl, T0);
  assert.strictEqual(sc(ctl, t).y, b.max);
  tapAt(ctl, SY(185), t);
  assert.strictEqual(sc(ctl, t + 100).selected, 0);
  ctl.onMessage({ type: 'lyrics', trackKey: KEY, status: 'ok', lines: [{ t: 100, text: 'x' }].concat(LINES.slice(1)) }, t + 150);
  ctl.setLyricsGeometry(KEY, GEOM);      // same track: selection survives a re-measure
  assert.strictEqual(tapAt(ctl, SY(185), t + 200), 'tap-seek'); // line 0 now at t=100 → max(0, -100)
  assert.deepStrictEqual(ctl.takeCommands(), [{ type: 'seek_to', position_ms: 0 }]);
  // empty space above the first line clears a selection
  t = toTop(ctl, t + 1000);
  tapAt(ctl, SY(185), t);
  assert.strictEqual(sc(ctl, t + 100).selected, 0);
  assert.strictEqual(tapAt(ctl, SY(20), t + 200), 'tap-none');
  assert.strictEqual(sc(ctl, t + 300).selected, null);
});

function tapAt(ctl, y, t) {
  ctl.pointerDown(400, y, null, null, t);
  return ctl.pointerUp(402, y + 3, t + 60);
}

test('selection clears when auto-follow resumes after 4 s idle', () => {
  const ctl = setup();
  tapAt(ctl, SY(185 + 60), T0);
  assert.strictEqual(sc(ctl, T0 + 100).selected, 15);
  ctl.tick(T0 + 60 + 4000);
  const s = sc(ctl, T0 + 4060);
  assert.strictEqual(s.mode, 'follow');
  assert.strictEqual(s.selected, null);
});

test('no-seek player: first tap shows a toast and selects nothing', () => {
  const ctl = setup({ state: { player: mkPlayer({ canSeek: false }) } });
  assert.strictEqual(tapAt(ctl, SY(185), T0), 'tap-noseek');
  const r = ctl.render(T0 + 100);
  assert.strictEqual(r.toast, 'Can’t seek in this player');
  assert.strictEqual(r.lyrics.scroll.selected, null);
  assert.strictEqual(r.lyrics.scroll.mode, 'follow');
  const c2 = setup({ state: { player: mkPlayer({ lengthMs: null }) } });
  assert.strictEqual(tapAt(c2, SY(185), T0), 'tap-noseek');
});

test('track change, page change and Back reset to auto-follow instantly', () => {
  const ctl = setup();
  vdrag(ctl, 400, 300, 200, T0, 4, 40);
  ctl.pointerUp(400, 200, T0 + 400);
  tapAt(ctl, SY(185), T0 + 500);
  assert.strictEqual(sc(ctl, T0 + 600).mode, 'idle');
  // same track, new state → stays manual
  ctl.onMessage(mkState(), T0 + 700);
  assert.strictEqual(sc(ctl, T0 + 700).mode, 'idle');
  // track change
  ctl.onMessage(mkState({ player: mkPlayer({ title: 'Other song' }) }), T0 + 800);
  ctl.onMessage({ type: 'lyrics', trackKey: SPOT + '|Other song|Artist', status: 'ok', lines: LINES }, T0 + 800);
  ctl.setLyricsGeometry(SPOT + '|Other song|Artist', GEOM);
  let s = ctl.render(T0 + 800).lyrics.scroll;
  assert.strictEqual(s.mode, 'follow');
  assert.strictEqual(s.selected, null);
  // page change
  tapAt(ctl, SY(185), T0 + 900);
  assert.strictEqual(ctl.render(T0 + 1000).lyrics.scroll.mode, 'idle');
  ctl.pageStep(1, T0 + 1100);
  ctl.pageStep(-1, T0 + 1200);
  s = ctl.render(T0 + 1200).lyrics.scroll;
  assert.strictEqual(s.mode, 'follow');
  assert.strictEqual(s.selected, null);
  // Back
  tapAt(ctl, SY(185), T0 + 1300);
  ctl.keyDown('Escape', false, T0 + 1400);
  ctl.keyUp('Escape', T0 + 1450);
  ctl.setPage('lyrics', T0 + 1500);
  s = ctl.render(T0 + 1500).lyrics.scroll;
  assert.strictEqual(s.mode, 'follow');
  assert.strictEqual(s.selected, null);
});

test('wake-only touch on the lyrics page does nothing else', () => {
  const ctl = CTP.createControls({ device: true, now: T0 });
  ctl.onMessage({ type: 'hello', serverTime: SERVER_T0 }, T0);
  ctl.onMessage(mkState({ player: mkPlayer({ status: 'Paused' }) }), T0);
  ctl.setPage('lyrics', T0);
  ctl.onMessage({ type: 'lyrics', trackKey: KEY, status: 'ok', lines: LINES }, T0);
  ctl.setLyricsGeometry(KEY, GEOM);
  ctl.tick(T0 + 600000); // dimmed
  ctl.takeCommands();
  assert.strictEqual(tapAt(ctl, SY(185), T0 + 600100), null);
  assert.deepStrictEqual(ctl.takeCommands(), [{ type: 'backlight', on: true }]);
  assert.strictEqual(ctl.render(T0 + 600200).lyrics.scroll.selected, null);
  vdrag(ctl, 400, 300, 150, T0 + 610000, 3, 16); // (not dimmed anymore) normal drag works
  assert.strictEqual(ctl.render(T0 + 610048).lyrics.scroll.mode, 'drag');
});

test('horizontal drags on the lyrics page still change pages; knob still volume', () => {
  const ctl = setup();
  ctl.pointerDown(600, 300, null, null, T0);
  ctl.pointerMove(560, 302, T0 + 30);
  assert.deepStrictEqual(ctl.render(T0 + 30).drag, { dx: -40 });
  assert.strictEqual(sc(ctl, T0 + 30).mode, 'follow');
  assert.strictEqual(ctl.pointerUp(450, 302, T0 + 100), 'swipe-next');
  assert.strictEqual(ctl.getPage(), 'stats');
  ctl.setPage('lyrics', T0 + 200);
  ctl.takeCommands();
  ctl.knob(1, T0 + 300);
  assert.deepStrictEqual(ctl.takeCommands().map((c) => c.type), ['volume_step']);
});

// ================================================================== armed seekbar

function npSetup(opts) {
  return setup(Object.assign({ lyrics: false }, opts || {}));
}
function tapBar(ctl, t) {
  ctl.pointerDown(BAR.left + 100, 306, 'progress', BAR, t);
  return ctl.pointerUp(BAR.left + 102, 307, t + 60);
}

test('scrubTarget: relative, full width ≈ full track, clamped', () => {
  assert.strictEqual(CTP.scrubTarget(60000, 80, 200000, 800), 80000);
  assert.strictEqual(CTP.scrubTarget(60000, -400, 200000, 800), 0);
  assert.strictEqual(CTP.scrubTarget(190000, 200, 200000, 800), 200000);
});

test('tap on the bar arms it; no-seek player gets a toast and nothing arms', () => {
  const ctl = npSetup();
  assert.strictEqual(ctl.render(T0).seekArmed, false);
  assert.strictEqual(tapBar(ctl, T0), 'arm');
  assert.strictEqual(ctl.render(T0 + 60).seekArmed, true);
  assert.deepStrictEqual(ctl.takeCommands(), []);

  const c2 = npSetup({ state: { player: mkPlayer({ canSeek: false }) } });
  assert.strictEqual(tapBar(c2, T0), 'tap-noseek');
  assert.strictEqual(c2.render(T0 + 100).toast, 'Can’t seek in this player');
  assert.strictEqual(c2.render(T0 + 100).seekArmed, false);
  const c3 = npSetup({ state: { player: mkPlayer({ lengthMs: null }) } });
  assert.strictEqual(tapBar(c3, T0), 'tap-noseek');
});

test('armed: a horizontal swipe anywhere scrubs (relative, live, throttled) instead of paging', () => {
  const ctl = npSetup();
  tapBar(ctl, T0);
  // touch starts on the art at T0+1000 → from = 61000 (extrapolated)
  ctl.pointerDown(400, 200, 'art', null, T0 + 1000);
  ctl.pointerMove(420, 201, T0 + 1020);                     // 20 px → locks x
  assert.strictEqual(ctl.render(T0 + 1020).drag, null);     // no page drag
  assert.strictEqual(ctl.render(T0 + 1020).scrubbing, true);
  assert.deepStrictEqual(ctl.takeCommands(), [{ type: 'seek_to', position_ms: 61000 + 5000 }]);
  assert.strictEqual(ctl.render(T0 + 1020).elapsedText, '1:06'); // live target in the label
  ctl.pointerMove(480, 201, T0 + 1060);                     // throttled
  assert.deepStrictEqual(ctl.takeCommands(), []);
  ctl.tick(T0 + 1175);                                       // trailing send
  assert.deepStrictEqual(ctl.takeCommands(), [{ type: 'seek_to', position_ms: 61000 + 20000 }]);
  ctl.pointerMove(400 - 800, 201, T0 + 1300);               // clamp to 0
  assert.strictEqual(ctl.pointerUp(-400, 201, T0 + 1310), 'scrub');
  assert.deepStrictEqual(ctl.takeCommands(), [{ type: 'seek_to', position_ms: 0 }]);
  assert.strictEqual(ctl.getPage(), 'nowplaying');
  assert.strictEqual(ctl.isArmed(), true);                  // still armed after a scrub
  // the bar does not jump back to a stale server position right after
  ctl.onMessage(mkState({ serverTime: SERVER_T0 + 1400 }), T0 + 1400);
  assert.ok(ctl.positionMs(T0 + 1400) < 1000);
});

test('armed: vertical gestures do nothing', () => {
  const ctl = npSetup();
  tapBar(ctl, T0);
  ctl.pointerDown(400, 100, null, null, T0 + 500);
  ctl.pointerMove(402, 200, T0 + 550);
  assert.strictEqual(ctl.pointerUp(402, 300, T0 + 600), null);
  assert.deepStrictEqual(ctl.takeCommands(), []);
  assert.strictEqual(ctl.isArmed(), true);
});

test('tapping the bar again while armed disarms it (toggle), and the next tap re-arms', () => {
  const ctl = npSetup();
  assert.strictEqual(tapBar(ctl, T0), 'arm');
  assert.strictEqual(ctl.isArmed(), true);
  assert.strictEqual(tapBar(ctl, T0 + 1000), 'disarm');
  assert.strictEqual(ctl.isArmed(), false);
  assert.deepStrictEqual(ctl.takeCommands().filter((c) => c.type === 'seek_to'), []);
  assert.strictEqual(tapBar(ctl, T0 + 2000), 'arm');
  assert.strictEqual(ctl.isArmed(), true);
});

test('disarm 3 s after the last touch ends; each touch restarts it', () => {
  const ctl = npSetup();
  tapBar(ctl, T0);                       // touch ends T0+60
  ctl.tick(T0 + 2000);
  // a scrub ends at T0+2500 and restarts the timer
  ctl.pointerDown(300, 200, null, null, T0 + 2000);
  ctl.pointerMove(340, 200, T0 + 2100);
  ctl.pointerUp(340, 200, T0 + 2500);
  ctl.tick(T0 + 5000);
  assert.strictEqual(ctl.isArmed(), true);
  // a scrub ends at T0+5500
  ctl.pointerDown(300, 200, null, null, T0 + 5000);
  ctl.pointerMove(340, 200, T0 + 5100);
  ctl.tick(T0 + 9000);                   // finger still down: no disarm
  assert.strictEqual(ctl.isArmed(), true);
  ctl.pointerUp(340, 200, T0 + 9000);
  ctl.tick(T0 + 11999);
  assert.strictEqual(ctl.isArmed(), true);
  ctl.tick(T0 + 12000);
  assert.strictEqual(ctl.isArmed(), false);
});

test('armed: a tap anywhere else ONLY disarms (tap art does not play/pause)', () => {
  const ctl = npSetup();
  tapBar(ctl, T0);
  ctl.takeCommands();
  ctl.pointerDown(200, 200, 'art', null, T0 + 500);
  assert.strictEqual(ctl.pointerUp(200, 200, T0 + 560), 'disarm');
  assert.strictEqual(ctl.isArmed(), false);
  assert.deepStrictEqual(ctl.takeCommands(), []);
  // now unarmed, the same tap plays/pauses again
  ctl.pointerDown(200, 200, 'art', null, T0 + 700);
  assert.strictEqual(ctl.pointerUp(200, 200, T0 + 760), 'tap-art');
});

test('Back, page change, track/player change and knob seek mode disarm', () => {
  const ctl = npSetup();
  tapBar(ctl, T0);
  ctl.keyDown('Escape', false, T0 + 100); ctl.keyUp('Escape', T0 + 150);
  assert.strictEqual(ctl.isArmed(), false);

  tapBar(ctl, T0 + 200);
  ctl.pageStep(1, T0 + 300);
  assert.strictEqual(ctl.isArmed(), false);
  ctl.setPage('nowplaying', T0 + 400);

  tapBar(ctl, T0 + 500);
  ctl.onMessage(mkState({ player: mkPlayer({ title: 'Next' }) }), T0 + 600);
  assert.strictEqual(ctl.isArmed(), false);

  tapBar(ctl, T0 + 700);
  ctl.onMessage(mkState({ player: mkPlayer({ id: 'b', name: 'Other', title: 'Next' }) }), T0 + 800);
  assert.strictEqual(ctl.isArmed(), false);

  tapBar(ctl, T0 + 900);
  ctl.keyDown('Enter', false, T0 + 1000);
  ctl.tick(T0 + 1600);                    // long-press → seek mode
  assert.strictEqual(ctl.isSeeking(), true);
  assert.strictEqual(ctl.isArmed(), false);
});

test('wake-only tap on the bar does not arm; touches count as input for auto-clock', () => {
  const ctl = npSetup({ state: { player: mkPlayer({ status: 'Paused' }) } });
  ctl.tick(T0 + 30000);
  assert.strictEqual(ctl.render(T0 + 30000).view, 'clock');
  assert.strictEqual(tapBar(ctl, T0 + 31000), null);
  assert.strictEqual(ctl.isArmed(), false);
  assert.strictEqual(ctl.render(T0 + 31100).view, 'nowplaying');
  tapBar(ctl, T0 + 40000);
  assert.strictEqual(ctl.isArmed(), true);
  ctl.tick(T0 + 61000);                   // 21 s after the last touch: no auto-clock yet
  assert.strictEqual(ctl.render(T0 + 61000).view, 'nowplaying');
});
