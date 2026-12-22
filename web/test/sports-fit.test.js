'use strict';
const test = require('node:test');
const assert = require('node:assert');
const { openPage } = require('./page-dom.js');

const SERVER_T0 = 1797444430000;
const STAGE = 800;
const DEJAVU_BOLD = { ' ': 348, "'": 306, '+': 838, '/': 365, ':': 400, '.': 380, '<': 838, A: 774, B: 762, C: 734, D: 830,
  E: 683, F: 683, H: 837, I: 372, L: 637, M: 995, N: 837, O: 850, P: 733, R: 770, S: 720, T: 682, U: 812, W: 1103, Y: 724,
  a: 675, b: 716, c: 593, d: 716, e: 678, f: 435, g: 716, h: 712, i: 343, l: 343, m: 1042, n: 712, o: 687, p: 716, r: 493,
  s: 595, t: 478, u: 712, x: 645, y: 652 };
for (const digit of '0123456789') DEJAVU_BOLD[digit] = 696;

const page = openPage();
page.receive({ type: 'hello', serverTime: SERVER_T0, config: { pages: ['nowplaying'] } });

const side = (abbr, score, logoUrl) => ({ abbr, score, color: '336699', logoUrl: logoUrl || null, record: '5-3', winner: false });
function show(over) {
  const game = Object.assign({ id: 'g', league: 'nba', state: 'in', start: SERVER_T0, period: '3rd', clock: '12:34', channel: null,
    away: side('BUF', 128, '/logo'), home: side('CHI', 128, '/logo'), situation: null, staleSince: null }, over);
  page.receive({ type: 'state', serverTime: SERVER_T0 + page.now(), players: [], player: null });
  page.receive({ type: 'sports', serverTime: SERVER_T0 + page.now(), games: [game] });
  if (page.controls.getPage() !== 'sports') page.controls.setPage('sports', page.now());
  page.pass(1000);
}

// ---- layout

function textWidth(node) {
  const size = page.px(node, 'font-size');
  return Array.from(node.textContent).reduce((sum, ch) => {
    assert.ok(DEJAVU_BOLD[ch], 'width of ' + ch);
    return sum + DEJAVU_BOLD[ch] * size / 1000 + page.px(node, 'letter-spacing');
  }, 0);
}
const around = (centre, width) => ({ left: centre - width / 2, right: centre + width / 2 });
function box(node, parent) {
  const width = page.px(node, 'width');
  const right = page.value(node, 'right');
  const left = right === null ? parent.left + page.px(node, 'left') : parent.right - parseFloat(right) - width;
  return { left, right: left + width };
}
const centred = (node, b) => around((b.left + b.right) / 2, textWidth(node));
const teamBox = (name) => box(page.find('#sp-' + name), { left: 0, right: STAGE });
const scoreNode = (name) => page.find('#sp-' + name + ' .sp-score');
const score = (name) => centred(scoreNode(name), box(scoreNode(name), teamBox(name)));
const middle = (line) => centred(page.find(line), box(page.find('#sp-mid'), { left: 0, right: STAGE }));

function assertMiddleFits(gap) {
  for (const line of ['#sp-top', '#sp-main']) {
    const text = page.find(line).textContent;
    const at = middle(line);
    const room = [at.left - score('away').right, score('home').left - at.right];
    assert.ok(Math.min(...room) >= gap, line + ' "' + text + '" has ' + room.map((n) => n.toFixed(1)));
    assert.ok(at.right - at.left <= page.px(page.find('#sp-mid'), 'width'), text + ' is cut off');
  }
}

test('without a logo, abbreviation and possession marker fit the logo box in a wide font', () => {
  for (const [abbr, possession] of [['UTAH'], ['LAFC'], ['RBNY'], ['CONN'], ['NE', 'away'], ['CHI', 'away'], ['WSH', 'away']]) {
    show({ away: side(abbr, 128), situation: { text: '', possession: possession || null } });
    const name = page.find('#sp-away .sp-abbr');
    const marker = page.find('#sp-away .sp-ball');
    assert.strictEqual(page.value(name, 'display'), null);
    assert.strictEqual(page.value(marker, 'display'), possession ? 'block' : 'none');
    const row = page.find('#sp-away .sp-under');
    assert.strictEqual(page.value(row, 'position'), 'absolute');
    const margin = page.value(marker, 'margin').split(' ').map(parseFloat);
    const extra = possession ? page.px(marker, 'width') + margin[1] + margin[3] : 0;
    assert.ok(textWidth(name) + extra <= page.px(row, 'width') + 0.5, abbr + ' ' + (textWidth(name) + extra));
  }
});

