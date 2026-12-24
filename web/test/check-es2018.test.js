'use strict';
const test = require('node:test');
const assert = require('node:assert');
const cp = require('node:child_process');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');

const ROOT = path.join(__dirname, '..', '..');
const GATE = path.join(ROOT, 'scripts', 'check-es2018.js');
const { checkScript, checkStyles, checkPage } = require(GATE);

function each(check, cases, count) {
  for (const source of cases) {
    const found = check(source);
    if (count) assert.ok(found.length > 0, 'not caught: ' + source);
    else assert.deepStrictEqual(found, [], source);
  }
}

// ---- scripts

test('syntax newer than ES2018 is caught', () => {
  each(checkScript, [
    'a ||= 1', 'a &&= 1', 'a ??= 1', 'a ?? b', 'a?.b', 'a?.(1)', 'var n = 1_000', 'var n = 10n', 'var r = /[a--b]/v', 'var r = /a/d',
    'class A { b = 1 }', 'class A { static b = 1 }', 'class A { #b() {} }', 'class A { static { x() } }',
    'try { a() } catch { b() }', 'import a from "b"', 'export var a = 1', 'import("a")', 'import.meta.url', 'await a()',
    'var r = /(?i:a)/'
  ], true);
});

test('interfaces newer than Chromium 69 are caught', () => {
  each(checkScript, [
    '[1].toSorted()', '[1].toReversed()', '[1].toSpliced(0, 1)', '[1].with(0, 2)', '[1].at(-1)',
    '[1].findLast(f)', '[1].findLastIndex(f)', '"a".replaceAll("a", "b")', '"a".matchAll(/a/g)',
    'a["replaceAll"]("a", "b")', 'a.union(b)', 'a.isSubsetOf(b)', 'el.replaceChildren()', 'el.requestFullscreen()', 'el.showPopover()',
    'queueMicrotask(f)', 'window.queueMicrotask(f)', 'globalThis.a', 'structuredClone(a)', 'new WeakRef(a)', 'new FinalizationRegistry(f)',
    'new Intl.RelativeTimeFormat("en")', 'new Intl.ListFormat("en")', 'AbortSignal.timeout(5)', 'AbortSignal.any([])',
    'Object.groupBy([], f)', 'Object.fromEntries([])', 'Object.hasOwn(a, "b")', 'window.Object.hasOwn(a, "b")', 'Map.groupBy([], f)',
    'Promise.allSettled([])', 'Promise.any([])', 'Promise.withResolvers()', 'Array.fromAsync(a)', 'crypto.randomUUID()',
    'window.crypto.randomUUID()', 'URL.canParse("a")', 'document.adoptedStyleSheets', 'new CSSStyleSheet()', 'navigator.wakeLock',
    'el.ariaLabel = "x"', 'new RegExp("a", "v")', 'RegExp("a", "gd")'
  ], true);
});

test('what Chromium 69 has is left alone', () => {
  each(checkScript, [
    'var a = { at: 1, flat: 2, with: 3, scheduler: 4 }; a.at = a.flat + a.scheduler', 'var s = "a ?? b ||= 1_000 globalThis"; // a?.b',
    'var r = /(?<=a)(?<b>c)\\p{L}/su', 'new RegExp("a", "gi")', 'var a = Object.assign({ ...b }, Object.entries(c))',
    'async function f() { for await (const a of b) await a; }', 'p.finally(f)', 'el.classList.toggle("a", true)',
    'new AbortController().signal', 'Object.hasOwnProperty.call(a, "b")', 'el.setAttribute("aria-label", "x")', 'constructor.name',
    'at: for (;;) break at', '[1].includes(1)', '"a".padStart(2)',
    '[1].flat()', '[1].flatMap(f)', '"a".trimStart()', '"a".trimEnd()'
  ], false);
});

