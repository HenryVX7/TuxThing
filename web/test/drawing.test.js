'use strict';
const test = require('node:test');
const assert = require('node:assert');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const { openPage } = require('./page-dom.js');

const root = path.join(__dirname, '..', '..');
const loader = fs.readFileSync(path.join(root, 'device', 'loader', 'index.html'), 'utf8');
const styles = {
  page: fs.readFileSync(path.join(root, 'web', 'style.css'), 'utf8'),
  loader: /<style>([\s\S]*)<\/style>/.exec(loader)[1]
};
const SERVER_T0 = 1797444437563;
const MIN = 60000;

const hello = { type: 'hello', serverTime: SERVER_T0, config: { pages: ['nowplaying', 'lyrics'] } };
function state(player) {
  return {
    type: 'state', serverTime: SERVER_T0, tzOffsetMinutes: 0, volume: { level: 40, muted: false }, volumeAck: 0,
    players: [{ id: 'a', name: 'A' }], pinned: null,
    player: Object.assign({ id: 'a', name: 'A', status: 'Playing', title: 'Song', artist: 'X', lengthMs: 200000,
      positionMs: 0, positionAt: SERVER_T0, rate: 1, canSeek: true }, player)
  };
}
const call = {
  type: 'discord', status: 'connected',
  call: { kind: 'group', participants: [{ id: 'me', name: 'Me', self: true }, { id: 'you', name: 'You', speaking: true }] }
};

function open(player) {
  const page = openPage();
  page.receive(hello);
  page.receive(state(player));
  return page;
}
function recordTransforms(node) {
  const seen = [];
  Object.defineProperty(node.style, 'transform', { set: (v) => seen.push(v), get: () => seen[seen.length - 1] });
  return seen;
}

for (const [where, name] of [['page', 'offline-blink'], ['loader', 'blink']]) {
  test('the Disconnected dot draws a few frames per cycle on the ' + where, () => {
    const use = new RegExp('animation: ' + name + ' ([\\d.]+)s steps\\(1, end\\) infinite;').exec(styles[where]);
    assert.ok(use, 'stepped animation');
    const frames = new RegExp('@keyframes ' + name + ' \\{((?:[^{}]|\\{[^{}]*\\})*)\\}').exec(styles[where])[1];
    const levels = Array.from(frames.matchAll(/\{ opacity: ([\d.]+); \}/g), (m) => m[1]);
    assert.ok(levels.length >= 2 && levels.length <= 3, levels.join());
    assert.strictEqual(new Set(levels).size, levels.length);
    assert.ok(levels.length / Number(use[1]) <= 1, 'at most one frame a second');
  });
}

