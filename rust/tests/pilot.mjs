import { test } from "node:test";
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { chmod, copyFile, mkdir, mkdtemp, readFile, rename, rm, stat, utimes, writeFile } from "node:fs/promises";
import { createConnection, createServer } from "node:net";
import { get as httpGet, request as httpRequest } from "node:http";
import { randomBytes } from "node:crypto";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";

const BINARY = process.env.TUXTHING_BINARY ?? resolve(import.meta.dirname, "..", "target", "debug", "tuxthing");
const LISTENING = /Listening on http:\/\/127\.0\.0\.1:(\d+)/;
const WAIT_FACTOR = Number(process.env.TUXTHING_TEST_WAIT_FACTOR || 1);
const patient = (ms) => ms * WAIT_FACTOR;
const STARTUP_MS = patient(15_000);
const WAIT_MS = 5_000;

const running = new Set();
process.on("exit", () => {
  for (const child of running) child.kill("SIGKILL");
});

async function startService(t, { config, macros, args = ["--demo"], env: extra = {}, prepare, path, binary } = {}) {
  const home = await mkdtemp(join(tmpdir(), "tuxthing-pilot-"));
  const runtime = await mkdtemp(join(tmpdir(), "tuxthing-run-"));
  const configFile = join(home, "config", "tuxthing", "config.toml");
  if (config !== undefined) {
    await mkdir(join(home, "config", "tuxthing"), { recursive: true, mode: 0o700 });
    await writeFile(configFile, config);
  }
  const macrosFile = join(home, "config", "tuxthing", "macros.toml");
  if (macros !== undefined) {
    await mkdir(join(home, "config", "tuxthing"), { recursive: true, mode: 0o700 });
    await writeFile(macrosFile, macros);
  }
  if (prepare !== undefined) await prepare(home);
  const executable = binary === undefined ? BINARY : await binary(home);
  const env = {
    PATH: [...(path === undefined ? [] : [path(home)]), process.env.PATH ?? "/usr/bin:/bin"].join(":"),
    HOME: home,
    TUXTHING_CONFIG_DIR: join(home, "config", "tuxthing"),
    XDG_RUNTIME_DIR: runtime,
    XDG_CONFIG_HOME: join(home, "config"),
    XDG_DATA_HOME: join(home, "data"),
    XDG_DATA_DIRS: join(home, "share"),
    XDG_STATE_HOME: join(home, "state"),
    XDG_CACHE_HOME: join(home, "cache"),
    NO_PROXY: "*",
    ...extra,
  };
  const child = spawn(executable, [...args, "--port", "0"], {
    env,
    stdio: ["ignore", "pipe", "pipe"],
  });
  running.add(child);
  const exited = new Promise((done) => {
    child.once("exit", done);
    child.once("error", done);
  });
  exited.then(() => running.delete(child));
  t.after(async () => {
    if (child.pid !== undefined && child.exitCode === null && child.signalCode === null) {
      child.kill("SIGTERM");
      const timer = setTimeout(() => child.kill("SIGKILL"), 3_000);
      await exited;
      clearTimeout(timer);
    }
    await rm(home, { recursive: true, force: true });
    await rm(runtime, { recursive: true, force: true });
  });

  let stdout = "";
  let stderr = "";
  child.stderr.setEncoding("utf8").on("data", (chunk) => {
    stderr += chunk;
  });
  const port = await new Promise((done, fail) => {
    const timer = setTimeout(() => {
      child.kill("SIGKILL");
      fail(new Error(`no listening line within ${STARTUP_MS} ms\nstdout:\n${stdout}\nstderr:\n${stderr}`));
    }, STARTUP_MS);
    child.once("error", (error) => {
      clearTimeout(timer);
      fail(error);
    });
    child.once("exit", (code, signal) => {
      clearTimeout(timer);
      fail(new Error(`service exited early (${code ?? signal})\nstdout:\n${stdout}\nstderr:\n${stderr}`));
    });
    child.stdout.setEncoding("utf8").on("data", (chunk) => {
      stdout += chunk;
      const match = LISTENING.exec(stdout);
      if (match) {
        clearTimeout(timer);
        done(Number(match[1]));
      }
    });
  });
  assert.ok(port > 0 && port < 65536, `bad port ${port}`);
  return {
    port,
    base: `http://127.0.0.1:${port}`,
    configFile,
    macrosFile,
    home,
    socket: join(runtime, "tuxthing", "admin.sock"),
    logs: () => ({ stdout, stderr }),
    env,
    exited,
    kill: (signal) => child.kill(signal),
  };
}

class Client {
  constructor(socket) {
    this.socket = socket;
    this.inbox = [];
    this.waiters = [];
    this.closed = false;
    socket.addEventListener("message", (event) => {
      const message = JSON.parse(event.data);
      this.inbox.push(message);
      this.flush();
    });
    socket.addEventListener("close", () => {
      this.closed = true;
      this.flush();
    });
  }

  static async open(t, service, headers) {
    const options = headers ? { headers } : undefined;
    const socket = new WebSocket(`ws://127.0.0.1:${service.port}/ws`, options);
    const client = new Client(socket);
    t.after(() => socket.close());
    await new Promise((done, fail) => {
      socket.addEventListener("open", done, { once: true });
      socket.addEventListener("error", () => fail(new Error("websocket failed to open")), { once: true });
    });
    return client;
  }

  send(message) {
    this.socket.send(typeof message === "string" ? message : JSON.stringify(message));
  }

  flush() {
    for (const waiter of [...this.waiters]) {
      const index = this.inbox.findIndex(waiter.match);
      if (index >= 0) {
        const [message] = this.inbox.splice(index, 1);
        this.inbox.splice(0, index);
        waiter.settle(message);
      } else if (this.closed) {
        waiter.reject(new Error(`socket closed while waiting for ${waiter.label}`));
      }
    }
  }

  next(match, label = "message", ms = WAIT_MS) {
    return new Promise((done, fail) => {
      const waiter = {
        match,
        label,
        settle: (message) => {
          clearTimeout(timer);
          this.waiters.splice(this.waiters.indexOf(waiter), 1);
          done(message);
        },
        reject: (error) => {
          clearTimeout(timer);
          this.waiters.splice(this.waiters.indexOf(waiter), 1);
          fail(error);
        },
      };
      const timer = setTimeout(() => {
        const seen = this.inbox.map((m) => m.type).join(", ");
        waiter.reject(new Error(`timed out waiting for ${label}; unread: [${seen}]`));
      }, patient(ms));
      this.waiters.push(waiter);
      this.flush();
    });
  }

  state(match = () => true, label = "state") {
    return this.next((m) => m.type === "state" && match(m), label);
  }

  async fresh(match, label) {
    this.inbox.length = 0;
    this.send({ type: "hello", device: false });
    return this.state(match, label);
  }
}

async function connect(t, service) {
  const client = await Client.open(t, service);
  const first = await client.next(() => true, "first message");
  assert.equal(first.type, "hello");
  const state = await client.state();
  return { client, hello: first, state };
}

function positionNow(player, at) {
  const elapsed = player.status === "Playing" ? Math.max(0, at - player.positionAt) * player.rate : 0;
  return player.positionMs + elapsed;
}

async function getJson(url) {
  const response = await fetch(url, { redirect: "manual" });
  assert.equal(response.status, 200, `${url} -> ${response.status}`);
  assert.match(response.headers.get("content-type") ?? "", /application\/json/);
  return response.json();
}

test("first messages are hello then a full state", async (t) => {
  const service = await startService(t);
  const { hello, state } = await connect(t, service);

  assert.equal(typeof hello.serverTime, "number");
  assert.ok(Math.abs(hello.serverTime - Date.now()) < 60_000);
  assert.equal(typeof hello.tzOffsetMinutes, "number");
  assert.match(hello.build, /^[0-9a-f]{16}$/);
  assert.equal((await connect(t, await startService(t))).hello.build, hello.build);
  assert.equal(typeof hello.config, "object");
  assert.notEqual(hello.config, null);

  assert.equal(typeof state.serverTime, "number");
  assert.equal(typeof state.tzOffsetMinutes, "number");
  assert.equal(state.volumeAck, 0);
  assert.equal(typeof state.volume.level, "number");
  assert.ok(state.volume.level >= 0 && state.volume.level <= 100);
  assert.equal(typeof state.volume.muted, "boolean");
  assert.equal(typeof state.mic.present, "boolean");
  assert.equal(typeof state.mic.muted, "boolean");
  assert.equal(typeof state.mic.name, "string");
  assert.deepEqual(state.players, [{ id: "demo", name: "TuxThing Demo" }]);
  assert.equal(state.pinned, null);

  const player = state.player;
  assert.equal(player.id, "demo");
  assert.equal(player.name, "TuxThing Demo");
  assert.equal(player.status, "Playing");
  assert.equal(player.artist, "TuxThing");
  assert.equal(player.album, "Demo");
  assert.ok(player.title.length > 0);
  assert.equal(player.lengthMs, 180_000);
  assert.equal(player.rate, 1);
  assert.equal(player.canSeek, true);
  assert.equal(player.canGoNext, true);
  assert.equal(player.canGoPrevious, true);
  assert.equal(player.canPlayPause, true);
  assert.ok(player.positionMs >= 0 && player.positionMs <= 180_000);
  assert.equal(typeof player.positionAt, "number");

  const second = await connect(t, service);
  const again = await second.client.fresh(() => true, "state after client hello");
  assert.equal(again.player.id, "demo");
  assert.equal(again.volumeAck, 0);
});

test("play, pause, skip and seek drive the demo player", async (t) => {
  const service = await startService(t);
  const { client, state } = await connect(t, service);
  const firstTitle = state.player.title;

  client.send({ type: "play_pause" });
  const paused = await client.state((s) => s.player?.status === "Paused", "paused state");
  const pausedAt = positionNow(paused.player, paused.serverTime);
  await new Promise((done) => setTimeout(done, 400));
  const still = await client.fresh((s) => s.player?.status === "Paused", "still paused");
  assert.ok(Math.abs(positionNow(still.player, still.serverTime) - pausedAt) < 50, "position moved while paused");

  client.send({ type: "seek_to", position_ms: 90_000 });
  const sought = await client.state(
    (s) => Math.abs(positionNow(s.player, s.serverTime) - 90_000) < 50,
    "seeked state",
  );
  assert.equal(sought.player.status, "Paused");

  client.send({ type: "play_pause" });
  const playing = await client.state((s) => s.player?.status === "Playing", "playing state");
  const position = positionNow(playing.player, playing.serverTime);
  assert.ok(position >= 90_000 && position < 95_000, `position ${position} after resume`);

  client.send({ type: "seek_to", position_ms: 30_000 });
  const back = await client.state((s) => {
    const p = positionNow(s.player, s.serverTime);
    return p >= 30_000 && p < 35_000;
  }, "seek backwards");
  assert.equal(back.player.title, firstTitle);

  client.send({ type: "next" });
  const next = await client.state((s) => s.player?.title !== firstTitle, "next track");
  assert.ok(positionNow(next.player, next.serverTime) < 5_000);

  client.send({ type: "previous" });
  const previous = await client.state((s) => s.player?.title === firstTitle, "previous track");
  assert.ok(positionNow(previous.player, previous.serverTime) < 5_000);

  client.send({ type: "cycle_player" });
  const cycled = await client.fresh(() => true, "state after cycle");
  assert.equal(cycled.pinned, null);
  assert.equal(cycled.player.id, "demo");
});

test("a song that plays on sends no state, only a sign of life", async (t) => {
  const service = await startService(t);
  const { client, state } = await connect(t, service);
  const sign = await client.next((m) => m.type === "alive", "ten seconds without a state", 20_000);
  assert.ok(Math.abs(sign.serverTime - Date.now()) < 60_000, JSON.stringify(sign));
  assert.equal(sign.tzOffsetMinutes, state.tzOffsetMinutes);
  const later = await client.fresh(() => true, "state on request");
  assert.equal(later.player.positionAt, state.player.positionAt);
  const drift = positionNow(later.player, Date.now()) - positionNow(state.player, Date.now());
  assert.ok(Math.abs(drift) < 200, `${drift} ms off`);
});