test('a finding names its line', () => {
  assert.deepStrictEqual(checkScript('var a;\n\na.toSorted();'), [{ line: 3, message: '.toSorted() is newer than Chromium 69' }]);
  assert.strictEqual(checkScript('var a;\na ||= 1;')[0].line, 2);
  assert.match(checkScript('var a;\na ||= 1;')[0].message, /not ES2018.*a \|\|= 1;/);
  assert.deepStrictEqual(checkStyles('a { color: red; }\n/* x\n */ b {\n  inset: 0;\n}'),
    [{ line: 4, message: 'inset is newer than Chromium 69' }]);
});

// ---- styles

test('styles newer than Chromium 69 are caught', () => {
  each(checkStyles, [
    'a { display: flex; gap: 4px; }', 'a { gap: 4px }', 'a { display: flex } a { row-gap: 1px }', 'a { display: grid } a, b { gap: 1px }',
    'a { display: flex; column-gap: 1px }', 'a { inset: 0 }', 'a { INSET: 0 }', 'a { inset-inline-start: 0 }', 'a { aspect-ratio: 1 }',
    'a { backdrop-filter: blur(2px) }', 'a { appearance: none }', 'a { mask-image: url(a.png) }', 'a { margin-inline: 1px }',
    'a { scale: 2 }', 'a { overflow: clip }', 'a { display: inline flex }', 'a { background-clip: text }', 'a { color: revert }',
    'a { width: clamp(1px, 2px, 3px) }', 'a { width: min(1px, 2px) }', 'a { width: calc(1px + max(1px, 2px)) }', 'a { --w: min(1px, 2px) }',
    'a { color: color-mix(in srgb, red, blue) }', 'a { color: oklch(1 0 0) }', 'a { color: rgb(from red r g b) }',
    'a { background: linear-gradient(red 0% 50%, blue 50% 100%) }', 'a { background: linear-gradient(90deg, rgba(0, 0, 0, 1) 0 10px, red) }',
    'a { height: 100dvh }', 'a { width: 50cqw }', 'a { animation: b 1s steps(2, jump-none) }',
    ':is(a, b) { color: red }', ':where(a) { color: red }', 'a:focus-visible { color: red }', 'a:has(b) { color: red }',
    'a:not(b, c) { color: red }', 'a:not(b c) { color: red }', 'li::marker { color: red }', 'a:nth-child(2 of b) { color: red }',
    'a { b { color: red } }', 'a { &:hover { color: red } }', 'a { @media (max-width: 1px) { color: red } }',
    '@layer a { b { color: red } }', '@layer a;', '@container (width > 1px) { a { color: red } }', '@property --a { inherits: false }',
    '@media (width >= 400px) { a { color: red } }', '@media (max-width: 9px) { a { inset: 0 } }',
    '@keyframes a { from { translate: 1px } }', '@supports selector(a) { a { color: red } }'
  ], true);
});

test('styles Chromium 69 knows are left alone', () => {
  each(checkStyles, [
    'a { display: grid; gap: 4px 2px }', 'a { display: grid } @media (max-width: 9px) { a { column-gap: 1px } }',
    'a { columns: 2; column-gap: 1px }', 'a { grid-template-columns: minmax(1px, 1fr) fit-content(2px) }',
    'a { -webkit-mask-image: linear-gradient(transparent, #000 10%, #000 90%, transparent) }', 'a { -webkit-appearance: none }',
    'a { transform: translate(-50%, 0) scale(2) rotate(1turn) }', 'a { width: calc(1rem * (2 + 3)) }', 'a { width: 12vh }',
    'a { background: radial-gradient(circle at 50% 20%, rgba(0, 0, 0, 0.5) 10%, red 20px) }',
    'a { background: linear-gradient(90deg, red calc(10% - 4px), blue) }', 'a { background: conic-gradient(from 0deg at 50% 50%, red, blue) }',
    'a { content: "inset: 0; } b:is(c) {"; color: #1dc0de }', '/* a:is(b) { inset: 0 } */ a { color: red }',
    'a { background: url(data:image/png;base64,min(a) no-repeat }', 'a:not([hidden]):focus-within > b ~ c { margin-inline-start: 1px }',
    '@font-face { font-family: a; src: url(a.woff2); font-display: swap }', '@keyframes a { 0%, 50% { opacity: 1 } to { opacity: 0 } }',
    '@media (max-width: 9px) and (orientation: landscape) { a { overflow: hidden } }', 'a { display: flex !important }',
    'a { box-shadow: 0 0 2px rgb(0, 0, 0), inset 0 0 1px red }', 'a { animation: b 1s steps(2, end) }'
  ], false);
});

