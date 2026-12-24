'use strict';
const fs = require('fs');
const path = require('path');

const root = path.resolve(__dirname, '..');

function loadParser() {
  try {
    return require('./node_modules/acorn');
  } catch (e) {
    if (e.code !== 'MODULE_NOT_FOUND') throw e;
    console.error('FAIL acorn is not installed, nothing was checked. Run: npm ci --prefix scripts');
    return process.exit(1);
  }
}
const acorn = loadParser();

const words = (text) => new Set(text.trim().split(/\s+/));

// ---- script rules

const GLOBALS = words(`
  globalThis queueMicrotask structuredClone reportError scheduler trustedTypes cookieStore navigation
  WeakRef FinalizationRegistry AggregateError Iterator Temporal Float16Array DisposableStack AsyncDisposableStack
  SuppressedError CompressionStream DecompressionStream TextDecoderStream TextEncoderStream ClipboardItem URLPattern
  Highlight ViewTransition CloseWatcher ElementInternals ImageDecoder VideoDecoder VideoEncoder VideoFrame
  AudioDecoder AudioEncoder WebTransport ToggleEvent SubmitEvent FormDataEvent
`);
const METHODS = words(`
  at findLast findLastIndex toSorted toReversed toSpliced with replaceAll matchAll
  isWellFormed toWellFormed getOrInsert getOrInsertComputed transferToFixedLength
  union intersection difference symmetricDifference isSubsetOf isSupersetOf isDisjointFrom
  replaceChildren moveBefore getAnimations checkVisibility getHTML setHTML setHTMLUnsafe requestFullscreen
  requestSubmit requestClose showPicker showPopover hidePopover togglePopover attachInternals
  throwIfAborted replaceSync commitStyles formatRange formatRangeToParts roundRect createConicGradient
`);
const STATICS = {
  Object: words('fromEntries hasOwn groupBy'),
  Map: words('groupBy'),
  Array: words('fromAsync'),
  Promise: words('allSettled any try withResolvers'),
  Intl: words('RelativeTimeFormat ListFormat Locale DisplayNames Segmenter DurationFormat supportedValuesOf'),
  Symbol: words('matchAll dispose asyncDispose'),
  RegExp: words('escape'),
  Atomics: words('waitAsync'),
  AbortSignal: words('abort any timeout'),
  URL: words('canParse parse'),
  Response: words('json'),
  CSS: words('registerProperty highlights'),
  crypto: words('randomUUID'),
  document: words('adoptedStyleSheets startViewTransition timeline fullscreenElement exitFullscreen'),
  navigator: words('wakeLock mediaSession userActivation userAgentData share canShare')
};
const WINDOWS = words('window self');

function propertyName(node) {
  if (!node.computed) return node.property.name;
  return typeof node.property.value === 'string' ? node.property.value : null;
}
function globalName(node) {
  if (node.type === 'Identifier') return node.name;
  if (node.type !== 'MemberExpression' || !WINDOWS.has(node.object.name)) return null;
  return propertyName(node);
}
function isReference(parent, key) {
  if (!parent) return true;
  if (parent.type === 'MemberExpression') return key !== 'property' || parent.computed;
  if (parent.type === 'Property' || parent.type === 'MethodDefinition') return key !== 'key' || parent.computed;
  return !/^(Labeled|Break|Continue)Statement$/.test(parent.type);
}
function missingApis(node, parent, key) {
  const out = [];
  if (node.type === 'Identifier' && isReference(parent, key) && GLOBALS.has(node.name)) out.push(node.name);
  if (node.type === 'MemberExpression') {
    const name = propertyName(node);
    const owner = globalName(node.object);
    if (WINDOWS.has(owner) && GLOBALS.has(name)) out.push(name);
    if (Object.prototype.hasOwnProperty.call(STATICS, owner) && STATICS[owner].has(name)) out.push(owner + '.' + name);
    if (/^aria[A-Z]/.test(name)) out.push('.' + name);
  }
  if (node.type === 'CallExpression' && node.callee.type === 'MemberExpression' && METHODS.has(propertyName(node.callee))) {
    out.push('.' + propertyName(node.callee) + '()');
  }
  if (/^(New|Call)Expression$/.test(node.type) && globalName(node.callee) === 'RegExp' &&
      node.arguments[1] && /[dv]/.test(node.arguments[1].value)) {
    out.push('RegExp flag "' + node.arguments[1].value + '"');
  }
  if (node.type === 'NewExpression' && globalName(node.callee) === 'CSSStyleSheet') out.push('new CSSStyleSheet()');
  return out;
}