test("volume acknowledgements are per connection", async (t) => {
  const service = await startService(t);
  const a = await connect(t, service);
  const b = await connect(t, service);

  a.client.send({ type: "volume_step", id: 1, steps: -50 });
  const low = await a.client.state((s) => s.volumeAck === 1, "ack 1 on A");
  const seenByB = await b.client.fresh(() => true, "B state after A step");
  assert.equal(seenByB.volumeAck, 0);
  assert.equal(seenByB.volume.level, low.volume.level);

  a.client.send({ type: "volume_step", id: 2, steps: 1 });
  const up = await a.client.state((s) => s.volumeAck === 2, "ack 2 on A");
  assert.ok(up.volume.level > low.volume.level, `${up.volume.level} <= ${low.volume.level}`);
  assert.equal(up.volume.muted, false);

  b.client.send({ type: "volume_step", id: 7, steps: 1 });
  const bAck = await b.client.state((s) => s.volumeAck === 7, "ack 7 on B");
  assert.ok(bAck.volume.level > up.volume.level);
  const aAfter = await a.client.fresh((s) => s.volume.level === bAck.volume.level, "A sees B's level");
  assert.equal(aAfter.volumeAck, 2);

  const c = await connect(t, service);
  assert.equal(c.state.volumeAck, 0);
  assert.equal(c.state.volume.level, bAck.volume.level);

  a.client.send({ type: "volume_step", id: 3, steps: 0 });
  const zero = await a.client.state((s) => s.volumeAck === 3, "ack for zero step");
  assert.equal(zero.volume.level, bAck.volume.level);

  const muted = !zero.volume.muted;
  a.client.send({ type: "mute_toggle" });
  const toggled = await b.client.state((s) => s.volume.muted === muted, "mute broadcast to B");
  assert.equal(toggled.volumeAck, 7);

  a.client.send({ type: "mute_toggle" });
  await a.client.state((s) => s.volume.muted === !muted, "unmute");
  a.client.send({ type: "volume_step", id: 4, steps: -1 });
  const down = await a.client.state((s) => s.volumeAck === 4, "ack 4 on A");
  assert.ok(down.volume.level < bAck.volume.level);
});

test("mic toggle flips mute or reports a missing mic", async (t) => {
  const service = await startService(t);
  const { client, state } = await connect(t, service);

  client.send({ type: "mic_toggle" });
  if (state.mic.present) {
    const flipped = await client.state((s) => s.mic.muted === !state.mic.muted, "mic flipped");
    const status = await getJson(`${service.base}/status`);
    assert.equal(status.mic.muted, flipped.mic.muted);
    client.send({ type: "mic_toggle" });
    await client.state((s) => s.mic.muted === state.mic.muted, "mic restored");
  } else {
    const toast = await client.next((m) => m.type === "toast", "toast");
    assert.equal(toast.text, "Mic not connected");
    const after = await client.fresh(() => true, "state after toggle");
    assert.equal(after.mic.present, false);
    assert.equal(after.mic.muted, false);
  }
});

test("status reports demo mode and live state", async (t) => {
  const service = await startService(t);
  const status = await getJson(`${service.base}/status`);

  assert.equal(typeof status.version, "string");
  assert.ok(status.version.length > 0);
  assert.equal(status.mode, "demo");
  assert.equal(typeof status.control, "boolean");
  assert.equal(status.device, false);
  assert.equal(status.player.name, "TuxThing Demo");
  assert.equal(status.player.status, "Playing");
  assert.equal(typeof status.player.title, "string");
  assert.equal(status.player.artist, "TuxThing");
  assert.equal(typeof status.volume.level, "number");
  assert.equal(typeof status.volume.muted, "boolean");
  assert.equal(typeof status.volume.target, "string");
  assert.equal(typeof status.volume.name, "string");
  assert.equal(typeof status.mic.present, "boolean");
  assert.equal(typeof status.mic.muted, "boolean");
  assert.equal(typeof status.mic.name, "string");
  assert.ok(JSON.stringify(status).length < 64 * 1024);

  const { client } = await connect(t, service);
  client.send({ type: "volume_step", id: 1, steps: -50 });
  await client.state((s) => s.volumeAck === 1, "ack 1");
  client.send({ type: "volume_step", id: 2, steps: 1 });
  const stepped = await client.state((s) => s.volumeAck === 2, "ack 2");
  client.send({ type: "play_pause" });
  await client.state((s) => s.player?.status === "Paused", "paused");

  const live = await getJson(`${service.base}/status`);
  assert.equal(live.volume.level, stepped.volume.level);
  assert.equal(live.volume.muted, stepped.volume.muted);
  assert.equal(live.player.status, "Paused");
});

test("serves the device UI and health check", async (t) => {
  const service = await startService(t);

  const health = await fetch(`${service.base}/health`);
  assert.equal(health.status, 200);
  assert.equal((await health.text()).trim(), "ok");

  const index = await fetch(`${service.base}/`);
  assert.equal(index.status, 200);
  assert.match(index.headers.get("content-type") ?? "", /text\/html/);
  const html = await index.text();
  const assets = [...html.matchAll(/(?:src|href)="(\/[^"]+)"/g)].map((match) => match[1]);
  for (const name of ["app.js", "controls.js", "style.css"]) {
    assert.ok(assets.some((asset) => asset.endsWith(`/${name}`)), `index.html does not load ${name}`);
  }
  for (const asset of assets) {
    const response = await fetch(`${service.base}${asset}`);
    assert.equal(response.status, 200, `${asset} referenced by index.html`);
    const type = response.headers.get("content-type") ?? "";
    assert.match(type, asset.endsWith(".css") ? /text\/css/ : /javascript/, `${asset} content-type`);
    assert.ok((await response.text()).length > 0);
  }

  for (const probe of ["/static/..%2f..%2fCargo.toml", "/..%2fCargo.toml", "/src/main.rs"]) {
    const response = await fetch(`${service.base}${probe}`);
    await response.arrayBuffer();
    assert.notEqual(response.status, 200, probe);
  }
});

test("no response can be framed by another page", async (t) => {
  const service = await startService(t);
  const policy = "frame-ancestors 'none'";
  const headers = async (path, init) => {
    const response = await fetch(`${service.base}${path}`, init);
    await response.arrayBuffer();
    const { headers: h, status } = response;
    return [status, h.get("x-frame-options"), h.get("content-security-policy")];
  };
  for (const path of ["/", "/?device=1", "/static/app.js", "/status", "/health"]) {
    assert.deepEqual(await headers(path), [200, "DENY", policy], path);
  }
  for (const path of ["/art?u=x", "/icon/x", "/nothing", `/ownership-probe/${"0".repeat(64)}`]) {
    assert.deepEqual(await headers(path), [404, "DENY", policy], path);
  }
  assert.deepEqual(await headers("/", { headers: { Origin: "http://evil.example" } }), [403, "DENY", policy]);
});

test("shutdown doesn't wait for a request that never ends", { skip: process.platform === "win32" }, async (t) => {
  const service = await startService(t);
  await waitForFile(service.socket);
  const socket = createConnection({ host: "127.0.0.1", port: service.port });
  t.after(() => socket.destroy());
  socket.on("error", () => {});
  await new Promise((done) => socket.once("connect", done));
  socket.write("GET / HTTP/1.1\r\nHost: ");
  await new Promise((done) => setTimeout(done, 300));
  const started = Date.now();
  service.kill("SIGTERM");
  const code = await Promise.race([service.exited, new Promise((done) => setTimeout(() => done("still running"), patient(4_000)))]);
  assert.equal(code, 0);
  assert.ok(Date.now() - started >= 1_000, "a request in progress gets time to finish");
  await assert.rejects(stat(service.socket), "the normal cleanup removes the admin socket");
});

test("rejects foreign Host headers except on the health check", async (t) => {
  const service = await startService(t);
  const request = (path, headers) =>
    new Promise((done, fail) => {
      const req = httpGet({ host: "127.0.0.1", port: service.port, path, headers }, (response) => {
        response.resume();
        response.on("end", () => done(response.statusCode));
      });
      req.on("error", fail);
    });

  assert.equal(await request("/status", { Host: `localhost:${service.port}` }), 200);
  for (const path of ["/", "/status", "/ws"]) {
    assert.equal(await request(path, { Host: `evil.example:${service.port}` }), 403, `${path} foreign host`);
    assert.equal(await request(path, { Host: "127.0.0.1:1" }), 403, `${path} wrong port`);
  }
  assert.equal(
    await request("/status", { Host: `127.0.0.1:${service.port}`, Origin: "http://evil.example" }),
    403,
  );
  assert.equal(await request("/health", { Host: `evil.example:${service.port}` }), 200);
});

test("administrative routes do not exist", async (t) => {
  const service = await startService(t);
  const routes = [
    ["GET", "/settings"],
    ["GET", "/settings/"],
    ["GET", "/api/status"],
    ["GET", "/api/config"],
    ["PUT", "/api/config"],
    ["GET", "/api/macros"],
    ["PUT", "/api/macros"],
    ["POST", "/api/macros/test/1"],
    ["GET", "/api/mics"],
    ["GET", "/api/logs"],
    ["GET", "/api/discord"],
    ["POST", "/api/discord/connect"],
    ["POST", "/api/discord/disconnect"],
    ["GET", "/api/device/screenshot"],
    ["GET", "/api/device/mirror"],
    ["POST", "/api/device/reboot"],
    ["POST", "/api/device/setup"],
    ["POST", "/status"],
    ["PUT", "/status"],
    ["DELETE", "/status"],
  ];
  for (const [method, path] of routes) {
    const init = { method, redirect: "manual" };
    if (method === "PUT" || method === "POST") {
      init.headers = { "content-type": "application/json" };
      init.body = "{}";
    }
    const response = await fetch(`${service.base}${path}`, init);
    await response.arrayBuffer();
    assert.ok([404, 405].includes(response.status), `${method} ${path} -> ${response.status}`);
  }
});

test("rejects foreign origins and survives malformed messages", async (t) => {
  const service = await startService(t);

  await assert.rejects(
    Client.open(t, service, { Origin: "http://evil.example" }),
    /failed to open/,
  );
  const local = await Client.open(t, service, { Origin: `http://127.0.0.1:${service.port}` });
  assert.equal((await local.next(() => true, "hello")).type, "hello");

  const { client } = await connect(t, service);
  for (const junk of [
    "not json",
    "[]",
    "null",
    "42",
    JSON.stringify({ type: "unknown_type" }),
    JSON.stringify({ type: "seek_to", position_ms: "soon" }),
    JSON.stringify({ type: "seek_to" }),
    JSON.stringify({ type: "volume_step", id: "x", steps: 1 }),
    JSON.stringify({ type: "macro", slot: 1 }),
    JSON.stringify({ type: "backlight", on: false }),
    JSON.stringify({ type: "discord_leave" }),
  ]) {
    client.send(junk);
  }
  const alive = await client.fresh(() => true, "state after junk");
  assert.equal(alive.player.id, "demo");
  assert.equal(alive.volumeAck, 0);
  assert.equal(client.closed, false);
});

const LYRICS_LOOKUP = /Demo lyrics lookup/;
const sleep = (ms) => new Promise((done) => setTimeout(done, ms));

function lyrics(client, match = () => true, label = "lyrics") {
  return client.next((m) => m.type === "lyrics" && match(m), label);
}

function trackKey(player) {
  return `${player.id}|${player.title}|${player.artist}`;
}

async function silent(client, type, ms = 800) {
  await sleep(ms);
  assert.deepEqual(
    client.inbox.filter((m) => m.type === type),
    [],
    `unexpected ${type} message`,
  );
}