// ---- pages

test('scripts, styles and attributes inside a page are read, with the page\'s lines', () => {
  const page = '<html>\n<style>\na { inset: 0 }\n</style>\n<b style="gap: 1px" onclick="a?.b()">x</b>\n<!-- <script>a ||= 1</script> -->\n' +
    '<script src="a.js"></script>\n<script>\nvar a;\na.toSorted();\n</script>\n</html>';
  assert.deepStrictEqual(checkPage(page).map((f) => f.line).sort((a, b) => a - b), [3, 5, 5, 10]);
  assert.deepStrictEqual(checkPage('<style>a { color: red }</style><b style="color: red">x</b><script>var a = 1;</script>'), []);
});

// ---- command

function tree(t, files) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'es2018-'));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  const good = { 'web/a.js': 'var a = 1;', 'web/a.css': 'a { color: red }', 'web/a.html': '<b>x</b>', 'device/loader/index.html': '<b>x</b>' };
  for (const [name, text] of Object.entries(Object.assign(good, files))) {
    if (text === null) continue;
    fs.mkdirSync(path.dirname(path.join(dir, name)), { recursive: true });
    fs.writeFileSync(path.join(dir, name), text);
  }
  fs.mkdirSync(path.join(dir, 'scripts'));
  fs.copyFileSync(GATE, path.join(dir, 'scripts', 'check-es2018.js'));
  return dir;
}
function run(dir, parser) {
  if (parser) fs.symlinkSync(path.join(ROOT, 'scripts', 'node_modules'), path.join(dir, 'scripts', 'node_modules'), 'junction');
  const r = cp.spawnSync(process.execPath, [path.join(dir, 'scripts', 'check-es2018.js')], { encoding: 'utf8' });
  return { status: r.status, out: r.stdout + r.stderr };
}

test('the files for the Car Thing pass', () => {
  const r = run(ROOT);
  assert.strictEqual(r.status, 0, r.out);
  assert.match(r.out, /^ES2018 gate passed \(5 files\)$/m);
});

test('each kind of file fails the command by name and line', (t) => {
  for (const [file, text] of [
    ['web/a.js', '\na ||= 1'], ['web/a.css', '\na { inset: 0 }'], ['web/a.html', '\n<script>a ||= 1</script>'],
    ['device/loader/index.html', '\n<style>a { inset: 0 }</style>']
  ]) {
    const r = run(tree(t, { [file]: text }), true);
    assert.strictEqual(r.status, 1, file);
    assert.match(r.out, new RegExp('^FAIL ' + file + ':2: ', 'm'));
    assert.match(r.out, /^ES2018 gate failed \(1\)$/m);
  }
  assert.strictEqual(run(tree(t, {}), true).status, 0);
});

test('a missing parser or a missing kind of file fails instead of passing', (t) => {
  const bare = run(tree(t, {}));
  assert.strictEqual(bare.status, 1);
  assert.match(bare.out, /acorn is not installed.*npm ci --prefix scripts/);
  assert.doesNotMatch(bare.out, /passed/);
  const none = run(tree(t, { 'web/a.css': null }), true);
  assert.strictEqual(none.status, 1);
  assert.match(none.out, /no \.css file/);
});
