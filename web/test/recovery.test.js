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
  const code = ['reloadPage', 'recover'].map((name) => {
    const m = new RegExp('\\n {2}function ' + name + '\\(\\) \\{\\n[\\s\\S]*?\\n {2}\\}\\n').exec(app);
    assert.ok(m, name + ' not found in web/app.js');
    return m[0];
  }).join('');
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
    code + '\nreturn recover;')(env.ctl, () => env.now, XMLHttpRequest, location, sessionStorage);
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

test('an alive message keeps the page as a state does, and only that', () => {
  const p = page();
  const beat = () => p.ctl.onMessage({ type: 'alive' }, p.now);
  const before = p.ctl.render(p.now);
  p.ctl.takeCommands();
  assert.strictEqual(beat(), true);
  assert.deepStrictEqual(p.ctl.takeCommands(), []);
  assert.deepStrictEqual(p.ctl.render(p.now), before);
  for (let i = 0; i < 12; i++) {
    p.pass(10000);
    beat();
  }
  assert.strictEqual(p.requests.length, 0);
  p.pass(25000);
  assert.strictEqual(p.requests.length, 0);
  p.pass(5000);
  assert.strictEqual(p.reloads, 1);
});

test('an alive message does not bring a lost connection back', () => {
  const p = page();
  p.ctl.onDisconnect(p.now);
  p.now += 15000;
  p.ctl.onMessage({ type: 'alive' }, p.now);
  assert.strictEqual(p.ctl.isConnected(), false);
  assert.strictEqual(p.ctl.recoveryDue(p.now), true);
});

for (const type of ['state', 'alive']) {
  test('a PC that is back on the same connection gets the backlight set again: ' + type, () => {
    const ctl = CTP.createControls({ device: true, now: T0 });
    const send = (kind, now) => ctl.onMessage({ type: kind, serverTime: SERVER_T0 + now - T0 }, now);
    const lights = () => {
      ctl.tick(T0 + 61000);
      return ctl.takeCommands().filter((c) => c.type === 'backlight');
    };
    send('hello', T0);
    lights();
    send(type, T0 + 29999);
    assert.deepStrictEqual(lights(), []);
    send(type, T0 + 60000);
    assert.deepStrictEqual(lights(), [{ type: 'backlight', on: true }]);
    send(type, T0 + 61000);
    assert.deepStrictEqual(lights(), []);
  });
}