function adminCall(path, op, args, ms = WAIT_MS) {
  return new Promise((done, fail) => {
    const socket = createConnection(path);
    let buffer = "";
    const timer = setTimeout(() => {
      socket.destroy();
      fail(new Error(`admin ${op} timed out`));
    }, patient(ms));
    socket.setEncoding("utf8");
    socket.on("connect", () => socket.write(JSON.stringify({ id: 1, op, args }) + "\n"));
    socket.on("data", (chunk) => {
      buffer += chunk;
      const end = buffer.indexOf("\n");
      if (end < 0) return;
      clearTimeout(timer);
      socket.end();
      done(JSON.parse(buffer.slice(0, end)));
    });
    socket.on("error", (error) => {
      clearTimeout(timer);
      fail(error);
    });
  });
}

async function waitForFile(path) {
  const deadline = Date.now() + patient(WAIT_MS);
  for (;;) {
    try {
      return await stat(path);
    } catch (error) {
      if (Date.now() > deadline) throw error;
      await sleep(50);
    }
  }
}

test("hello config comes from settings and new installs leave lyrics unchosen", async (t) => {
  const fresh = await startService(t);
  const { hello } = await connect(t, fresh);
  assert.deepEqual(hello.config, {
    volumeStep: 2,
    seekStepMs: 5000,
    longPressMs: 600,
    autoClockMs: 30000,
    dimMs: 600000,
    seekIdleMs: 5000,
    pages: ["nowplaying"],
  });
  await waitForFile(fresh.configFile);
  const written = await readFile(fresh.configFile, "utf8");
  assert.match(written, /^# lyrics = false/m);
  assert.doesNotMatch(written, /^lyrics =/m);

  const configured = await startService(t, {
    config: "[knob]\nvolume_step = 5\n[seek]\nstep_s = 10\n[features]\nlyrics = true\n",
  });
  const other = await connect(t, configured);
  assert.equal(other.hello.config.volumeStep, 5);
  assert.equal(other.hello.config.seekStepMs, 10000);
  assert.deepEqual(other.hello.config.pages, ["nowplaying", "lyrics"]);
  assert.equal(await readFile(configured.configFile, "utf8"), "[knob]\nvolume_step = 5\n[seek]\nstep_s = 10\n[features]\nlyrics = true\n");

  other.client.send({ type: "volume_step", id: 1, steps: -50 });
  const low = await other.client.state((s) => s.volumeAck === 1, "ack 1");
  other.client.send({ type: "volume_step", id: 2, steps: 1 });
  const up = await other.client.state((s) => s.volumeAck === 2, "ack 2");
  assert.equal(up.volume.level - low.volume.level, 5);
});

test("broken settings run on defaults and are not overwritten", async (t) => {
  const broken = "[knob\nvolume_step = 9\n";
  const service = await startService(t, { config: broken });
  const { hello } = await connect(t, service);
  assert.equal(hello.config.volumeStep, 2);
  assert.deepEqual(hello.config.pages, ["nowplaying"]);
  await sleep(300);
  assert.equal(await readFile(service.configFile, "utf8"), broken);
  assert.match(service.logs().stderr, /Settings unreadable/);
});

test("lyrics are disabled by default and never looked up", async (t) => {
  const service = await startService(t);
  const subscriber = await connect(t, service);
  const bystander = await connect(t, service);

  subscriber.client.send({ type: "subscribe", topics: ["lyrics"] });
  const disabled = await lyrics(subscriber.client, () => true, "disabled lyrics");
  assert.equal(disabled.status, "disabled");
  assert.equal(disabled.trackKey, trackKey(subscriber.state.player));
  assert.equal(disabled.lines, undefined);

  subscriber.client.send({ type: "next" });
  await subscriber.client.state((s) => s.player.title !== subscriber.state.player.title, "next track");
  const next = await lyrics(subscriber.client, (m) => m.trackKey !== disabled.trackKey, "disabled for next");
  assert.equal(next.status, "disabled");

  for (const junk of [{ type: "subscribe" }, { type: "subscribe", topics: "lyrics" }, { type: "subscribe", topics: ["discord"] }]) {
    bystander.client.send(junk);
  }
  await silent(bystander.client, "lyrics");
  assert.doesNotMatch(service.logs().stderr, LYRICS_LOOKUP);
});

test("lyrics go only to subscribed connections and resubscribe replays", async (t) => {
  const service = await startService(t, { config: "[features]\nlyrics = true\n" });
  const a = await connect(t, service);
  const b = await connect(t, service);
  const key = trackKey(a.state.player);

  a.client.send({ type: "subscribe", topics: ["lyrics", "unknown"] });
  const found = await lyrics(a.client, (m) => m.status === "ok", "lyrics ok");
  assert.equal(found.trackKey, key);
  assert.equal(found.lines[0].text, a.state.player.title);
  assert.equal(found.lines[0].t, 0);
  await silent(b.client, "lyrics");

  a.client.inbox.length = 0;
  a.client.send({ type: "subscribe", topics: ["lyrics"] });
  await silent(a.client, "lyrics", 500);

  a.client.send({ type: "subscribe", topics: [] });
  b.client.send({ type: "subscribe", topics: ["lyrics"] });
  const cached = await lyrics(b.client, () => true, "cached lyrics on B");
  assert.deepEqual(cached, found);

  b.client.send({ type: "next" });
  const nextKey = (await lyrics(b.client, (m) => m.trackKey !== key && m.status === "ok", "next track lyrics")).trackKey;
  await silent(a.client, "lyrics", 300);

  a.client.send({ type: "subscribe", topics: ["lyrics"] });
  const replay = await lyrics(a.client, () => true, "replay on A");
  assert.equal(replay.trackKey, nextKey);
  assert.equal(replay.status, "ok");
  assert.equal(service.logs().stderr.match(/Demo lyrics lookup/g).length, 2);
});

test("settings edits re-send hello and switch lyrics live", async (t) => {
  const service = await startService(t);
  const a = await connect(t, service);
  const b = await connect(t, service);
  a.client.send({ type: "subscribe", topics: ["lyrics"] });
  assert.equal((await lyrics(a.client)).status, "disabled");
  await waitForFile(service.configFile);

  await writeFile(service.configFile, "[features]\nlyrics = true\n[knob]\nvolume_step = 4\n");
  const later = new Date(Date.now() + 5_000);
  await utimes(service.configFile, later, later);
  for (const { client } of [a, b]) {
    const hello = await client.next((m) => m.type === "hello", "hello after edit", 8_000);
    assert.deepEqual(hello.config.pages, ["nowplaying", "lyrics"]);
    assert.equal(hello.config.volumeStep, 4);
  }
  const found = await lyrics(a.client, (m) => m.status === "ok", "lyrics after enabling");
  assert.equal(found.trackKey, trackKey(a.state.player));
  await silent(b.client, "lyrics", 300);

  await writeFile(service.configFile, "[features]\nlyrics = false\n");
  const after = new Date(Date.now() + 10_000);
  await utimes(service.configFile, after, after);
  const hello = await b.client.next((m) => m.type === "hello", "hello after disabling", 8_000);
  assert.deepEqual(hello.config.pages, ["nowplaying"]);
  assert.equal((await lyrics(a.client, (m) => m.status === "disabled", "disabled again", 8_000)).trackKey, found.trackKey);
});

test("artwork is served with safe headers and unknown keys 404", async (t) => {
  const service = await startService(t);
  const { client, state } = await connect(t, service);
  const artUrl = state.player.artUrl;
  assert.match(artUrl, /^\/art\?u=tuxthing-art%3A[0-9a-f]{32}$/);

  const response = await fetch(`${service.base}${artUrl}`);
  assert.equal(response.status, 200);
  assert.equal(response.headers.get("content-type"), "image/svg+xml");
  assert.equal(response.headers.get("cache-control"), "max-age=86400");
  assert.equal(response.headers.get("x-content-type-options"), "nosniff");
  assert.equal(response.headers.get("content-security-policy"), "sandbox, frame-ancestors 'none'");
  assert.match(await response.text(), /^<svg /);

  client.send({ type: "next" });
  const next = await client.state((s) => s.player.artUrl !== artUrl, "new artwork");
  assert.match(next.player.artUrl, /^\/art\?u=/);
  assert.equal((await fetch(`${service.base}${next.player.artUrl}`)).status, 200);

  for (const probe of [
    "/art",
    "/art?u=",
    "/art?u=https%3A%2F%2Fexample.com%2Fcover.jpg",
    "/art?u=file%3A%2F%2F%2Fetc%2Fpasswd",
    "/art?u=tuxthing-art%3A00000000000000000000000000000000",
  ]) {
    const missing = await fetch(`${service.base}${probe}`);
    await missing.arrayBuffer();
    assert.equal(missing.status, 404, probe);
    assert.equal(missing.headers.get("cache-control"), "no-store", probe);
  }

  const foreign = await new Promise((done, fail) => {
    const req = httpGet(
      { host: "127.0.0.1", port: service.port, path: artUrl, headers: { Host: `evil.example:${service.port}` } },
      (res) => {
        res.resume();
        res.on("end", () => done(res.statusCode));
      },
    );
    req.on("error", fail);
  });
  assert.equal(foreign, 403);
});

test("player icons come from the icon theme with safe headers", { skip: process.platform !== "linux" }, async (t) => {
  const png = Buffer.from("\x89PNG\r\n\x1a\nfake", "latin1");
  const service = await startService(t, {
    prepare: async (home) => {
      const apps = join(home, "share", "applications");
      await mkdir(apps, { recursive: true });
      await writeFile(join(apps, "tuxthing-demo.desktop"), "[Desktop Entry]\nName=Demo\nIcon=demo-player\n");
      const icons = join(home, "data", "icons", "hicolor", "128x128", "apps");
      await mkdir(icons, { recursive: true });
      await writeFile(join(icons, "demo-player.png"), png);
    },
  });
  const client = await Client.open(t, service);
  const state = await client.state((s) => s.player?.iconUrl, "player icon");
  assert.equal(state.player.iconUrl, "/icon/demo");
  const response = await fetch(`${service.base}${state.player.iconUrl}`);
  assert.equal(response.status, 200);
  assert.equal(response.headers.get("content-type"), "image/png");
  assert.equal(response.headers.get("cache-control"), "max-age=3600");
  assert.equal(response.headers.get("x-content-type-options"), "nosniff");
  assert.equal(response.headers.get("content-security-policy"), "sandbox, frame-ancestors 'none'");
  assert.deepEqual(Buffer.from(await response.arrayBuffer()), png);

  for (const probe of ["/icon/unknown", "/icon/..%2F..%2Fetc%2Fpasswd", "/icon/"]) {
    const missing = await fetch(`${service.base}${probe}`);
    await missing.arrayBuffer();
    assert.equal(missing.status, 404, probe);
    assert.equal(missing.headers.get("cache-control"), "no-store", probe);
  }
  const foreign = await new Promise((done, fail) => {
    const req = httpGet(
      { host: "127.0.0.1", port: service.port, path: "/icon/demo", headers: { Host: `evil.example:${service.port}` } },
      (res) => {
        res.resume();
        res.on("end", () => done(res.statusCode));
      },
    );
    req.on("error", fail);
  });
  assert.equal(foreign, 403);
});

test("players without an icon report null icon URLs", async (t) => {
  const service = await startService(t);
  const { state } = await connect(t, service);
  assert.equal(state.player.iconUrl, null);
  assert.equal(state.volume.iconUrl, null);
  assert.equal((await fetch(`${service.base}/icon/demo`)).status, 404);
});

async function fakeAdb(home) {
  const bin = join(home, "bin");
  await mkdir(bin, { recursive: true });
  await writeFile(
    join(bin, "adb"),
    "#!/bin/sh\necho 'List of devices attached'\necho '8550 device usb:1-2 product:spotify-car-thing model:Car_Thing transport_id:3'\n",
    { mode: 0o755 },
  );
}

function runDoctor(service) {
  return new Promise((done, fail) => {
    const child = spawn(BINARY, ["doctor", "--port", String(service.port)], {
      env: service.env,
      stdio: ["ignore", "pipe", "pipe"],
    });
    let stdout = "";
    child.stdout.setEncoding("utf8").on("data", (chunk) => {
      stdout += chunk;
    });
    const timer = setTimeout(() => child.kill("SIGKILL"), patient(20_000));
    child.once("error", fail);
    child.once("exit", (code) => {
      clearTimeout(timer);
      done({ code, stdout });
    });
  });
}

test("setup points a first-time user to the firmware steps after a while", { skip: process.platform !== "linux" }, async (t) => {
  const listNothing = async (home) => {
    await mkdir(join(home, "bin"), { recursive: true });
    await writeFile(join(home, "bin", "adb"), "#!/bin/sh\necho 'List of devices attached'\n", { mode: 0o755 });
  };
  const service = await startService(t, { prepare: listNothing, path: (home) => join(home, "bin") });
  await waitForFile(service.socket);
  const child = spawn(BINARY, ["setup"], { env: service.env, stdio: ["ignore", "pipe", "ignore"] });
  t.after(() => child.kill("SIGKILL"));
  let stdout = "";
  child.stdout.setEncoding("utf8").on("data", (chunk) => {
    stdout += chunk;
  });
  const deadline = Date.now() + patient(30_000);
  while (!stdout.includes("#new-car-thing")) {
    assert.ok(Date.now() < deadline && child.exitCode === null, stdout);
    await sleep(100);
  }
  const waiting = stdout.indexOf("Waiting for the Car Thing");
  assert.ok(waiting >= 0 && waiting < stdout.indexOf("#new-car-thing"), stdout);
  const exited = new Promise((done) => child.once("exit", done));
  child.kill("SIGINT");
  assert.equal(await exited, 130);
  assert.equal(stdout.split("#new-car-thing").length, 2, "said once");
});

test("doctor checks the running service from the CLI and the admin channel", { skip: process.platform !== "linux" }, async (t) => {
  const service = await startService(t, { prepare: fakeAdb, path: (home) => join(home, "bin") });
  await waitForFile(service.socket);

  const reply = await adminCall(service.socket, "doctor", null);
  assert.equal(reply.ok, true);
  const checks = Object.fromEntries(reply.result.checks.map((c) => [c.name, c]));
  for (const check of reply.result.checks) {
    assert.deepEqual(Object.keys(check).sort(), ["detail", "fix", "name", "ok"]);
    assert.equal(typeof check.ok, "boolean");
    assert.equal(typeof check.detail, "string");
    assert.ok(check.fix === null || typeof check.fix === "string");
  }
  assert.equal(reply.result.problems, reply.result.checks.filter((c) => !c.ok).length);
  assert.equal(checks.adb.ok, true);
  assert.match(checks.adb.detail, /bin\/adb\)$/);
  assert.equal(checks.server.ok, true);
  assert.equal(checks.admin_channel.ok, true);
  assert.equal(checks.config.ok, true);
  assert.equal(checks.car_thing.detail, "Car Thing connected (8550)");
  assert.equal(checks.forwarding.ok, false);
  assert.match(checks.forwarding.fix, /setup --serial 8550/);
  assert.equal(checks.legacy, undefined);

  const cli = await runDoctor(service);
  assert.equal(cli.code, 1, cli.stdout);
  assert.match(cli.stdout, /^  \[ OK \] Server answering on http:\/\/127\.0\.0\.1:\d+$/m);
  assert.match(cli.stdout, /^  \[ OK \] Admin channel answering$/m);
  assert.match(cli.stdout, /^  \[ OK \] Car Thing connected \(8550\)$/m);
  assert.match(cli.stdout, /^  \[FAIL\] Car Thing not enrolled$/m);
  assert.match(cli.stdout, /problem\(s\), \d+ warning\(s\)\n$/);
});