test('periods and clocks fit between three-digit scores in a wide font', () => {
  for (const period of ['Abandoned', 'Suspended', 'Postponed', 'Canceled', 'Delayed', 'Halftime', 'Extra time', 'Penalties', 'End 3rd',
    'Final/Pens', 'Final/2OT', 'Final/OT', 'Final/SO', 'Final/ET', 'Bot 10th', 'Mid 10th', 'End 10th', '2nd half']) {
    show({ period, clock: null });
    assert.strictEqual(page.find('#sp-main').textContent, period);
    assertMiddleFits(4);
    show({ period, staleSince: SERVER_T0 + page.now() - 125000 });
    assert.strictEqual(page.find('#sp-top').textContent, period);
    assertMiddleFits(4);
  }
  for (const clock of ['12:34', '0:08.4', "45+2'", "120+5'"]) {
    show({ clock });
    assert.strictEqual(page.find('#sp-main').textContent, clock);
    assertMiddleFits(4);
  }
});

test('the age of a stale score fits between three-digit scores in a wide font', () => {
  for (const [ms, text] of [[1000, '<1 min ago'], [280000, '4 min ago']]) {
    show({ staleSince: SERVER_T0 + page.now() - ms });
    assert.strictEqual(page.find('#sp-main').textContent, text);
    assertMiddleFits(4);
  }
});

// ---- rolling digits

function awayScores(away, ms, league) {
  page.receive({ type: 'sports', serverTime: SERVER_T0 + page.now(), games: [{ id: 'g', league: league || 'nfl', state: 'in',
    period: '3rd', clock: '12:34', away: side('BUF', away, '/logo'), home: side('CHI', 27, '/logo') }] });
  page.pass(ms);
}
function change(from, to, ms, league) {
  show({ league: league || 'nfl', away: side('BUF', from, '/logo'), home: side('CHI', 27, '/logo') });
  awayScores(to, ms, league);
}
const CHANGES = [[7, 8], [9, 10], [10, 9], [20, 27], [27, 30], [99, 100], [100, 99], [108, 128], [8, 101], [101, 8]];
const ink = (node) => textWidth(node) - page.px(node, 'letter-spacing') * node.textContent.length;
const advance = (node) => DEJAVU_BOLD[0] * page.px(node, 'font-size') / 1000 + page.px(node, 'letter-spacing');

test('a rolling digit is clipped to its own box, wide enough for the digit and no wider', () => {
  for (const [from, to] of CHANGES) {
    change(from, to, 100);
    const windows = scoreNode('away').querySelectorAll('.sp-window');
    assert.ok(windows.length > 0, from + ' to ' + to);
    for (const pane of windows) {
      assert.strictEqual(page.value(pane, 'overflow'), 'hidden');
      assert.strictEqual(page.value(pane, 'position'), 'absolute');
      assert.strictEqual(page.value(pane.parentNode, 'position'), 'relative');
      const room = pane.parentNode.querySelector('.sp-room');
      assert.strictEqual(page.value(room, 'visibility'), 'hidden');
      const width = textWidth(room) - page.px(pane, 'left') - page.px(pane, 'right');
      const height = page.px(pane, 'height');
      assert.strictEqual(page.px(pane, 'top') * 2 + height, page.px(scoreNode('away'), 'line-height'));
      assert.ok(height >= 0.8 * page.px(pane, 'font-size') && height < page.px(pane, 'font-size'));
      const faces = pane.querySelectorAll('.sp-face');
      assert.strictEqual(faces.length, 2);
      for (const face of faces) {
        assert.strictEqual(page.px(face, 'height'), height);
        assert.strictEqual(page.px(face, 'line-height'), height);
        assert.ok(ink(face) <= width + 0.01);
      }
    }
    page.pass(1000);
  }
});

