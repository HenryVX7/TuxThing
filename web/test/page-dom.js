'use strict';
const assert = require('node:assert');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const read = (name) => fs.readFileSync(path.join(__dirname, '..', name), 'utf8');
const VOID = new Set(['img', 'link', 'meta', 'br']);
const INHERITED = new Set(['font-size', 'font-weight', 'letter-spacing']);

// ---- elements

class Node {
  constructor(tag) {
    Object.assign(this, { tagName: tag, parentNode: null, childNodes: [], attributes: {}, text: '', offsetHeight: 0,
      complete: false, naturalWidth: 0, listeners: {}, hidden: false });
    this.style = { setProperty() {} };
    const names = () => this.className.split(/\s+/).filter(Boolean);
    this.classList = {
      add: (c) => { if (!names().includes(c)) this.className = names().concat(c).join(' '); },
      remove: (c) => { this.className = names().filter((n) => n !== c).join(' '); },
      toggle: (c, on) => (on ? this.classList.add(c) : this.classList.remove(c)),
      contains: (c) => names().includes(c)
    };
  }
  get id() { return this.attributes.id || ''; }
  get className() { return this.attributes.class || ''; }
  set className(v) { this.attributes.class = v; }
  get children() { return this.childNodes.filter((n) => n.tagName !== '#text'); }
  getAttribute(k) { return k in this.attributes ? this.attributes[k] : null; }
  setAttribute(k, v) { this.attributes[k] = String(v); }
  hasAttribute(k) { return k in this.attributes; }
  removeAttribute(k) { delete this.attributes[k]; }
  addEventListener() {}
  appendChild(n) { n.parentNode = this; this.childNodes.push(n); return n; }
  get textContent() { return this.tagName === '#text' ? this.text : this.childNodes.map((n) => n.textContent).join(''); }
  set textContent(v) {
    this.childNodes = [];
    if (v) this.appendChild(Object.assign(new Node('#text'), { text: String(v) }));
  }
  set innerHTML(html) { this.childNodes = []; parse(html, this); }
  all() { return this.children.reduce((out, n) => out.concat(n, n.all()), []); }
  querySelectorAll(selector) { return this.all().filter((n) => matches(n, selector)); }
  querySelector(selector) { return this.querySelectorAll(selector)[0] || null; }
  getElementsByTagName(tag) { return this.querySelectorAll(tag); }
}