test("an installed binary replaced on disk exits with 75 for a restart", { skip: process.platform !== "linux" }, async (t) => {
  let installed;
  const service = await startService(t, {
    binary: async (home) => {
      installed = join(home, "bin", "tuxthing");
      await mkdir(dirname(installed), { recursive: true });
      await copyFile(BINARY, installed);
      return installed;
    },
  });
  await sleep(500);
  await copyFile(BINARY, `${installed}.new`);
  await rename(`${installed}.new`, installed);
  const code = await Promise.race([service.exited, sleep(patient(20_000)).then(() => "timeout")]);
  assert.equal(code, 75, service.logs().stderr);
  assert.match(service.logs().stderr, /was replaced on disk; exiting with 75/);
});

test("an unanswered keyring prompt doesn't hold up the exit", { skip: process.platform !== "linux" }, async (t) => {
  const service = await startService(t, {
    args: [],
    config: '[discord]\nenabled = true\nclient_id = "1234567890"\n',
    path: (home) => join(home, "tools"),
    prepare: async (home) => {
      await mkdir(join(home, "tools"));
      await writeFile(join(home, "tools", "secret-tool"), '#!/bin/sh\necho $$ > "$HOME/prompt"\nexec sleep 30\n');
      await chmod(join(home, "tools", "secret-tool"), 0o755);
    },
  });
  await waitForFile(join(service.home, "prompt"));
  await sleep(100);
  const prompt = Number(await readFile(join(service.home, "prompt"), "utf8"));
  service.kill("SIGTERM");
  const code = await Promise.race([service.exited, sleep(patient(2_500)).then(() => "timeout")]);
  assert.equal(code, 0, service.logs().stderr);
  await sleep(200);
  assert.throws(() => process.kill(prompt, 0), { code: "ESRCH" }, "the prompt goes with the service");
});

test("a service that cannot start says why and exits with 1", async (t) => {
  const service = await startService(t);
  const second = spawn(BINARY, ["--demo", "--port", String(service.port)], { env: service.env, stdio: ["ignore", "ignore", "pipe"] });
  let stderr = "";
  second.stderr.setEncoding("utf8").on("data", (chunk) => (stderr += chunk));
  const code = await new Promise((done) => second.once("close", done));
  assert.equal(code, 1);
  assert.match(stderr, /^Error: .*in use/m);
});

test("admin channel serves status and settings to this user", { skip: process.platform !== "linux" }, async (t) => {
  const service = await startService(t);
  const info = await waitForFile(service.socket);
  assert.ok(info.isSocket());
  assert.equal(info.mode & 0o777, 0o600);
  assert.equal((await stat(dirname(service.socket))).mode & 0o777, 0o700);

  const status = await adminCall(service.socket, "status", null);
  assert.equal(status.id, 1);
  assert.equal(status.ok, true);
  const result = status.result;
  assert.equal(result.mode, "demo");
  assert.equal(result.version.length > 0, true);
  assert.equal(result.device, false);
  assert.equal(typeof result.control, "boolean");
  assert.equal(result.audioAvailable, true);
  assert.equal(result.mediaAvailable, true);
  assert.equal(result.player.name, "TuxThing Demo");
  assert.equal(typeof result.volume.level, "number");
  assert.equal(typeof result.mic.name, "string");
  const http = await getJson(`${service.base}/status`);
  assert.equal(http.player.id, result.player.id);

  const config = await adminCall(service.socket, "config.get", null);
  assert.equal(config.ok, true);
  assert.equal(config.result.knob.volume_step, 2);
  assert.equal(config.result.features.lyrics, null);

  const logs = await adminCall(service.socket, "logs", { n: 50 });
  assert.equal(logs.ok, true);
  assert.equal(logs.result.truncated, false);
  assert.ok(logs.result.lines.length >= 1 && logs.result.lines.length <= 50);
  assert.match(logs.result.lines.join("\n"), /^\d{4}-\d\d-\d\d \d\d:\d\d:\d\d,\d{3} INFO tuxthing: Serving on http:\/\/127\.0\.0\.1:/m);
  assert.match(service.logs().stderr, /INFO tuxthing: Serving on/);
  assert.equal((await adminCall(service.socket, "logs", null)).ok, true);

  const unknown = await adminCall(service.socket, "shell", null);
  assert.equal(unknown.ok, false);

  const { client } = await connect(t, service);
  client.send({ type: "subscribe", topics: ["lyrics"] });
  assert.equal((await lyrics(client)).status, "disabled");
  const set = await adminCall(service.socket, "config.set", { features: { lyrics: true }, knob: { volume_step: 3 } });
  assert.equal(set.ok, true);
  assert.equal(set.result.changed, true);
  assert.deepEqual(set.result.warnings, []);
  assert.equal(set.result.config.features.lyrics, true);
  const hello = await client.next((m) => m.type === "hello", "hello after config.set");
  assert.deepEqual(hello.config.pages, ["nowplaying", "lyrics"]);
  assert.equal(hello.config.volumeStep, 3);
  assert.equal((await lyrics(client, (m) => m.status === "ok", "lyrics after config.set")).status, "ok");
  assert.match(await readFile(service.configFile, "utf8"), /^lyrics = true/m);
});

test("the Car Thing runs macros unless the service is --read-only", { skip: process.platform !== "linux" }, async (t) => {
  const marker = (home) => join(home, "ran");
  const macros = '[macros.1]\nlabel = "Touch"\ncommand = "touch ran"\n';

  for (const args of [["--demo", "--read-only"], ["--demo", "--allow-control", "--read-only"]]) {
    const demo = await startService(t, { args, macros });
    const { client: viewer } = await connect(t, demo);
    viewer.send({ type: "macro", slot: 1 });
    const refused = await viewer.next((m) => m.type === "toast", "refusal");
    assert.equal(refused.text, "Macros are off in demo mode", args.join(" "));
    await sleep(300);
    await assert.rejects(stat(marker(demo.home)));
    assert.equal((await getJson(`${demo.base}/status`)).macros, false, args.join(" "));
  }

  const alias = await startService(t, { args: ["--demo", "--allow-control"] });
  assert.equal((await getJson(`${alias.base}/status`)).macros, true);

  const allowed = await startService(t, {
    macros: macros + '[macros.4]\nlabel = "Fail"\ncommand = "exit 2"\n',
  });
  assert.equal((await getJson(`${allowed.base}/status`)).macros, true);
  const { client } = await connect(t, allowed);
  const { client: other } = await connect(t, allowed);
  client.send({ type: "macro", slot: 3 });
  assert.deepEqual(await client.next((m) => m.type === "toast", "not set"), { type: "toast", text: "Macro 3 not set" });
  for (const slot of [0, 10, true, "x", 1.5, null]) client.send({ type: "macro", slot });
  client.send({ type: "macro", slot: "1" });
  const reply = (m) => m.type === "macro_result" || m.type === "toast";
  assert.deepEqual(await client.next(reply, "started"), {
    type: "macro_result", slot: 1, label: "Touch", phase: "started",
  });
  await waitForFile(marker(allowed.home));
  client.send({ type: "macro", slot: 4 });
  const results = [
    await client.next(reply, "fail started"),
    await client.next(reply, "failed"),
  ];
  assert.deepEqual(results, [
    { type: "macro_result", slot: 4, label: "Fail", phase: "started" },
    { type: "macro_result", slot: 4, label: "Fail", phase: "failed", code: 2 },
  ]);
  await sleep(200);
  assert.equal(other.inbox.filter((m) => m.type === "macro_result" || m.type === "toast").length, 0);
});