test('while digits roll, the number stays between the logo and the clock in a wide font', () => {
  for (const [from, to] of CHANGES) {
    change(from, to, 100);
    const node = scoreNode('away');
    const row = node.querySelector('.sp-row');
    const digits = row.querySelectorAll('.sp-digit');
    const own = box(node, teamBox('away'));
    const centre = (own.left + own.right) / 2;
    const w = advance(node);
    const poses = [{ scale: 1, move: 0, first: 0 }];
    const name = page.value(row, 'animation-name');
    if (name) {
      const pose = /scale\(([\d.]+)\)/.exec(page.keyframes[name]);
      const short = Math.min(String(from).length, String(to).length);
      const move = parseFloat(/translateX\((-[\d.]+)%\)/.exec(page.keyframes[name])[1]) / 100 * digits.length * w;
      poses.push({ scale: pose ? parseFloat(pose[1]) : 1, move, first: digits.length - short });
      const middleOfShort = move + (digits.length - short) / 2 * w;
      assert.ok(Math.abs(middleOfShort) < 0.1, from + ' to ' + to + ' starts off centre');
      const size = (n) => (n > 2 ? 70 : 100);
      assert.ok(Math.abs(poses[1].scale - size(short) / size(digits.length)) < 0.001);
    }
    for (const p of poses) {
      const left = centre + p.scale * (p.move + (p.first - digits.length / 2) * w);
      const right = centre + p.scale * (p.move + digits.length / 2 * w - page.px(node, 'letter-spacing'));
      const logo = box(page.find('#sp-away .sp-logo'), teamBox('away'));
      const room = [left - logo.right, middle('#sp-main').left - right];
      assert.ok(Math.min(...room) >= 2, from + ' to ' + to + ' has ' + room.map((n) => n.toFixed(1)));
    }
    page.pass(1000);
  }
});

test('nothing but the score moves, only by transform, once', () => {
  const allowed = ['transform', 'animation-timing-function'];
  change(99, 100, 100);
  const moving = page.find('#pg-sports').all().filter((n) => page.value(n, 'animation-name'));
  assert.strictEqual(moving.length, 4);
  for (const node of moving) {
    let up = node;
    while (up && up !== scoreNode('away')) up = up.parentNode;
    assert.ok(up, 'moves inside the score');
    assert.strictEqual(page.value(node, 'animation-iteration-count'), null);
    const used = Array.from(page.keyframes[page.value(node, 'animation-name')].matchAll(/([\w-]+)\s*:/g), (m) => m[1]);
    assert.ok(used.length > 0 && used.every((p) => allowed.includes(p)), used.join());
  }
  page.pass(1000);
});

test('after a roll, also an interrupted one, the score is exactly one that never moved', () => {
  const state = (node) => [node.className, node.childNodes.map((n) => n.tagName + n.textContent), page.px(node, 'font-size')];
  for (const [from, to] of CHANGES) {
    change(from, to, 1000);
    const rolled = state(scoreNode('away'));
    show({ id: 'other', league: 'nfl', away: side('BUF', to, '/logo') });
    assert.deepStrictEqual(rolled, state(scoreNode('away')), from + ' to ' + to);
    assert.deepStrictEqual(rolled[1], ['#text' + to]);
  }
  change(20, 27, 250);
  awayScores(28, 250);
  assert.ok(scoreNode('away').querySelector('.sp-row'));
  awayScores(30, 1000);
  assert.deepStrictEqual(state(scoreNode('away'))[1], ['#text30']);
});

// ---- basketball

const left = (name) => score(name).left + textWidth(scoreNode(name)) - page.px(scoreNode(name), 'letter-spacing');

test('basketball scores have the three-digit size and place from the start, other leagues only when they need it', () => {
  const size = (league, n) => {
    show({ league, away: side('BUF', n, '/logo'), home: side('CHI', n, '/logo') });
    return page.px(scoreNode('away'), 'font-size');
  };
  for (const league of ['nba', 'wnba']) {
    const ends = [8, 54, 108].map((n) => {
      assert.strictEqual(size(league, n), 70);
      assert.ok(scoreNode('away').textContent.endsWith(String(n)));
      assertMiddleFits(4);
      return [left('away'), left('home')];
    });
    assert.deepStrictEqual(ends[0], ends[2]);
    assert.deepStrictEqual(ends[1], ends[2]);
    const spare = scoreNode('away').querySelectorAll('.sp-room');
    assert.strictEqual(spare.length, 0);
    size(league, 8);
    assert.strictEqual(page.value(scoreNode('away').querySelector('.sp-room'), 'visibility'), 'hidden');
  }
  for (const league of ['nfl', 'mlb', 'nhl', 'mls']) {
    assert.deepStrictEqual([size(league, 8), size(league, 54), size(league, 108)], [100, 100, 70]);
    assert.strictEqual(scoreNode('away').querySelectorAll('.sp-room').length, 0);
  }
  show({ state: 'pre', period: null, clock: null, away: side('BUF', null), home: side('CHI', null) });
  assert.strictEqual(scoreNode('away').textContent, '');
});