function checkScript(source) {
  let tree;
  try {
    tree = acorn.parse(source, { ecmaVersion: 2018, sourceType: 'script', locations: true });
  } catch (e) {
    if (!e.loc) throw e;
    const text = source.split('\n')[e.loc.line - 1].trim().slice(0, 100);
    return [{ line: e.loc.line, message: `not ES2018: ${e.message}: ${text}` }];
  }
  const found = [];
  (function visit(node, parent, key) {
    for (const name of missingApis(node, parent, key)) {
      found.push({ line: node.loc.end.line, message: `${name} is newer than Chromium 69` });
    }
    for (const k of Object.keys(node)) {
      for (const child of [].concat(node[k])) if (child && typeof child.type === 'string') visit(child, node, k);
    }
  })(tree, null, null);
  return found;
}

// ---- style rules

const PROPERTY = new RegExp('^(?:' + [
  'inset(?:-.+)?', 'aspect-ratio', 'backdrop-filter', 'appearance', 'accent-color', 'color-scheme',
  'translate', 'rotate', 'scale', 'offset-(?:anchor|position)', 'object-view-box',
  'mask(?:-(?!type).+)?', 'box-decoration-break', 'print-color-adjust', 'forced-color-adjust',
  '(?:margin|padding)-(?:block|inline)', 'margin-trim',
  'border-(?:block|inline)(?:-(?:color|style|width))?', 'border-(?:start|end)-(?:start|end)-radius', 'corner-.+',
  'content-visibility', 'contain-intrinsic-.+', 'container(?:-.+)?', 'overflow-(?:block|inline|clip-margin)',
  'overscroll-behavior-(?:block|inline)', 'overlay', 'counter-set', 'line-clamp', 'field-sizing', 'interactivity',
  'interpolate-size', 'image-orientation', 'initial-letter', 'hyphenate-.+', 'math-.+', 'ruby-.+',
  'text-(?:wrap|box|decoration-thickness|underline-offset|emphasis|autospace|spacing-trim|justify)(?:-.+)?',
  'white-space-collapse', 'font-(?:optical-sizing|palette|size-adjust|synthesis.*|language-override)',
  'font-variant-(?:alternates|emoji|position)', '(?:ascent|descent|line-gap)-override', 'size-adjust',
  'scrollbar-(?:color|gutter|width)', 'scroll-(?:snap-stop|timeline.*|marker-group|initial-target)',
  'animation-(?:composition|range.*|timeline|trigger)', 'transition-behavior', 'view-(?:transition|timeline).*',
  'timeline-.+', 'anchor-(?:name|scope)', 'position-(?:anchor|area|try.*|visibility)'
].join('|') + ')$');
const FUNCTION = new RegExp('(?:^|[^\\w-])(' + [
  'min', 'max', 'clamp', 'round', 'mod', 'rem', 'abs', 'sign', 'sin', 'cos', 'tan', 'asin', 'acos', 'atan', 'atan2',
  'pow', 'sqrt', 'hypot', 'log', 'exp', 'calc-size', 'color', 'color-mix', 'contrast-color', 'light-dark',
  'hwb', 'lab', 'lch', 'oklab', 'oklch', 'image-set', 'linear', 'path', 'xywh', 'ray', 'shape', 'anchor', 'anchor-size', 'if'
].join('|') + ')\\(');
const UNIT = /(?:^|[^\w#.-])[-+]?(?:\d*\.)?\d+((?:[sld]v(?:h|w|i|b|min|max))|cq(?:w|h|i|b|min|max)|v[ib]|r?lh|r?cap|r?ic|rex|rch)(?![\w-])/;
const VALUES = [
  [/^overflow(?:-[xy])?$/, /\bclip\b/],
  [/^(?:-webkit-)?display$/, /^[\w-]+\s+[\w-]/],
  [/^background(?:-clip)?$/, /(?:^|\s)text\b/],
  [/^white-space$/, /\bbreak-spaces\b/],
  [/^(?:overflow-wrap|word-wrap)$/, /\banywhere\b/],
  [/^contain$/, /\binline-size\b/],
  [/^grid-template/, /\bsubgrid\b/],
  [/^(?:align|justify|place)-/, /\b(?:safe|unsafe|anchor-center|last baseline)\b/],
  [/^(?:animation|transition)(?:-timing-function)?$/, /\bjump-(?:start|end|both|none)\b/],
  [/./, /^revert(?:-layer|-rule)?$/],
  [/./, /\b(?:rgb|hsl)a?\(\s*from\b/]
];
const SELECTORS = [
  /:(?:is|where|has|dir|state)\(/,
  /:(?:focus-visible|fullscreen|autofill|modal|open|popover-open|picture-in-picture|user-valid|user-invalid)(?![\w-])/,
  /::(?:marker|part|file-selector-button|highlight|details-content|target-text|spelling-error|grammar-error|view-transition|scroll-)/,
  /:not\([^()]*(?:,|[^\s(][\s>+~]+[^\s)])/,
  /:nth-(?:last-)?child\([^()]*\bof\b/,
  /&/
];
const AT_RULE = /^@(?:layer|container|property|scope|starting-style|counter-style|view-transition|position-try|function|font-palette-values|font-feature-values)(?![\w-])/;
const GRADIENT_ANCHOR = /^\s*(?:circle|ellipse|closest|farthest|from|to|at|[-\d.])|\sat\s/;
const DOUBLE_STOP = /(?:\s-?[\d.]+(?:%|[a-z]+)?){2}\s*$/;

const spaces = (text) => text.replace(/[^\n]/g, ' ');

function hasDoubleStop(value) {
  const flat = value.replace(/(?:rgba?|hsla?|var)\([^()]*\)/g, 'x');
  return (flat.match(/gradient\([^()]*\)/g) || []).some((g) => g.slice(9, -1).split(',')
    .some((stop) => !GRADIENT_ANCHOR.test(stop) && DOUBLE_STOP.test(stop)));
}

function parseStyles(source) {
  const text = source.replace(/\/\*[\s\S]*?\*\//g, spaces)
    .replace(/"(?:\\[\s\S]|[^"\\\n])*"|'(?:\\[\s\S]|[^'\\\n])*'/g, (s) => '"' + spaces(s.slice(2)) + '"')
    .replace(/(\burl\()([^)]*)\)/gi, (all, head, body) => head + spaces(body) + ')');
  const blocks = [];
  const open = [];
  let from = 0;
  const take = (to) => {
    const raw = text.slice(from, to);
    const start = from + raw.search(/\S|$/);
    from = to + 1;
    return { text: raw.trim(), line: text.slice(0, start).split('\n').length };
  };
  const add = (item) => {
    if (!item.text) return;
    const at = item.text.indexOf(':');
    const block = open[open.length - 1];
    if (item.text[0] === '@' || !block || at < 0) blocks.push(Object.assign(item, { parent: block, declarations: [] }));
    else block.declarations.push({ line: item.line, name: item.text.slice(0, at).trim().toLowerCase(), value: item.text.slice(at + 1).trim() });
  };
  for (let i = 0; i < text.length; i++) {
    if (text[i] === '{') {
      const block = Object.assign(take(i), { parent: open[open.length - 1], declarations: [] });
      blocks.push(block);
      open.push(block);
    } else if (text[i] === ';') {
      add(take(i));
    } else if (text[i] === '}') {
      add(take(i));
      open.pop();
    }
  }
  return blocks;
}

const selectorsOf = (block) => block.text.split(',').map((s) => s.replace(/\s+/g, ' ').trim());

function selectorsWith(blocks, name, value) {
  const out = new Set();
  for (const block of blocks) {
    if (block.declarations.some((d) => name.test(d.name) && value.test(d.value))) selectorsOf(block).forEach((s) => out.add(s));
  }
  return out;
}

function checkDeclaration(d) {
  const out = [];
  if (d.name.startsWith('--')) return checkValue(d.value);
  if (PROPERTY.test(d.name)) out.push(d.name);
  for (const [name, value] of VALUES) if (name.test(d.name) && value.test(d.value)) out.push(`${d.name}: ${d.value}`);
  return out.concat(checkValue(d.value));
}
function checkValue(value) {
  const out = [];
  const fn = FUNCTION.exec(value);
  const unit = UNIT.exec(value);
  if (fn) out.push(fn[1] + '()');
  if (unit) out.push('unit ' + unit[1]);
  if (hasDoubleStop(value)) out.push('gradient stop with two positions');
  return out;
}
function checkPrelude(block) {
  const out = [];
  for (let up = block.parent; up; up = up.parent) {
    if (up.text[0] !== '@') { out.push('nested rule'); break; }
  }
  if (block.text[0] !== '@') {
    if (block.parent && /^@(?:-webkit-)?keyframes/.test(block.parent.text)) return out;
    for (const re of SELECTORS) {
      const m = re.exec(block.text);
      if (m) out.push('selector ' + m[0]);
    }
    return out;
  }
  const rule = AT_RULE.exec(block.text);
  if (rule) out.push(rule[0]);
  if (/^@media/.test(block.text) && /[<>=]|\bor\b|\bnot\s*\(/.test(block.text)) out.push('media query ' + block.text.slice(7));
  if (/^@import.*\b(?:layer|supports)\b/.test(block.text)) out.push('@import with a layer or condition');
  if (/^@supports.*\b(?:selector|font-tech|font-format)\(/.test(block.text)) out.push(block.text);
  return out;
}

function checkStyles(source) {
  const found = [];
  const blocks = parseStyles(source);
  const grids = selectorsWith(blocks, /^display$/, /^(?:inline-)?grid\b/);
  const columns = selectorsWith(blocks, /^column(?:s|-count|-width)$/, /./);
  for (const block of blocks) {
    const report = (line, name) => found.push({ line, message: `${name} is newer than Chromium 69` });
    checkPrelude(block).forEach((name) => report(block.line, name));
    for (const d of block.declarations) {
      checkDeclaration(d).forEach((name) => report(d.line, name));
      if (!/^(?:grid-)?(?:row-|column-)?gap$/.test(d.name)) continue;
      const works = (s) => grids.has(s) || (d.name === 'column-gap' && columns.has(s));
      if (!selectorsOf(block).every(works)) {
        found.push({ line: d.line, message: `${d.name} works only in a grid in Chromium 69, and no rule for "${block.text}" sets display: grid` });
      }
    }
  }
  return found;
}

// ---- pages

function checkPage(html) {
  const source = html.replace(/<!--[\s\S]*?-->/g, spaces);
  const found = [];
  const collect = (re, check) => {
    for (const m of source.matchAll(re)) {
      const line = source.slice(0, m.index + m[1].length).split('\n').length;
      check(m[2]).forEach((f) => found.push({ line: line + f.line - 1, message: f.message }));
    }
  };
  collect(/(<script(?![^>]*\ssrc=)[^>]*>)([\s\S]*?)<\/script>/gi, checkScript);
  collect(/(<style[^>]*>)([\s\S]*?)<\/style>/gi, checkStyles);
  const tags = /(<[a-z][^<>]*?\sstyle=")([^"]*)"/gi;
  collect(tags, (style) => checkStyles(`[style]{${style}}`));
  collect(/(<[a-z][^<>]*?\son[a-z]+=")([^"]*)"/gi, checkScript);
  return found;
}

const CHECKS = { '.js': checkScript, '.css': checkStyles, '.html': checkPage };

function main() {
  const files = fs.readdirSync(path.join(root, 'web')).filter((f) => CHECKS[path.extname(f)]).sort().map((f) => 'web/' + f);
  for (const type of Object.keys(CHECKS)) {
    if (!files.some((f) => path.extname(f) === type)) {
      console.log(`FAIL no ${type} file in web/`);
      return 1;
    }
  }
  files.push('device/loader/index.html');
  let bad = 0;
  for (const file of files) {
    for (const { line, message } of CHECKS[path.extname(file)](fs.readFileSync(path.join(root, file), 'utf8'))) {
      bad++;
      console.log(`FAIL ${file}:${line}: ${message}`);
    }
  }
  console.log(bad ? `ES2018 gate failed (${bad})` : `ES2018 gate passed (${files.length} files)`);
  return bad ? 1 : 0;
}

if (require.main === module) process.exitCode = main();

module.exports = { checkScript, checkStyles, checkPage };