test("macros are edited and tested only over the admin channel", { skip: process.platform !== "linux" }, async (t) => {
  const service = await startService(t);
  await waitForFile(service.socket);
  const created = await readFile(service.macrosFile, "utf8");
  assert.match(created, /^# \[macros\.1\]$/m);
  assert.equal((await stat(service.macrosFile)).mode & 0o777, 0o600);

  const empty = { label: "", command: "" };
  const got = await adminCall(service.socket, "macros.get", null);
  assert.equal(got.ok, true);
  assert.deepEqual(got.result, { slots: { 1: empty, 3: empty, 4: empty }, shell: "sh", path: service.macrosFile });

  const set = await adminCall(service.socket, "macros.set", {
    3: { label: 'Say "hi"', command: "true" },
    4: { label: "Oops", command: "exit 7" },
  });
  assert.equal(set.ok, true);
  assert.deepEqual(set.result.slots, {
    1: empty,
    3: { label: 'Say "hi"', command: "true" },
    4: { label: "Oops", command: "exit 7" },
  });
  assert.match(await readFile(service.macrosFile, "utf8"), /^\[macros\.4\]$/m);

  const bad = await adminCall(service.socket, "macros.set", { 2: { command: "x" } });
  assert.deepEqual(bad, { id: 1, ok: false, error: "slot 2 is not a macro slot (1, 3, 4)" });

  const stale = await adminCall(service.socket, "macros.test", { slot: 4, expected: "true" });
  assert.equal(stale.ok, false);
  assert.equal(stale.error, "Saved command changed. Reload settings before testing.");
  const unchecked = await adminCall(service.socket, "macros.test", { slot: 4 });
  assert.equal(unchecked.error, "expected a saved command");
  const failed = await adminCall(service.socket, "macros.test", { slot: 4, expected: "exit 7" });
  assert.deepEqual(failed.result, { phase: "failed", code: 7 });
  const started = await adminCall(service.socket, "macros.test", { slot: 3, expected: "true" });
  assert.deepEqual(started.result, { phase: "started" });

  await writeFile(service.macrosFile, '[macros.1]\nlabel = "Hand"\ncommand = "exit 3"\n');
  await utimes(service.macrosFile, new Date(), new Date(Date.now() + 5_000));
  const edited = await adminCall(service.socket, "macros.get", null);
  assert.deepEqual(edited.result.slots[1], { label: "Hand", command: "exit 3" });
  assert.deepEqual(edited.result.slots[4], empty);
});

test("knob target and mic choice apply live and mics lists inputs", { skip: process.platform !== "linux" }, async (t) => {
  const service = await startService(t);
  await waitForFile(service.socket);
  const { client, state } = await connect(t, service);
  assert.equal(state.volume.target, "player");
  assert.equal(state.volume.name, "TuxThing Demo");
  assert.equal(state.mic.name, "Demo microphone");

  const mics = await adminCall(service.socket, "mics", null);
  assert.equal(mics.ok, true);
  assert.deepEqual(mics.result, [
    { name: "demo.default", description: "Demo microphone", isDefault: true, muted: false },
    { name: "demo.headset", description: "Demo headset", isDefault: false, muted: false },
  ]);

  const system = await adminCall(service.socket, "config.set", { knob: { target: "system" } });
  assert.equal(system.result.config.knob.target, "system");
  const switched = await client.state((s) => s.volume.target === "system", "system volume target");
  assert.equal(switched.volume.name, "System");
  assert.notEqual(switched.volume.level, state.volume.level);
  client.send({ type: "volume_step", id: 1, steps: 1 });
  const stepped = await client.state((s) => s.volumeAck === 1, "system step");
  assert.equal(stepped.volume.level, switched.volume.level + 2);
  await adminCall(service.socket, "config.set", { knob: { target: "player" } });
  const back = await client.state((s) => s.volume.target === "player", "player target again");
  assert.equal(back.volume.level, state.volume.level);

  await adminCall(service.socket, "config.set", { mic: { match: "headset" } });
  await client.state((s) => s.mic.name === "Demo headset", "headset chosen");
  client.send({ type: "mic_toggle" });
  await client.state((s) => s.mic.name === "Demo headset" && s.mic.muted, "headset muted");
  const after = await adminCall(service.socket, "mics", null);
  assert.deepEqual(after.result.map((m) => m.muted), [false, true]);

  await adminCall(service.socket, "config.set", { mic: { match: "nothing like it" } });
  const missing = await client.state((s) => !s.mic.present, "chosen mic missing");
  assert.equal(missing.mic.name, "nothing like it");
  await adminCall(service.socket, "config.set", { mic: { match: "" } });
  const fallback = await client.state((s) => s.mic.present, "system default again");
  assert.equal(fallback.mic.name, "Demo microphone");
  assert.equal(fallback.mic.muted, false);
});

const ALL_CAPS = { selfMute: true, deafen: true, leave: true, move: true };
const CALL_MS = 15_000;

function discord(client, match = () => true, label = "discord", ms = WAIT_MS) {
  return client.next((m) => m.type === "discord" && match(m), label, ms);
}

test("demo mode shows the demo call right after hello", async (t) => {
  const service = await startService(t);
  const client = await Client.open(t, service);
  const first = [];
  for (let i = 0; i < 3; i++) first.push(await client.next(() => true, `message ${i}`));
  assert.deepEqual(first.map((m) => m.type), ["hello", "discord", "state"]);
  const call = first[1];
  assert.equal(call.status, "connected");
  assert.deepEqual(call.caps, ALL_CAPS);
  assert.deepEqual(first[0].config.pages, ["nowplaying"]);
  assert.equal(call.call.kind, "server");
  assert.equal(call.call.channel, "Late Night Lounge");
  assert.deepEqual(call.call.me, { mute: false, deaf: false });
  const people = call.call.participants;
  assert.equal(people.length, 8);
  assert.equal(people.filter((p) => p.self).length, 1);
  assert.deepEqual(Object.keys(people[0]).sort(), [
    "avatarUrl", "deafened", "id", "localMute", "muted", "name", "self", "speaking", "volume",
  ]);
  await discord(client, (m) => m.call && m.call.participants.some((p) => p.speaking), "someone speaking", CALL_MS);
});

test("demo call controls work over the websocket", async (t) => {
  const service = await startService(t);
  const { client } = await connect(t, service);
  const bystander = await connect(t, service);

  client.send({ type: "discord_self", mute: true });
  const muted = await discord(client, (m) => m.call && m.call.me.mute, "self mute");
  assert.equal(muted.call.participants[0].muted, true);
  client.send({ type: "discord_self", mute: false, deaf: true });
  await discord(client, (m) => m.call && !m.call.me.mute && m.call.me.deaf, "deafened");
  client.send({ type: "discord_self", deaf: false });
  await discord(client, (m) => m.call && !m.call.me.deaf, "undeafened");

  client.send({ type: "discord_user", id: "mock-2", volume: 150 });
  await discord(bystander.client, (m) => m.call && m.call.participants[1].volume === 150, "volume seen by others");
  client.send({ type: "discord_user", id: "mock-2", mute: true });
  await discord(client, (m) => m.call && m.call.participants[1].localMute, "local mute");
  client.send({ type: "discord_user", id: "mock-1", volume: 10 });

  client.send({ type: "discord_channels" });
  const listed = await client.next((m) => m.type === "discord_channels", "channel list");
  assert.equal(listed.channels.length, 3);
  assert.ok(listed.channels.every((c) => typeof c.id === "string" && c.name !== "Late Night Lounge"));
  client.send({ type: "discord_move", id: listed.channels[1].id });
  await discord(client, (m) => m.call && m.call.channel === listed.channels[1].name, "moved");
  client.send({ type: "discord_move", id: "nowhere" });
  assert.deepEqual(await client.next((m) => m.type === "toast", "move toast"), { type: "toast", text: "Couldn't move" });
  assert.deepEqual(bystander.client.inbox.filter((m) => m.type === "toast" || m.type === "discord_channels"), []);

  client.send({ type: "discord_leave" });
  await discord(client, (m) => m.status === "connected" && m.call === null, "left the call");
  await discord(client, (m) => m.call !== null, "demo call rejoins", 8_000);
  const self = (await client.fresh(() => true, "state")).player;
  assert.equal(self.id, "demo");
});

test("read-only mode shows the demo call but refuses its controls", async (t) => {
  const service = await startService(t, { args: ["--read-only"], config: "[discord]\ndemo = true\n" });
  const { client } = await connect(t, service);
  const shown = await discord(client, (m) => m.call !== null, "demo call");
  assert.deepEqual(shown.caps, ALL_CAPS);
  for (const message of [
    { type: "discord_self", mute: true },
    { type: "discord_leave" },
    { type: "discord_channels" },
    { type: "discord_user", id: "mock-2", volume: 10 },
  ]) {
    client.send(message);
    assert.deepEqual(await client.next((m) => m.type === "toast", "read-only toast"), {
      type: "toast",
      text: "Controls are read-only",
    });
  }
  await sleep(300);
  assert.ok(client.inbox.every((m) => m.type !== "discord" || (m.call && !m.call.me.mute)));
  assert.doesNotMatch(service.logs().stderr, /mock-\d/);
});

test("admin channel connects and forgets the Discord login", { skip: process.platform !== "linux" }, async (t) => {
  const service = await startService(t);
  await waitForFile(service.socket);
  const { client } = await connect(t, service);

  const status = await adminCall(service.socket, "discord.status", null);
  assert.deepEqual(status, { id: 1, ok: true, result: { state: "connected", inCall: true, error: null } });

  const forgotten = await adminCall(service.socket, "discord.disconnect", null);
  assert.equal(forgotten.ok, true);
  assert.deepEqual(forgotten.result, { state: "needs_auth", inCall: false, error: null });
  await discord(client, (m) => m.status === "off" && m.call === null, "off after disconnect");

  const connected = await adminCall(service.socket, "discord.connect", null);
  assert.deepEqual(connected.result, { state: "connected", inCall: true, error: null });
  await discord(client, (m) => m.call !== null, "call after connect");

  const plain = await startService(t, { args: [] });
  await waitForFile(plain.socket);
  assert.deepEqual(
    (await adminCall(plain.socket, "discord.status", null)).result,
    { state: "off", inCall: false, error: null },
  );
  for (const op of ["discord.connect", "discord.disconnect"]) {
    const refused = await adminCall(plain.socket, op, null);
    assert.equal(refused.ok, false);
    assert.equal(refused.error, "Discord is not enabled or has no client id");
  }

  const watcher = await connect(t, plain);
  const set = await adminCall(plain.socket, "config.set", { discord: { demo: true } });
  assert.equal(set.ok, true);
  await discord(watcher.client, (m) => m.call !== null, "demo call after config.set");
  assert.equal((await adminCall(plain.socket, "discord.status", null)).result.state, "connected");
  await adminCall(plain.socket, "config.set", { discord: { demo: false } });
  await discord(watcher.client, (m) => m.status === "off", "off after demo ends");
});

const SPORTS_WAIT_MS = 10_000;
const LEAGUES = ["nfl", "nba", "mlb", "nhl", "mls", "wnba"];

function sports(client, homes, label = `games ${homes}`) {
  const match = (m) => m.type === "sports" && m.games.map((g) => g.home.abbr).join() === homes.join();
  return client.next(match, label, SPORTS_WAIT_MS);
}

function foreignStatus(service, path, headers) {
  return new Promise((done, fail) => {
    const req = httpGet({ host: "127.0.0.1", port: service.port, path, headers }, (response) => {
      response.resume();
      response.on("end", () => done(response.statusCode));
    });
    req.on("error", fail);
  });
}

function checkGame(game) {
  assert.deepEqual(Object.keys(game).sort(), [
    "away", "channel", "clock", "home", "id", "league", "lineScore", "period", "situation", "staleSince", "start", "state",
  ]);
  assert.ok(game.id.startsWith(`${game.league}:`), game.id);
  assert.ok(LEAGUES.includes(game.league));
  assert.ok(["pre", "in", "post", "delayed"].includes(game.state));
  assert.equal(typeof game.start, "number");
  for (const name of ["period", "clock", "channel"]) {
    assert.ok(game[name] === null || typeof game[name] === "string", name);
  }
  assert.equal(game.staleSince, null);
  for (const side of [game.away, game.home]) {
    assert.deepEqual(Object.keys(side).sort(), ["abbr", "color", "logoUrl", "record", "score", "winner"]);
    assert.match(side.abbr, /^[A-Z]{2,4}$/);
    assert.match(side.color, /^[0-9a-f]{6}$/);
    assert.match(side.logoUrl, new RegExp(`^/sports/logo/${game.league}/[a-z]+$`));
    assert.ok(side.record === null || typeof side.record === "string");
    assert.equal(typeof side.winner, "boolean");
    assert.equal(side.score === null, game.state === "pre", `${game.state} ${side.score}`);
  }
  checkLineScore(game);
  if (game.situation === null) return;
  assert.deepEqual(Object.keys(game.situation).sort(), ["balls", "bases", "outs", "possession", "strikes", "text"]);
  assert.ok(game.situation.text.length <= 80);
  assert.ok([null, "away", "home"].includes(game.situation.possession));
  assert.ok(game.situation.bases === null || game.situation.bases.length === 3);
}

function checkLineScore({ lineScore, state, league, away, home }) {
  assert.equal(lineScore === null, state === "pre", `${league} ${state}`);
  if (lineScore === null) return;
  assert.deepEqual(Object.keys(lineScore).sort(), ["away", "home", "labels", "totals"]);
  assert.ok(lineScore.labels.length >= { nfl: 4, mlb: 9, mls: 2 }[league]);
  for (const [name, side] of Object.entries({ away, home })) {
    assert.equal(lineScore[name].length, lineScore.labels.length);
    assert.equal(lineScore[name].reduce((sum, points) => sum + (points ?? 0), 0), side.score);
    if (league === "mlb") assert.equal(lineScore.totals[name][0], side.score);
  }
  if (league === "mlb") assert.deepEqual(lineScore.totals.labels, ["R", "H", "E"]);
  else assert.equal(lineScore.totals, null);
}

test("the sports fixtures are the invented ones", async () => {
  const script = resolve(import.meta.dirname, "../../scripts/sports-fixtures.mjs");
  const child = spawn(process.execPath, [script, "--check"], { stdio: ["ignore", "ignore", "pipe"] });
  let complaint = "";
  child.stderr.on("data", (data) => (complaint += data));
  const [code] = await once(child, "close");
  assert.equal(code, 0, complaint);
});

test("the sports message follows hello and carries the demo games", async (t) => {
  const service = await startService(t);
  const client = await Client.open(t, service);
  const first = [];
  for (let i = 0; i < 4; i++) first.push(await client.next(() => true, `message ${i}`));
  assert.deepEqual(first.map((m) => m.type), ["hello", "discord", "state", "sports"]);
  assert.ok(Array.isArray(first[3].games));
  assert.ok(!first[0].config.pages.includes("sports"));

  const message = first[3].games.length === 3 ? first[3] : await sports(client, ["HAR", "CED", "FOX"]);
  assert.deepEqual(Object.keys(message).sort(), ["games", "serverTime", "type"]);
  assert.ok(Math.abs(message.serverTime - Date.now()) < 60_000);
  message.games.forEach(checkGame);
  assert.deepEqual(message.games.map((g) => g.league), ["nfl", "mlb", "mls"]);

  const later = await Client.open(t, service);
  assert.equal((await later.next(() => true, "hello")).type, "hello");
  await sports(later, ["HAR", "CED", "FOX"], "the games at once for a new client");
});

test("subscribe takes sports next to lyrics and replaces the whole set", async (t) => {
  const service = await startService(t, {
    args: ["--demo", "--read-only"],
    config: "[features]\nlyrics = true\n",
    env: { RUST_LOG: "debug" },
  });
  const audience = () => service.logs().stderr.match(/audience is \w+/g)?.at(-1);
  const becomes = (who) => eventually(() => audience() === `audience is ${who}`, `audience ${who}`);
  const { client } = await connect(t, service);
  await becomes("Connected");
  client.send({ type: "subscribe", topics: ["lyrics"] });
  await lyrics(client, (m) => m.status === "ok", "lyrics ok");

  client.send({ type: "subscribe", topics: ["lyrics", "sports"] });
  await becomes("Viewing");
  client.send({ type: "subscribe", topics: ["lyrics"] });
  await becomes("Connected");
  await silent(client, "lyrics", 300);
  client.send({ type: "next" });
  await lyrics(client, (m) => m.status === "ok", "still subscribed to lyrics");

  client.send({ type: "subscribe", topics: ["sports"] });
  await becomes("Viewing");
  client.send({ type: "next" });
  await client.state(() => true, "state after next");
  await silent(client, "lyrics", 500);
  client.send({ type: "subscribe", topics: "sports" });
  client.socket.close();
  await becomes("Nobody");
  assert.ok(client.inbox.every((m) => m.type !== "toast"));
});

async function watchedProxy(t) {
  const asked = [];
  const proxy = createServer((socket) => {
    socket.on("error", () => {});
    socket.once("data", (data) => asked.push(String(data).split("\r\n")[0]));
    t.after(() => socket.destroy());
  });
  await new Promise((done) => proxy.listen(0, "127.0.0.1", done));
  t.after(() => proxy.close());
  const url = `http://127.0.0.1:${proxy.address().port}`;
  return { asked, env: { HTTPS_PROXY: url, https_proxy: url, NO_PROXY: "", no_proxy: "" } };
}

test("the demo serves its own team logos with the guards of artwork and never asks ESPN", async (t) => {
  const { asked, env } = await watchedProxy(t);
  const service = await startService(t, { env });
  const { client } = await connect(t, service);
  const { games } = await sports(client, ["HAR", "CED", "FOX"]);
  const paths = games.flatMap((game) => [game.away.logoUrl, game.home.logoUrl]);
  assert.deepEqual(paths.map((path) => path.replace("/sports/logo/", "")), [
    "nfl/pin", "nfl/har", "mlb/lin", "mlb/ced", "mls/marb", "mls/fox",
  ]);
  for (const path of paths) {
    const response = await fetch(`${service.base}${path}`);
    assert.equal(response.status, 200, path);
    assert.equal(response.headers.get("content-type"), "image/png", path);
    assert.equal(response.headers.get("cache-control"), "max-age=86400", path);
    assert.equal(response.headers.get("x-content-type-options"), "nosniff", path);
    assert.equal(response.headers.get("content-security-policy"), "sandbox, frame-ancestors 'none'", path);
    const image = Buffer.from(await response.arrayBuffer());
    assert.equal(image.subarray(0, 8).toString("latin1"), "\x89PNG\r\n\x1a\n", path);
  }
  const path = paths[0];
  for (const probe of ["/sports/logo/nfl/gra", "/sports/logo/nfl/zzz", "/sports/logo/epl/ars", "/sports/logo/nfl/..%2F..%2Fx", "/sports/logo/nfl"]) {
    const response = await fetch(`${service.base}${probe}`);
    await response.arrayBuffer();
    assert.equal(response.status, 404, probe);
    assert.equal(response.headers.get("cache-control"), "no-store", probe);
    assert.equal(response.headers.get("x-frame-options"), "DENY", probe);
  }
  assert.deepEqual(asked, []);
  for (const guarded of [path, "/art?u=x"]) {
    const statuses = [
      await foreignStatus(service, guarded, { Host: `evil.example:${service.port}` }),
      await foreignStatus(service, guarded, { Host: "127.0.0.1:8780" }),
      await foreignStatus(service, guarded, { Host: `127.0.0.1:${service.port}`, Origin: "http://evil.example" }),
    ];
    assert.deepEqual(statuses, [403, 403, 403], guarded);
  }
});

test("sports is switched and ordered live, by config.set and by hand", { skip: process.platform !== "linux" }, async (t) => {
  const service = await startService(t);
  await waitForFile(service.socket);
  const { client } = await connect(t, service);
  await sports(client, ["HAR", "CED", "FOX"]);
  const config = (await adminCall(service.socket, "config.get", null)).result;
  assert.equal(config.features.sports, null);
  assert.deepEqual(config.sports, { teams: "" });

  const on = (await adminCall(service.socket, "sports.status", null)).result;
  assert.deepEqual(Object.keys(on).sort(), ["enabled", "error", "games", "since", "source"]);
  assert.deepEqual([on.enabled, on.source, on.error], [true, "ok", null]);
  assert.equal(typeof on.since, "number");
  on.games.forEach(checkGame);

  const set = async (patch) => {
    const reply = await adminCall(service.socket, "config.set", patch);
    assert.equal(reply.ok, true);
    assert.deepEqual(reply.result.warnings, []);
    return reply.result.config;
  };
  const teams = "mlb/ced, nfl/zzz, junk, nfl/har";
  assert.equal((await set({ sports: { teams } })).sports.teams, teams);
  await sports(client, ["CED", "HAR"]);
  await eventually(() => /ESPN lists no such teams: nfl\/zzz/.test(service.logs().stderr), "the unknown team logged");
  assert.equal(service.logs().stderr.match(/ignored teams: junk/g).length, 1);
  const checks = async () => (await adminCall(service.socket, "doctor", null, 15_000)).result.checks;
  const source = (await checks()).find((c) => c.name === "sports_source");
  assert.deepEqual(source, { name: "sports_source", ok: true, detail: "ESPN's scores answering", fix: null });

  client.inbox.length = 0;
  assert.equal((await set({ features: { sports: false } })).features.sports, false);
  assert.equal((await client.next((m) => m.type === "hello", "hello after config.set")).type, "hello");
  await sports(client, [], "no games after that hello");
  assert.deepEqual((await adminCall(service.socket, "sports.status", null)).result, {
    enabled: false, source: "off", since: null, error: null, games: [],
  });
  const refused = await adminCall(service.socket, "sports.teams", { league: "nfl" });
  assert.deepEqual([refused.ok, refused.error], [false, "Sports is off"]);
  assert.equal((await checks()).some((c) => c.name === "sports_source"), false);

  await writeFile(service.configFile, '[features]\nsports = true\n[sports]\nteams = "mls/fox"\n');
  const later = new Date(Date.now() + 5_000);
  await utimes(service.configFile, later, later);
  await sports(client, ["FOX"], "the game after a hand edit");
});

test("a line break in the followed teams can't forge a log line", { skip: process.platform !== "linux" }, async (t) => {
  const service = await startService(t, { config: '[sports]\nteams = "junk\\nforged one, nfl/har"\n' });
  await waitForFile(service.socket);
  const teams = "nfl/har, x\r\nforged two\u001b[2J";
  const set = await adminCall(service.socket, "config.set", { sports: { teams } });
  assert.deepEqual([set.result.config.sports.teams, set.result.warnings], [teams, []]);
  const wrong = await adminCall(service.socket, "sports.teams", { league: "x\nforged three" });
  assert.equal(wrong.error, "Unknown league");
  const { lines } = (await adminCall(service.socket, "logs", null)).result;
  const ignored = lines.filter((line) => line.includes("ignored teams"));
  assert.deepEqual(ignored.map((line) => line.split("teams: ")[1]), ["junk\\nforged one", "x\\r\\nforged two\\u{1b}[2J"]);
  assert.doesNotMatch(service.logs().stderr, /^forged/m);
});

test("six team lists at once answer from the demo", { skip: process.platform !== "linux" }, async (t) => {
  const service = await startService(t);
  await waitForFile(service.socket);
  const lists = LEAGUES.map((league) => adminCall(service.socket, "sports.teams", { league }));
  const others = Array.from({ length: 6 }, () => adminCall(service.socket, "config.get", null));
  const replies = await Promise.all(lists);
  assert.ok((await Promise.all(others)).every((reply) => reply.ok));
  assert.deepEqual(replies[0].result, {
    league: "nfl",
    teams: [
      { key: "nfl/har", abbr: "HAR", name: "Harbor City Herons" },
      { key: "nfl/pin", abbr: "PIN", name: "Pine Valley Pioneers" },
    ],
  });
  LEAGUES.forEach((league, i) => {
    const has = ["nfl", "mlb", "mls"].includes(league);
    assert.equal(replies[i].ok, has, league);
    if (!has) assert.equal(replies[i].error, "ESPN's team list didn't load");
  });
});

test("ESPN is contacted only once sports is on, and a silent ESPN holds nothing up", { skip: process.platform !== "linux" }, async (t) => {
  const { asked, env } = await watchedProxy(t);
  const service = await startService(t, {
    args: ["--read-only"],
    config: '[sports]\nteams = "nfl/har"\n',
    env,
  });
  await waitForFile(service.socket);
  const { client } = await connect(t, service);
  client.send({ type: "subscribe", topics: ["sports"] });
  const set = (sports) => adminCall(service.socket, "config.set", { features: { sports } });
  const quiet = async () => {
    const refused = await Promise.all(LEAGUES.map((league) => adminCall(service.socket, "sports.teams", { league })));
    assert.ok(refused.every((reply) => reply.error === "Sports is off"));
    assert.equal((await fetch(`${service.base}/sports/logo/nfl/har`)).status, 404);
    await sleep(2_500);
  };
  await quiet();
  await set(false);
  await quiet();
  assert.deepEqual(asked, []);

  assert.deepEqual((await set(true)).result.warnings, []);
  await eventually(() => asked.length >= 2, "the requests of the driver");
  const started = Date.now();
  const twice = [...LEAGUES, ...LEAGUES];
  const lists = Promise.all(twice.map((league) => adminCall(service.socket, "sports.teams", { league }, 12_000)));
  await eventually(() => asked.length >= 8, "every team list requested");
  await sleep(300);
  assert.equal(asked.length, 8, "two by the driver and one for each league");
  const probe = Date.now();
  assert.equal((await adminCall(service.socket, "status", null)).ok, true);
  await connect(t, service);
  assert.ok(Date.now() - probe < patient(1_000), "the service stays responsive");
  for (const reply of await lists) assert.equal(reply.error, "ESPN's team list didn't load");
  assert.ok(Date.now() - started < patient(12_000));
  assert.ok(asked.every((line) => line === "CONNECT site.api.espn.com:443 HTTP/1.1"), asked.join("\n"));
  const status = (await adminCall(service.socket, "sports.status", null)).result;
  assert.deepEqual([status.source, status.games], ["failing", []]);

  await set(false);
  await sleep(200);
  const before = asked.length;
  await quiet();
  assert.equal(asked.length, before);
  await set(true);
  await eventually(() => asked.length > before, "a request under way");
  service.kill("SIGTERM");
  const code = await Promise.race([service.exited, sleep(patient(4_000)).then(() => "still running")]);
  assert.equal(code, 0);
});

const FAKE_ADB = `#!/bin/sh
echo "$*" >> "$ADB_LOG"
case "$1" in
  start-server) ;;
  devices) printf 'List of devices attached\\nSB1\\tdevice usb:1-1 product:spotify-car-thing model:Car_Thing transport_id:1\\n' ;;
  track-devices) exec sleep 3600 ;;
  -s)
    case "$3" in
      reverse)
        case "$ADB_TAKEN" in
          ours) echo "\${6#tcp:}" > "$ADB_ROOT/mapped" ;;
        esac
        if [ -n "$ADB_TAKEN" ]; then echo "adb: error: cannot rebind existing socket" >&2; exit 1; fi ;;
      push) cp "$4" "$ADB_ROOT/$(basename "$5")" ;;
      shell)
        case "$4" in
          *"wget "*ownership-probe*)
            url=$(echo "$4" | sed -n 's|.*http://127.0.0.1:8780\\(/ownership-probe/[0-9a-f]*\\).*|\\1|p')
            port=$(cat "$ADB_ROOT/mapped" 2>/dev/null)
            if [ -n "$port" ] && "$ADB_NODE" -e "$PROBE_FETCH" "$port" "$url"; then
              printf '\\n__tuxthing_status=0\\n'
            else
              echo "wget: can't connect to remote host (127.0.0.1): Connection refused"
              printf '\\n__tuxthing_status=1\\n'
            fi
            exit 0 ;;
          *"supervisorctl status"*)
            printf 'loader=yes\\nsleepd=yes\\nstate.tuxthing-sleepd=RUNNING\\nstate.superbird=RUNNING\\nprogram.superbird=yes\\nautostart.superbird=false\\nroot=ro,relatime\\nclock=%s\\n' "$(date +%s)" ;;
          *"date -u -s"*) date +%s ;;
          *"awk '\$2=="*) printf 'ro,relatime\\nslot=_a\\n' ;;
          *loader=1*)
            echo loader=1; echo sleepd=1
            id=$(sed -n 's/.*name="tuxthing-key" content="\\([0-9a-f]*\\)".*/\\1/p' "$ADB_ROOT/index.html" 2>/dev/null)
            case "$4" in *"content=\\"$id\\""*) [ -n "$id" ] && echo key=1 ;; esac ;;
        esac
        printf '\\n__tuxthing_status=0\\n' ;;
      *) exit 1 ;;
    esac ;;
  *) exit 1 ;;
esac
`;

const PROBE_FETCH = `require("http").get({ host: "127.0.0.1", port: process.argv[1], path: process.argv[2], headers: { Host: "127.0.0.1:8780" } }, (r) => process.exit(r.statusCode === 204 ? 0 : 1)).on("error", () => process.exit(1))`;

function rawDeviceSocket(service, host) {
  return new Promise((done, fail) => {
    const req = httpRequest({
      host: "127.0.0.1",
      port: service.port,
      path: "/ws",
      headers: {
        Host: host,
        Connection: "Upgrade",
        Upgrade: "websocket",
        "Sec-WebSocket-Version": "13",
        "Sec-WebSocket-Key": randomBytes(16).toString("base64"),
      },
    });
    req.on("upgrade", (_, socket) => {
      let closed = false;
      let bytes = 0;
      socket.on("data", (chunk) => {
        bytes += chunk.length;
      });
      socket.on("error", () => {});
      socket.on("end", () => (closed = true));
      socket.on("close", () => (closed = true));
      done({
        closed: () => closed,
        received: () => bytes,
        send(message) {
          const payload = Buffer.from(JSON.stringify(message));
          assert.ok(payload.length < 126);
          const mask = randomBytes(4);
          const masked = Buffer.from(payload.map((byte, i) => byte ^ mask[i % 4]));
          socket.write(Buffer.concat([Buffer.from([0x81, 0x80 | payload.length]), mask, masked]));
        },
        close: () => socket.destroy(),
      });
    });
    req.on("response", (response) => fail(new Error(`upgrade refused: ${response.statusCode}`)));
    req.on("error", fail);
    req.end();
  });
}

function devicePort(service, method, path) {
  return new Promise((done, fail) => {
    const options = { host: "127.0.0.1", port: service.port, method, path, headers: { Host: "127.0.0.1:8780" } };
    const req = httpRequest(options, (response) => {
      response.resume();
      response.on("end", () => done(response.statusCode));
    });
    req.on("error", fail);
    req.end();
  });
}

async function eventually(check, label) {
  const deadline = Date.now() + patient(WAIT_MS);
  for (;;) {
    const value = await check();
    if (value) return value;
    if (Date.now() > deadline) throw new Error(`timed out waiting for ${label}`);
    await new Promise((done) => setTimeout(done, 50));
  }
}

test("the device counts as connected only once its page connects through the device port", { skip: process.platform !== "linux" }, async (t) => {
  const bin = await mkdtemp(join(tmpdir(), "tuxthing-adb-"));
  t.after(() => rm(bin, { recursive: true, force: true }));
  await writeFile(join(bin, "adb"), FAKE_ADB);
  await chmod(join(bin, "adb"), 0o755);
  const log = join(bin, "adb.log");
  const service = await startService(t, {
    args: ["--demo", "--device", "SB1"],
    path: () => bin,
    env: { ADB_LOG: log, ADB_ROOT: bin },
  });
  const status = await eventually(async () => {
    const value = await getJson(`${service.base}/status`);
    return value.forwarding.length === 1 && value;
  }, "forwarding");
  assert.deepEqual(status.forwarding, ["SB1"]);
  assert.equal(status.device, false);
  const calls = await eventually(async () => {
    const text = await readFile(log, "utf8").catch(() => "");
    return text.includes("date -u -s") && text;
  }, "clock sync");
  assert.match(calls, new RegExp(`^-s SB1 reverse --no-rebind tcp:8780 tcp:${service.port}$`, "m"));
  assert.doesNotMatch(calls, /reverse --(list|remove)/);

  const preview = await rawDeviceSocket(service, `127.0.0.1:${service.port}`);
  preview.send({ type: "hello", device: true });
  preview.send({ type: "backlight", on: false });
  await new Promise((done) => setTimeout(done, 300));
  assert.equal((await getJson(`${service.base}/status`)).device, false);
  assert.doesNotMatch(await readFile(log, "utf8"), /stop backlight/);
  preview.close();

  const device = await rawDeviceSocket(service, "127.0.0.1:8780");
  device.send({ type: "hello", device: true });
  await eventually(async () => (await getJson(`${service.base}/status`)).device === true, "device connected");
  device.send({ type: "backlight", on: false });
  await eventually(async () => (await readFile(log, "utf8")).includes("stop backlight"), "backlight");
  assert.equal(await devicePort(service, "HEAD", "/?device=1"), 200, "the page may reload to recover");
  device.close();
  await eventually(async () => (await getJson(`${service.base}/status`)).device === false, "device gone");

  const list = await adminCall(service.socket, "device.list", {});
  assert.equal(list.ok, true);
  assert.deepEqual(list.result.devices, [{ serial: "SB1", enrolled: false, forwarding: true, needsReinstall: false }]);
});

test("a dimmed Car Thing slows the scores and an unknown page counts for nothing", { skip: process.platform !== "linux" }, async (t) => {
  const bin = await mkdtemp(join(tmpdir(), "tuxthing-adb-"));
  t.after(() => rm(bin, { recursive: true, force: true }));
  await writeFile(join(bin, "adb"), FAKE_ADB);
  await chmod(join(bin, "adb"), 0o755);
  const key = randomBytes(32).toString("hex");
  const service = await startService(t, {
    config: "[device]\nauto_repair = false\n",
    path: () => bin,
    env: { ADB_LOG: join(bin, "adb.log"), ADB_ROOT: bin, RUST_LOG: "debug" },
    prepare: async (home) => {
      const state = join(home, "state", "tuxthing");
      await mkdir(state, { recursive: true, mode: 0o700 });
      await writeFile(join(state, "enrolled-devices.json"), JSON.stringify({ version: 2, serials: ["SB1"], keys: { SB1: key } }));
    },
  });
  await eventually(async () => (await getJson(`${service.base}/status`)).forwarding.length === 1, "forwarding");
  const audiences = () => service.logs().stderr.match(/audience is \w+/g) ?? [];
  const becomes = (who) => eventually(() => audiences().at(-1) === `audience is ${who}`, `audience ${who}`);

  const stranger = await rawDeviceSocket(service, "127.0.0.1:8780");
  stranger.send({ type: "hello", device: true, key: "0".repeat(64) });
  stranger.send({ type: "subscribe", topics: ["sports"] });
  await eventually(() => stranger.closed(), "the stranger refused");
  assert.deepEqual([stranger.received(), audiences()], [0, []]);
  const device = await rawDeviceSocket(service, "127.0.0.1:8780");
  device.send({ type: "hello", device: true, key });
  await becomes("Connected");
  device.send({ type: "subscribe", topics: ["sports"] });
  await becomes("Viewing");
  device.send({ type: "backlight", on: false });
  await becomes("Connected");
  device.send({ type: "backlight", on: true });
  await becomes("Viewing");
  device.close();
  await becomes("Nobody");

  const { client } = await connect(t, service);
  client.send({ type: "subscribe", topics: ["sports"] });
  await becomes("Viewing");
  client.send({ type: "backlight", on: false });
  await client.fresh(() => true, "state after backlight");
  assert.equal(audiences().at(-1), "audience is Viewing", "only the device has a backlight");
});

test("HTTP status shows only the end of a serial, the admin channel all of it", { skip: process.platform !== "linux" }, async (t) => {
  const serial = "8550SERIAL1234";
  const bin = await mkdtemp(join(tmpdir(), "tuxthing-adb-"));
  t.after(() => rm(bin, { recursive: true, force: true }));
  await writeFile(join(bin, "adb"), FAKE_ADB.replaceAll("SB1", serial));
  await chmod(join(bin, "adb"), 0o755);
  const service = await startService(t, {
    args: ["--demo", "--device", serial],
    config: "[device]\nauto_repair = false\n",
    path: () => bin,
    env: { ADB_LOG: join(bin, "adb.log"), ADB_ROOT: bin },
    prepare: async (home) => {
      const state = join(home, "state", "tuxthing");
      await mkdir(state, { recursive: true, mode: 0o700 });
      await writeFile(join(state, "enrolled-devices.json"), JSON.stringify({ version: 1, serials: [serial] }));
    },
  });
  await waitForFile(service.socket);
  const lists = ({ forwarding, enrolled, named }) => [forwarding, enrolled, named];
  const full = await eventually(async () => {
    const reply = await adminCall(service.socket, "status", null);
    return reply.result.forwarding.length === 1 && reply.result;
  }, "forwarding");
  assert.deepEqual(lists(full), [[serial], [serial], [serial]]);
  const http = await getJson(`${service.base}/status`);
  assert.deepEqual(lists(http), [["…1234"], ["…1234"], ["…1234"]]);
  assert.ok(!JSON.stringify(http).includes(serial));
});

test("doctor looks inside the forwarded Car Thing with one adb shell per run", { skip: process.platform !== "linux" }, async (t) => {
  const bin = await mkdtemp(join(tmpdir(), "tuxthing-adb-"));
  t.after(() => rm(bin, { recursive: true, force: true }));
  await writeFile(join(bin, "adb"), FAKE_ADB);
  await chmod(join(bin, "adb"), 0o755);
  const log = join(bin, "adb.log");
  const service = await startService(t, {
    args: ["--demo", "--device", "SB1"],
    path: () => bin,
    env: { ADB_LOG: log, ADB_ROOT: bin },
  });
  await waitForFile(service.socket);
  await eventually(async () => (await getJson(`${service.base}/status`)).forwarding.length === 1, "forwarding");
  const probes = async () => (await readFile(log, "utf8")).split("\n").filter((line) => line.includes("supervisorctl status"));

  const reply = await adminCall(service.socket, "doctor", null);
  assert.equal(reply.ok, true);
  const checks = Object.fromEntries(reply.result.checks.map((c) => [c.name, c]));
  assert.equal(checks.car_thing.detail, "Car Thing connected (SB1)");
  assert.equal(checks.forwarding.ok, true);
  assert.deepEqual([checks.loader.ok, checks.loader.detail], [true, "Loader page installed"]);
  assert.deepEqual([checks.sleepd.ok, checks.sleepd.fix], [true, null]);
  assert.equal(checks.stock_daemons.ok, false);
  assert.match(checks.stock_daemons.detail, /^Stock daemons running: superbird/);
  assert.match(checks.stock_daemons.fix, /install-loader --serial SB1$/);
  assert.deepEqual([checks.root_fs.ok, checks.root_fs.fix], [true, null]);
  assert.equal(checks.clock.ok, true);
  assert.match(checks.clock.detail, /^Car Thing clock matches the PC/);
  assert.equal(checks.screen.ok, false);
  assert.match(checks.screen.fix, /replug/);
  assert.equal((await probes()).length, 1);

  const cli = await runDoctor(service);
  assert.equal(cli.code, 1, cli.stdout);
  assert.match(cli.stdout, /^  \[FAIL\] Stock daemons running: superbird/m);
  assert.match(cli.stdout, /^  \[ OK \] Sleep daemon running$/m);
  assert.match(cli.stdout, /^  \[ OK \] Root filesystem read-only$/m);
  assert.match(cli.stdout, /^  \[FAIL\] Car Thing page not connected$/m);
  assert.equal((await probes()).length, 2);
  assert.doesNotMatch(await readFile(log, "utf8"), /reverse --(list|remove)/);
});

for (const owner of ["ours", "other"]) {
  test(`an existing reverse mapping is used only when it reaches this service (${owner})`, { skip: process.platform !== "linux" }, async (t) => {
    const bin = await mkdtemp(join(tmpdir(), "tuxthing-adb-"));
    t.after(() => rm(bin, { recursive: true, force: true }));
    await writeFile(join(bin, "adb"), FAKE_ADB);
    await chmod(join(bin, "adb"), 0o755);
    const log = join(bin, "adb.log");
    const service = await startService(t, {
      args: ["--demo", "--device", "SB1"],
      path: () => bin,
      env: { ADB_LOG: log, ADB_ROOT: bin, ADB_TAKEN: owner, ADB_NODE: process.execPath, PROBE_FETCH },
    });
    await eventually(async () => (await readFile(log, "utf8").catch(() => "")).includes("ownership-probe"), "probe");
    if (owner === "ours") {
      const status = await eventually(async () => {
        const value = await getJson(`${service.base}/status`);
        return value.forwarding.length === 1 && value;
      }, "forwarding");
      assert.deepEqual(status.forwarding, ["SB1"]);
      await eventually(async () => (await readFile(log, "utf8")).includes("date -u -s"), "clock sync");
    } else {
      await new Promise((done) => setTimeout(done, 500));
      assert.deepEqual((await getJson(`${service.base}/status`)).forwarding, []);
      assert.doesNotMatch(await readFile(log, "utf8"), /date -u -s/);
      const { stderr } = service.logs();
      assert.match(stderr, /not to this service/);
    }
    assert.doesNotMatch(await readFile(log, "utf8"), /reverse --(list|remove)/);
  });
}

test("the ownership probe answers only pending nonces from the device address", async (t) => {
  const service = await startService(t);
  const request = (path, headers) =>
    new Promise((done, fail) => {
      const req = httpGet({ host: "127.0.0.1", port: service.port, path, headers }, (response) => {
        let body = "";
        response.on("data", (chunk) => (body += chunk));
        response.on("end", () => done([response.statusCode, body]));
      });
      req.on("error", fail);
    });
  const nonce = randomBytes(32).toString("hex");
  for (const host of ["127.0.0.1:8780", `127.0.0.1:${service.port}`, "evil.example:8780"]) {
    assert.deepEqual(await request(`/ownership-probe/${nonce}`, { Host: host }), [404, ""], host);
  }
});

test("only the enrolled device key gets device rights and forgetting revokes them", { skip: process.platform !== "linux" }, async (t) => {
  const bin = await mkdtemp(join(tmpdir(), "tuxthing-adb-"));
  t.after(() => rm(bin, { recursive: true, force: true }));
  await writeFile(join(bin, "adb"), FAKE_ADB);
  await chmod(join(bin, "adb"), 0o755);
  const log = join(bin, "adb.log");
  const service = await startService(t, {
    path: () => bin,
    env: { ADB_LOG: log, ADB_ROOT: bin },
  });
  await waitForFile(service.socket);
  const installed = await adminCall(service.socket, "device.install", { serial: "SB1" });
  assert.equal(installed.ok, true, JSON.stringify(installed));
  const loader = await readFile(join(bin, "index.html"), "utf8");
  const key = /var KEY = '([0-9a-f]{64})';/.exec(loader)?.[1];
  assert.ok(key, "the pushed loader carries a device key");
  assert.match(loader, /'\/\?device=1' \+ \(KEY \? '#k=' \+ KEY : ''\)/);
  const status = await eventually(async () => {
    const value = await getJson(`${service.base}/status`);
    return value.forwarding.length === 1 && value;
  }, "forwarding");
  assert.deepEqual([status.enrolled, status.needsReinstall, status.device], [["SB1"], [], false]);
  await eventually(async () => (await readFile(log, "utf8")).includes("key=1"), "repair probe");

  const strangers = [];
  for (const hello of [{ type: "hello", device: true }, { type: "hello", device: true, key: "0".repeat(64) }]) {
    const socket = await rawDeviceSocket(service, "127.0.0.1:8780");
    strangers.push(socket);
    socket.send(hello);
    socket.send({ type: "backlight", on: false });
  }
  await new Promise((done) => setTimeout(done, 300));
  for (const socket of strangers) assert.deepEqual([socket.closed(), socket.received()], [true, 0]);
  assert.equal((await getJson(`${service.base}/status`)).device, false);
  assert.doesNotMatch(await readFile(log, "utf8"), /(stop|start) backlight|echo 12 >/);

  const device = await rawDeviceSocket(service, "127.0.0.1:8780");
  device.send({ type: "hello", device: true, key });
  await eventually(async () => (await getJson(`${service.base}/status`)).device === true, "device connected");
  device.send({ type: "backlight", on: false });
  await eventually(async () => (await readFile(log, "utf8")).includes("stop backlight"), "backlight");

  const forgot = await adminCall(service.socket, "device.forget", { serial: "SB1" });
  assert.equal(forgot.ok, true);
  await eventually(() => device.closed(), "the forgotten page's socket closing");
  assert.equal((await getJson(`${service.base}/status`)).device, false);
  device.send({ type: "backlight", on: true });
  await new Promise((done) => setTimeout(done, 300));
  assert.doesNotMatch(await readFile(log, "utf8"), /start backlight/);
  const list = await adminCall(service.socket, "device.list", {});
  assert.deepEqual(list.result.devices, [{ serial: "SB1", enrolled: false, forwarding: true, needsReinstall: false }]);
  for (const method of ["HEAD", "GET"]) assert.equal(await devicePort(service, method, "/?device=1"), 403);
  assert.equal(await devicePort(service, "GET", "/health"), 200);
  device.close();
  for (const socket of strangers) socket.close();

  const again = await adminCall(service.socket, "device.install", { serial: "SB1" });
  assert.equal(again.ok, true, JSON.stringify(again));
  await eventually(async () => (await devicePort(service, "HEAD", "/?device=1")) === 200, "the page after enrolling again");

  const calls = await readFile(log, "utf8");
  assert.doesNotMatch(calls, /reverse --(list|remove)/);
  assert.ok(!calls.includes(key), "the key never appears on an adb command line");
  const { stdout, stderr } = service.logs();
  assert.ok(!stdout.includes(key) && !stderr.includes(key), "the key never appears in the service log");
});

test("a forgotten Car Thing loses control at once while another keeps it", { skip: process.platform !== "linux" }, async (t) => {
  const bin = await mkdtemp(join(tmpdir(), "tuxthing-adb-"));
  t.after(() => rm(bin, { recursive: true, force: true }));
  await writeFile(join(bin, "adb"), FAKE_ADB);
  await chmod(join(bin, "adb"), 0o755);
  const keys = { SB1: randomBytes(32).toString("hex"), SB2: randomBytes(32).toString("hex") };
  const service = await startService(t, {
    args: [],
    config: "[device]\nauto_repair = false\n",
    macros: '[macros.1]\ncommand = "echo ran >> one"\n\n[macros.3]\ncommand = "echo ran >> three"\n',
    path: () => bin,
    env: { ADB_LOG: join(bin, "adb.log"), ADB_ROOT: bin },
    prepare: async (home) => {
      const state = join(home, "state", "tuxthing");
      await mkdir(state, { recursive: true, mode: 0o700 });
      await writeFile(join(state, "enrolled-devices.json"), JSON.stringify({ version: 2, serials: ["SB1", "SB2"], keys }));
    },
  });
  await waitForFile(service.socket);
  await eventually(async () => (await getJson(`${service.base}/status`)).enrolled.length === 2, "enrolled");
  const open = async (key) => {
    const socket = await rawDeviceSocket(service, "127.0.0.1:8780");
    socket.send({ type: "hello", device: true, key });
    return socket;
  };
  const forgotten = await open(keys.SB1);
  const kept = await open(keys.SB2);
  forgotten.send({ type: "macro", slot: 1 });
  await waitForFile(join(service.home, "one"));

  assert.equal((await adminCall(service.socket, "device.forget", { serial: "SB1" })).ok, true);
  forgotten.send({ type: "macro", slot: 3 });
  await eventually(() => forgotten.closed(), "the forgotten page's socket closing");
  const again = await open(keys.SB1);
  again.send({ type: "macro", slot: 3 });
  await eventually(() => again.closed(), "the refused reconnection");
  assert.equal(again.received(), 0, "no titles or state for it either");
  await assert.rejects(stat(join(service.home, "three")));
  assert.equal(kept.closed(), false);
  kept.send({ type: "macro", slot: 3 });
  await waitForFile(join(service.home, "three"));
  kept.close();
});