test('every endless animation is stepped', () => {
  for (const css of Object.values(styles)) {
    const endless = css.match(/animation:[^;]*infinite[^;]*;/g);
    assert.ok(endless.length > 0);
    for (const rule of endless) assert.match(rule, /steps\(/);
  }
});

test('the progress bar moves by whole pixels only', () => {
  const page = open({});
  const width = page.px(page.find('#bar-fill'), 'width');
  page.pass(100);
  const seen = recordTransforms(page.find('#bar-fill'));
  page.pass(MIN);
  assert.ok(seen.length >= 89 && seen.length <= 91, seen.length + ' moves for 90 pixels');
  for (const v of seen) {
    const px = parseFloat(/^scaleX\((.*)\)$/.exec(v)[1]) * width;
    assert.ok(Math.abs(px - Math.round(px)) < 1e-6, v);
  }
});

test('a scrub moves the bar through every pixel', () => {
  const page = open({});
  page.pass(100);
  const width = page.px(page.find('#bar-fill'), 'width');
  const bar = { left: 472, width };
  const seen = recordTransforms(page.find('#bar-fill'));
  page.controls.pointerDown(472, 306, 'progress', bar, page.clock());
  page.controls.pointerUp(472, 306, page.clock());
  assert.ok(page.controls.isArmed());
  page.controls.pointerDown(472, 306, 'progress', bar, page.clock());
  for (let x = 472; x <= 632; x++) {
    page.controls.pointerMove(x, 306, page.clock());
    page.pass(100);
  }
  const at = seen.map((v) => Math.round(parseFloat(v.slice(7)) * width));
  const locked = at.indexOf(5);
  assert.deepStrictEqual(at.slice(locked), Array.from({ length: 56 }, (_, i) => i + 5));
});

test('a lost Discord call leaves the screen to the clock, and a touch shows it again', () => {
  const page = open({});
  page.receive(call);
  page.controls.setPage('discord', page.clock());
  const shown = (name) => page.find('#pg-' + name).classList.contains('shown');
  page.pass(2000);
  assert.deepStrictEqual([shown('discord'), shown('nowplaying')], [true, false]);
  page.controls.onDisconnect(page.clock());
  page.pass(44000);
  assert.deepStrictEqual([shown('discord'), shown('nowplaying')], [true, false]);
  page.pass(2000);
  assert.deepStrictEqual([shown('discord'), shown('nowplaying')], [false, true]);
  assert.ok(page.find('#stage').classList.contains('view-clock'));
  page.controls.pointerDown(1, 1, null, null, page.clock());
  page.controls.pointerUp(1, 1, page.clock());
  page.pass(2000);
  assert.deepStrictEqual([shown('discord'), shown('nowplaying')], [true, false]);
});

test('the clock without the PC draws nothing but the minute and the dot', () => {
  const page = open({});
  page.controls.onDisconnect(page.clock());
  page.pass(MIN);
  const writes = [];
  for (const node of page.find('#stage').all()) {
    const set = (what) => (v) => writes.push(node.id + ' ' + what + ' ' + v);
    Object.defineProperty(node, 'textContent', { set: set('text') });
    Object.defineProperty(node, 'className', { set: set('class') });
    Object.defineProperty(node, 'style', { value: new Proxy({}, { set: (t, k, v) => { set(k)(v); return true; } }) });
    node.setAttribute = (k, v) => set(k)(v);
  }
  page.pass(3 * MIN);
  assert.deepStrictEqual(Array.from(new Set(writes.map((w) => w.split(' ')[0]))).sort(), ['big-time', 'small-clock']);
  assert.strictEqual(writes.length, 6);
});

test('the loader writes its clock once a minute', () => {
  const writes = [];
  let ticks = SERVER_T0 - (SERVER_T0 % MIN) + 500;
  let timers = [];
  const node = (id) => ({ set textContent(v) { writes.push(id + ' ' + v); } });
  class Clock extends Date {
    constructor(at) { super(at); }
    static now() { return ticks; }
  }
  vm.runInNewContext(/<script>([\s\S]*)<\/script>/.exec(loader)[1], {
    window: { localStorage: { getItem: (k) => (k === 'ctp.tzOffsetMinutes' ? '0' : null) } },
    document: { getElementById: node }, Date: Clock, location: {}, fetch: () => new Promise(() => {}),
    setTimeout: (run, ms) => { timers.push({ run, at: ticks + ms }); }, clearTimeout() {}
  });
  assert.strictEqual(writes.length, 3);
  const end = ticks + 3 * MIN;
  while (timers.some((t) => t.at <= end)) {
    timers.sort((a, b) => a.at - b.at);
    const next = timers.shift();
    ticks = next.at;
    next.run();
  }
  assert.strictEqual(writes.length, 6);
});

test('the page loads itself again only when the service brings another build of it', () => {
  const page = openPage();
  const greet = (build) => page.receive(Object.assign({}, hello, build ? { build } : {}));
  for (const build of [undefined, 'one', 'one', undefined, 'one']) greet(build);
  assert.strictEqual(page.reloads(), 0);
  greet('two');
  assert.strictEqual(page.reloads(), 1);
});
