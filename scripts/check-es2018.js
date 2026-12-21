'use strict';
const fs = require('fs');
const path = require('path');
const cp = require('child_process');

const root = path.resolve(__dirname, '..');
const targets = [];
for (const f of fs.readdirSync(path.join(root, 'web'))) {
  if (f.endsWith('.js')) targets.push({ file: path.join(root, 'web', f), kind: 'js' });
}
targets.push({ file: path.join(root, 'device', 'loader', 'index.html'), kind: 'html' });

function strip(src) {
  return src.replace(/\/\*[\s\S]*?\*\//g, '').replace(/\/\/.*$/gm, '')
    .replace(/'(?:\\.|[^'\\\n])*'|"(?:\\.|[^"\\\n])*"|`(?:\\.|[^`\\])*`/g, '""');
}

const rules = [
  [/\?\.(?!\d)/, 'optional chaining ?.'],
  [/\?\?/, 'nullish ??'],
  [/#[A-Za-z_]\w*/, 'private #field'],
  [/\bglobalThis\b/, 'globalThis'],
  [/\bimport\s*[\s({*]|\bexport\s+/, 'ES module syntax'],
  [/\.(?:at|findLast|flatMap|flat|replaceAll|matchAll|trimStart|trimEnd)\(/, 'builtin newer than Chromium 69'],
  [/Object\.(?:fromEntries|hasOwn)\b|\bPromise\.(?:allSettled|any)\b|\bstructuredClone\b/, 'builtin newer than Chromium 69'],
  [/catch\s*\{/, 'optional catch binding'],
];

let bad = 0;
for (const { file, kind } of targets) {
  const rel = path.relative(root, file);
  let src = fs.readFileSync(file, 'utf8');
  if (kind === 'html') {
    src = (src.match(/<script(?![^>]*\bsrc=)[^>]*>([\s\S]*?)<\/script>/g) || [])
      .map((s) => s.replace(/^<script[^>]*>|<\/script>$/g, '')).join('\n');
  }
  const code = strip(src);
  for (const [re, name] of rules) {
    const m = code.match(re);
    if (m) { bad++; console.log(`FAIL ${rel}: ${name}: ${JSON.stringify(m[0])}`); }
  }
  for (const body of code.match(/\bclass\b[^{]*\{[\s\S]*?\n\}/g) || []) {
    if (/^\s*(static\s+)?[A-Za-z_$#][\w$]*\s*(=|;)/m.test(body)) { bad++; console.log(`FAIL ${rel}: class field`); }
  }
  if (kind === 'js') {
    try { cp.execFileSync(process.execPath, ['--check', file], { stdio: 'pipe' }); }
    catch (e) { bad++; console.log(`FAIL ${rel}: node --check`); }
  } else {
    try { new Function(src); } catch (e) { bad++; console.log(`FAIL ${rel}: inline script does not parse (${e.message})`); }
  }
}
console.log(bad ? `ES2018 gate failed (${bad})` : `ES2018 gate passed (${targets.length} files)`);
process.exit(bad ? 1 : 0);
