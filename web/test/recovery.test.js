'use strict';
const test = require('node:test');
const assert = require('node:assert');
const fs = require('node:fs');
const path = require('node:path');
const CTP = require('../controls.js');

const T0 = 1000000;
const SERVER_T0 = 1797444437563;

// Runs recover() from web/app.js every 5 s against a service that answers `status` for the page (0 = no answer).
function page() {
  const app = fs.readFileSync(path.join(__dirname, '..', 'app.js'), 'utf8');
  const m = /\n {2}function recover\(\) \{\n[\s\S]*?\n {2}\}\n/.exec(app);
  assert.ok(m, 'recover not found in web/app.js');
  assert.ok(app.includes('if (isDevice) setInterval(recover, 5000);'));

  const env = { now: T0, status: 200, reloads: 0, requests: [], saved: null };
  env.ctl = CTP.createControls({ device: true, now: T0 });
  env.connect = () => env.ctl.onMessage({ type: 'hello', serverTime: SERVER_T0, config: {} }, env.now);
  env.connect();
  class XMLHttpRequest {
    open(method, url) { this.request = method + ' ' + url; }
    send() {
      env.requests.push(this.request);
      this.status = this.request.endsWith(' /health') ? 200 : env.status;
      this.responseText = this.request === 'GET /health' ? 'ok' : '';
      if (this.status) this.onload();
    }
  }
  const location = {
    pathname: '/', search: '?device=1', hash: '#k=' + 'ab'.repeat(32), reload: () => { env.reloads += 1; }
  };
  const sessionStorage = { setItem: (k, v) => { env.saved = [k, JSON.parse(v)]; } };
  const recover = new Function('ctl', 'nowMs', 'XMLHttpRequest', 'location', 'sessionStorage',
    m[0] + '\nreturn recover;')(env.ctl, () => env.now, XMLHttpRequest, location, sessionStorage);
  env.pass = (ms) => {
    for (const end = env.now + ms; env.now < end && !env.reloads;) {
      env.now += 5000;
      recover();
    }
  };
  return env;
}

test('a forgotten Car Thing stays on the offline page', () => {
  const p = page();
  p.status = 403;
  p.ctl.onDisconnect(p.now);
  p.pass(600000);
  assert.strictEqual(p.reloads, 0);
  assert.strictEqual(p.saved, null);
  assert.strictEqual(p.ctl.render(p.now).connected, false);
  assert.ok(p.requests.length > 100);
  assert.deepStrictEqual(Array.from(new Set(p.requests)), ['HEAD /?device=1']);
});

test('a forgotten Car Thing recovers once it is enrolled again', () => {
  const p = page();
  p.status = 403;
  p.ctl.onDisconnect(p.now);
  p.pass(60000);
  assert.strictEqual(p.reloads, 0);
  p.status = 200;
  p.pass(5000);
  assert.strictEqual(p.reloads, 1);
});

test('the page still reloads after a service restart', () => {
  const p = page();
  p.status = 0;
  p.ctl.onDisconnect(p.now);
  p.pass(30000);
  assert.strictEqual(p.reloads, 0);
  p.status = 200;
  p.pass(5000);
  assert.strictEqual(p.reloads, 1);
  assert.deepStrictEqual(p.saved, ['ctp.recovery', p.ctl.recoveryState()]);
});

test('a stalled socket still reloads the page, a reconnected one does not', () => {
  const stalled = page();
  stalled.pass(25000);
  assert.strictEqual(stalled.requests.length, 0);
  stalled.pass(5000);
  assert.strictEqual(stalled.reloads, 1);

  const back = page();
  back.ctl.onDisconnect(back.now);
  back.pass(10000);
  back.connect();
  back.pass(20000);
  assert.strictEqual(back.reloads, 0);
});