function parse(html, root) {
  let at = root;
  for (const [, comment, close, open, attrs, self, text] of
    html.matchAll(/(<!--[\s\S]*?-->|<!\w[^>]*>)|<\/([\w-]+)>|<([\w-]+)((?:\s+[\w:-]+(?:="[^"]*")?)*)\s*(\/?)>|([^<]+)/g)) {
    if (comment) continue;
    if (close) { assert.strictEqual(at.tagName, close); at = at.parentNode; continue; }
    if (text) { if (text.trim()) at.appendChild(Object.assign(new Node('#text'), { text })); continue; }
    const node = at.appendChild(new Node(open));
    for (const [, k, v] of attrs.matchAll(/([\w:-]+)(?:="([^"]*)")?/g)) node.attributes[k] = v || '';
    if (!self && !VOID.has(open)) at = node;
  }
  return root;
}

// ---- cascade

const PART = /([#.]?[\w-]+|\*)|\[([\w-]+)(?:="?([^"\]]*)"?)?\]|:not\(([^)]*)\)|(::?[\w-]+(?:\([^)]*\))?)/y;

function parts(compound) {
  const out = [];
  PART.lastIndex = 0;
  while (PART.lastIndex < compound.length) {
    const m = PART.exec(compound);
    assert.ok(m, 'selector ' + compound);
    out.push(m);
  }
  return out;
}
function fits(node, compound) {
  return parts(compound).every(([, name, attr, value, not]) => {
    if (name) {
      if (name === '*') return true;
      if (name[0] === '#') return node.id === name.slice(1);
      if (name[0] === '.') return node.classList.contains(name.slice(1));
      return node.tagName === name;
    }
    if (attr) return node.hasAttribute(attr) && (value === undefined || node.getAttribute(attr) === value);
    if (not) return !fits(node, not);
    return false;
  });
}
function matches(node, selector) {
  const steps = selector.trim().replace(/\s*>\s*/g, ' > ').split(/\s+/);
  assert.ok(!/[+~]/.test(selector), 'selector ' + selector);
  const from = (n, i) => {
    if (!n || !fits(n, steps[i])) return false;
    if (i === 0) return true;
    if (steps[i - 1] === '>') return from(n.parentNode, i - 2);
    for (let up = n.parentNode; up; up = up.parentNode) if (from(up, i - 1)) return true;
    return false;
  };
  return from(node, steps.length - 1);
}
function weight(selector) {
  const w = [0, 0, 0];
  for (const compound of selector.trim().split(/[\s>]+/)) {
    for (const [, name, attr, , not] of parts(compound)) {
      if (not) weight(not).forEach((n, i) => { w[i] += n; });
      else if (name && name[0] === '#') w[0]++;
      else if (attr || (name && name[0] === '.')) w[1]++;
      else if (name !== '*') w[2]++;
    }
  }
  return w;
}

function sheet(css) {
  const rules = [];
  const keyframes = {};
  const src = css.replace(/\/\*[\s\S]*?\*\//g, '');
  for (const [, head, body] of src.matchAll(/([^{}]+)\{((?:[^{}]|\{[^{}]*\})*)\}/g)) {
    const name = /@keyframes\s+([\w-]+)/.exec(head);
    if (name) keyframes[name[1]] = body;
    if (head.includes('@')) continue;
    const declarations = body.split(/;(?![^(]*\))/).map((d) => /^\s*([\w-]+)\s*:\s*([\s\S]+?)\s*$/.exec(d)).filter(Boolean);
    for (const selector of head.split(',')) {
      const plain = selector.replace(/\s+/g, ' ').trim();
      if (/^[+~]|\s[+~]/.test(plain)) continue;
      rules.push({ selector: plain, weight: weight(plain), declarations });
    }
  }
  return { rules, keyframes };
}

// ---- page

function openPage() {
  const css = sheet(read('style.css'));
  const document = parse(read('index.html'), new Node('#document'));
  const opened = Date.now();
  let ticks = 0;
  let reloads = 0;
  let timers = [];
  class PageDate extends Date { static now() { return opened + ticks; } }
  const later = (run, ms, every) => { timers.push({ run, at: ticks + (ms || 0), every }); return timers[timers.length - 1]; };
  const window = {
    localStorage: { getItem: () => null, setItem() {} },
    addEventListener() {},
    requestAnimationFrame: (run) => later(run, 16),
    getComputedStyle: () => ({})
  };
  Object.assign(document, {
    body: document.querySelector('body'),
    getElementById: (id) => document.all().find((n) => n.id === id) || null,
    createElement: (tag) => new Node(tag),
    createTextNode: (text) => Object.assign(new Node('#text'), { text }),
    createDocumentFragment: () => new Node('#fragment')
  });
  const context = vm.createContext({
    window, document, Date: PageDate, location: { search: '?device=1', hash: '', protocol: 'http:', host: 'page', pathname: '/', reload: () => { reloads++; } },
    sessionStorage: { getItem: () => null, setItem() {}, removeItem() {} }, performance: { now: () => ticks },
    WebSocket: function () {}, XMLHttpRequest: function () { this.open = this.send = function () {}; }, Image: function () { return new Node('img'); },
    setTimeout: (run, ms) => later(run, ms), clearTimeout: (t) => { timers = timers.filter((x) => x !== t); },
    setInterval: (run, ms) => later(run, ms, ms)
  });
  for (const script of document.querySelectorAll('script')) {
    vm.runInContext(read(script.getAttribute('src').replace('/static/', '')), context);
  }

  function value(node, property) {
    let best = null;
    css.rules.forEach((rule, order) => {
      const d = rule.declarations.filter((x) => x[1] === property).pop();
      if (!d || !matches(node, rule.selector)) return;
      const important = /!important/.test(d[2]) ? 1 : 0;
      const rank = [important].concat(rule.weight, order);
      const diff = best ? rank.map((n, i) => n - best.rank[i]).find((n) => n !== 0) : 1;
      if (diff > 0) best = { rank, value: d[2] };
    });
    if (best) return best.value;
    return INHERITED.has(property) && node.parentNode ? value(node.parentNode, property) : null;
  }
  return {
    controls: window.CTP.app.controls,
    receive: window.CTP.app.receive,
    find: (selector) => {
      const found = document.querySelectorAll(selector);
      assert.strictEqual(found.length, 1, selector);
      return found[0];
    },
    value,
    px: (node, property) => parseFloat(value(node, property) || 0),
    keyframes: css.keyframes,
    now: () => ticks,
    reloads: () => reloads,
    clock: () => opened + ticks,
    pass(ms) {
      const end = ticks + ms;
      for (;;) {
        const next = timers.filter((t) => t.at <= end).sort((a, b) => a.at - b.at)[0];
        if (!next) break;
        ticks = Math.max(ticks, next.at);
        if (next.every) next.at += next.every;
        else timers = timers.filter((t) => t !== next);
        next.run();
      }
      ticks = end;
    }
  };
}

module.exports = { openPage };