test('a rolling basketball score changes nothing in the layout: three places, no shift', () => {
  for (const [from, to, rolling] of [[8, 9, 1], [9, 10, 2], [54, 56, 1], [99, 100, 3], [100, 99, 3], [108, 110, 2]]) {
    show({ league: 'nba', away: side('BUF', from, '/logo') });
    const before = [page.px(scoreNode('away'), 'font-size'), textWidth(scoreNode('away'))];
    change(from, to, 100, 'nba');
    const row = scoreNode('away').querySelector('.sp-row');
    assert.strictEqual(page.value(row, 'animation-name'), null);
    assert.strictEqual(row.querySelectorAll('.sp-window').length, rolling);
    const places = row.querySelectorAll('.sp-digit');
    assert.deepStrictEqual([page.px(scoreNode('away'), 'font-size'), places.length * advance(places[0])].map(Math.round), before.map(Math.round));
    page.pass(1000);
    assert.strictEqual(scoreNode('away').querySelector('.sp-row'), null);
  }
});

// ---- line score

const lineTable = () => page.find('#sp-lines');
const cells = (tr) => tr.children.filter((n) => n.tagName === 'td');
function lineScore(labels, value, totals, over) {
  const fill = (n, v) => Array(n).fill(v);
  show(Object.assign({ state: 'post', period: 'Final', clock: null, away: side('UTAH', 100, '/logo'), home: side('CONN', 108, '/logo'),
    lineScore: { labels, away: fill(labels.length, value), home: fill(labels.length, null),
      totals: totals ? { labels: ['R', 'H', 'E'], away: [18, 24, 10], home: [17, 22, 10] } : null } }, over || {}));
}

test('the line score fits its columns and the space between the teams, the dots and the game markers', () => {
  const innings = (n) => Array.from({ length: n }, (_, i) => String(i + 1));
  for (const [labels, value, totals] of [[innings(2), 4, false], [innings(4), 48, false], [innings(4).concat('OT', '2OT'), 48, false],
    [innings(9), 10, true], [innings(13), 10, true], [innings(20), 10, true], [innings(4).concat(Array(16).fill('9OT')), 24, false]]) {
    lineScore(labels, value, totals);
    const table = lineTable();
    const rows = table.children;
    assert.strictEqual(rows.length, 3);
    const widths = cells(rows[0]).map((td) => parseFloat(td.style.width));
    const width = parseFloat(table.style.width);
    assert.strictEqual(widths.reduce((a, b) => a + b, 0), width);
    assert.ok((STAGE + width) / 2 <= STAGE - page.px(page.find('#sp-marks'), 'right') - page.px(page.find('#sp-marks'), 'width') - 10);
    for (const tr of rows) {
      assert.strictEqual(cells(tr).length, widths.length);
      cells(tr).forEach((td, i) => assert.ok(textWidth(td) <= widths[i], td.textContent + ' ' + textWidth(td) + ' in ' + widths[i]));
    }
    const top = page.px(table, 'top');
    const height = rows.reduce((sum, tr) => sum + page.px(tr, 'line-height'), 0);
    const team = page.px(page.find('#sp-away'), 'top') + page.px(page.find('#sp-away .sp-logo'), 'height') +
      page.px(page.find('#sp-away .sp-under'), 'height') + 12;
    assert.ok(top >= team && top + height <= page.px(page.find('#dots'), 'top') - 10, top + ' to ' + (top + height));
    const line = page.px(page.find('#sp-line'), 'top');
    assert.ok(line >= top && line + page.px(page.find('#sp-line'), 'height') <= top + height);
  }
});

test('the line score and the situation line never show together, and it never moves', () => {
  lineScore(['1', '2', '3', '4'], 7, false);
  assert.strictEqual(page.value(lineTable(), 'display'), 'table');
  assert.deepStrictEqual(lineTable().children.map((tr) => cells(tr)[0].textContent), ['', 'UTAH', 'CONN']);
  assert.strictEqual(page.find('#sp-text').textContent, '');
  for (const node of lineTable().all().concat(lineTable())) assert.strictEqual(page.value(node, 'animation-name'), null);
  lineScore(['1', '2', '3', '4'], 7, false, { state: 'in', situation: { text: '2nd' } });
  assert.strictEqual(page.value(lineTable(), 'display'), 'none');
  assert.strictEqual(lineTable().children.length, 0);
  assert.strictEqual(page.find('#sp-text').textContent, '2nd');
});

test('a stale line score is greyed, totals too; a final does not dim the loser there', () => {
  lineScore(['1', '2'], 7, true);
  const colours = () => lineTable().children.slice(1).map((tr) => [tr, cells(tr)[4]].map((n) => page.value(n, 'color')));
  const fresh = colours();
  assert.deepStrictEqual(fresh[0], fresh[1]);
  lineScore(['1', '2'], 7, true, { staleSince: SERVER_T0 + page.now() });
  assert.deepStrictEqual(colours().join(), Array(4).fill('#8b8e95').join());
});
