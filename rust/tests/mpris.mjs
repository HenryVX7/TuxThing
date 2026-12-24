import assert from "node:assert/strict";
import { spawn, spawnSync } from "node:child_process";
import { appendFileSync, existsSync, linkSync, mkdirSync, readFileSync, renameSync, rmSync, unlinkSync, writeFileSync, writeSync, chmodSync, mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { createConnection } from "node:net";
import { join, resolve } from "node:path";
import { Bus, DBusError } from "./dbus.mjs";

const SELF = import.meta.filename;
const BINARY = process.env.TUXTHING_BINARY ?? resolve(import.meta.dirname, "..", "target", "debug", "tuxthing");
const WAIT_FACTOR = Number(process.env.TUXTHING_TEST_WAIT_FACTOR || 1);
const patient = (ms) => ms * WAIT_FACTOR;
const FAKE_STATE = "TUXTHING_FAKE_AUDIO";
const PREFIX = "org.mpris.MediaPlayer2.";
const SLOW_TOOL_MS = 1_200;
const TRACK = "/org/mpris/MediaPlayer2/Track/1";
const ICON_SVG = '<svg xmlns="http://www.w3.org/2000/svg"/>';
const LISTENING = /Listening on http:\/\/127\.0\.0\.1:(\d+)/;
const FIRST = `${PREFIX}mockplayer`;
const SECOND = `${PREFIX}notrack.instance42`;

const WORDY = `${PREFIX}wordy`;
const LATE_PLAYERS = {
  [WORDY]: {
    identity: "Wordy",
    status: "Playing",
    position: 0,
    previous: false,
    metadata: { "xesam:title": ["s", "t".repeat(100_000)], "xesam:artist": ["as", ["a".repeat(70_000)]] },
  },
};

const PLAYERS = {
  [FIRST]: {
    identity: "Mock Player",
    desktopEntry: "mock-desk",
    status: "Playing",
    position: 12_345_678,
    previous: true,
    metadata: {
      "mpris:trackid": ["o", TRACK],
      "mpris:length": ["x", 180_000_000],
      "xesam:title": ["s", "First Song"],
      "xesam:artist": ["as", ["A", "B"]],
      "xesam:album": ["s", "Album"],
    },
  },
  [SECOND]: {
    identity: "",
    status: "Paused",
    position: 5_000_000,
    previous: false,
    metadata: {
      "mpris:length": ["t", 60_000_000],
      "xesam:title": ["s", "Second Song"],
      "xesam:artist": ["s", "Solo"],
    },
  },
};

const pause = new Int32Array(new SharedArrayBuffer(4));
const blockFor = (ms) => Atomics.wait(pause, 0, 0, ms);
const sleep = (ms) => new Promise((done) => setTimeout(done, ms));

function alive(pid) {
  try {
    const stat = readFileSync(`/proc/${pid}/stat`, "utf8");
    return stat.slice(stat.lastIndexOf(")") + 2).split(" ")[0] !== "Z";
  } catch {
    return false;
  }
}

function childPids(pid) {
  try {
    return readFileSync(`/proc/${pid}/task/${pid}/children`, "utf8").split(/\s+/).filter(Boolean).map(Number);
  } catch {
    return [];
  }
}

function claimed(mine, lock) {
  try {
    linkSync(mine, lock);
    return true;
  } catch (error) {
    if (error.code !== "EEXIST") throw error;
  }
  try {
    if (!alive(Number(readFileSync(lock, "utf8")))) rmSync(lock, { force: true });
  } catch (error) {
    if (error.code !== "ENOENT") throw error;
  }
  return false;
}

function withLock(path, action) {
  const lock = `${path}.lock`;
  const mine = `${lock}.${process.pid}`;
  writeFileSync(mine, String(process.pid));
  while (!claimed(mine, lock)) blockFor(2);
  unlinkSync(mine);
  try {
    return action();
  } finally {
    unlinkSync(lock);
  }
}

function lockedState(path, update) {
  return withLock(path, () => {
    const state = JSON.parse(readFileSync(path, "utf8"));
    if (update) {
      update(state);
      const next = `${path}.${process.pid}`;
      writeFileSync(next, JSON.stringify(state));
      renameSync(next, path);
    }
    return state;
  });
}

function subscribe(path) {
  const tell = (event) => writeSync(1, `Event ${event}\n`);
  let last = readFileSync(path, "utf8");
  for (;;) {
    blockFor(20);
    const next = readFileSync(path, "utf8");
    if (next === last) continue;
    last = next;
    if (JSON.parse(next).drop_subscribers) return 1;
    tell("'new' on client #300");
    tell("'change' on sink #1");
  }
}

function fakeAudio(tool, args) {
  const path = process.env[FAKE_STATE];
  const argv = [tool, ...args];
  appendFileSync(path.replace(/\.json$/, ".log"), JSON.stringify({ pid: process.pid, argv }) + "\n");
  if (lockedState(path).slow === argv.join(" ")) blockFor(SLOW_TOOL_MS);
  if (args.join(" ") === "subscribe" && !lockedState(path).hang) return subscribe(path);
  if (JSON.stringify(lockedState(path).hang) === JSON.stringify(argv)) {
    appendFileSync(path.replace(/\.json$/, ".hung"), `${process.pid}\n`);
    blockFor(60_000);
    return 0;
  }
  const out = [];
  const percent = (text, current) => (text.endsWith("%") ? Number(text.slice(0, -1)) : text.includes(".") ? Number(text) * 100 : current);
  const mute = (text, current) => (text === "toggle" ? !current : ["1", "yes", "true"].includes(text));
  const command = args.join(" ");
  const apply = (state) => {
    const { sink } = state;
    if (state.no_output && /sink|SINK/.test(command)) throw new Error("no output");
    const input = (index) => state.inputs.find((i) => String(i.index) === index) ?? missing(index);
    const source = (name) => state.sources.find((s) => s.name === name) ?? missing(name);
    const missing = (key) => {
      throw new Error(`no ${key}`);
    };
    const level = (volume) => ({ value: Math.round(volume * 655.36), value_percent: `${volume}%` });
    if (tool === "wpctl" && command === "get-volume @DEFAULT_AUDIO_SINK@") {
      out.push(`Volume: ${(sink.volume / 100).toFixed(2)}${sink.mute ? " [MUTED]" : ""}`);
    } else if (tool === "wpctl" && args[0] === "set-volume" && args[1] === "@DEFAULT_AUDIO_SINK@" && args.length === 3) {
      sink.volume = percent(args[2], sink.volume);
    } else if (tool === "wpctl" && args[0] === "set-mute" && args[1] === "@DEFAULT_AUDIO_SINK@" && args.length === 3) {
      sink.mute = mute(args[2], sink.mute);
    } else if (tool === "pactl" && command === "get-sink-volume @DEFAULT_SINK@") {
      const v = Math.round(sink.volume);
      out.push(`Volume: front-left: ${v * 655} /  ${v}% / 0.00 dB`);
    } else if (tool === "pactl" && command === "get-sink-mute @DEFAULT_SINK@") {
      out.push(sink.mute ? "Mute: yes" : "Mute: no");
    } else if (tool === "pactl" && command === "-f json list sink-inputs") {
      if (state.failures > 0) {
        state.failures -= 1;
        return 1;
      }
      out.push(
        JSON.stringify(
          state.inputs.map((i) => ({
            index: i.index,
            corked: i.corked,
            mute: i.mute,
            volume: { "front-left": level(i.volume), "front-right": level(i.volume) },
            properties: i.properties,
          })),
        ),
      );
    } else if (tool === "pactl" && args[0] === "set-sink-input-volume" && args.length === 3) {
      const target = input(args[1]);
      target.volume = Math.round(percent(args[2], target.volume));
    } else if (tool === "pactl" && args[0] === "set-sink-input-mute" && args.length === 3) {
      const target = input(args[1]);
      target.mute = mute(args[2], target.mute);
    } else if (tool === "pactl" && command === "get-default-source") {
      out.push(state.default_source);
    } else if (tool === "pactl" && command === "-f json list sources") {
      out.push(JSON.stringify(state.sources));
    } else if (tool === "pactl" && args[0] === "get-source-mute" && args.length === 2) {
      out.push(source(args[1]).mute ? "Mute: yes" : "Mute: no");
    } else if (tool === "pactl" && args[0] === "set-source-mute" && args.length === 3) {
      const target = source(args[1]);
      target.mute = mute(args[2], target.mute);
    } else {
      process.stderr.write(`fake ${tool}: unsupported ${JSON.stringify(args)}\n`);
      return 2;
    }
    return 0;
  };
  let code;
  try {
    lockedState(path, (state) => {
      code = apply(state);
    });
  } catch (error) {
    process.stderr.write(`fake ${tool}: ${error.message}\n`);
    return 1;
  }
  if (code === 0) process.stdout.write(out.join("\n") + "\n");
  return code;
}

async function mockPlayer(name, logPath) {
  const spec = PLAYERS[name] ?? LATE_PLAYERS[name];
  const player = { status: spec.status, position: spec.position };
  const record = (member, ...args) => appendFileSync(logPath, JSON.stringify({ player: name, member, args }) + "\n");
  const properties = {
    "org.mpris.MediaPlayer2": () => ({
      Identity: ["s", spec.identity],
      DesktopEntry: ["s", spec.desktopEntry ?? ""],
    }),
    "org.mpris.MediaPlayer2.Player": () => ({
      PlaybackStatus: ["s", player.status],
      Metadata: ["a{sv}", spec.metadata],
      Position: ["x", player.position],
      Rate: ["d", 1.0],
      CanSeek: ["b", true],
      CanGoNext: ["b", true],
      CanGoPrevious: ["b", spec.previous],
      CanPlay: ["b", true],
      CanPause: ["b", true],
      CanControl: ["b", true],
    }),
  };
  const methods = {
    Raise: () => record("Raise"),
    PlayPause: () => {
      record("PlayPause");
      player.status = player.status === "Playing" ? "Paused" : "Playing";
    },
    Next: () => record("Next"),
    Previous: () => record("Previous"),
    Seek: (offset) => {
      record("Seek", offset);
      player.position = Math.max(0, player.position + offset);
    },
    SetPosition: (track, position) => {
      record("SetPosition", track, position);
      player.position = position;
    },
  };
  const bus = await Bus.connect();
  bus.export("/org/mpris/MediaPlayer2", (message) => {
    if (message.interface === "org.freedesktop.DBus.Properties") {
      const all = properties[message.body[0]];
      if (!all) throw new DBusError("org.freedesktop.DBus.Error.UnknownInterface", message.body[0]);
      if (message.member === "GetAll") appendFileSync(`${logPath}.reads`, ".");
      if (message.member === "GetAll") return { signature: "a{sv}", body: [all()] };
      if (message.member === "Get") return { signature: "v", body: [all()[message.body[1]]] };
    }
    if (message.interface === "org.freedesktop.DBus.Peer" && message.member === "Ping") return {};
    const method = methods[message.member];
    if (!method) throw new DBusError("org.freedesktop.DBus.Error.UnknownMethod", `${message.interface}.${message.member}`);
    method(...message.body);
    return {};
  });
  await bus.requestName(name);
  process.stdout.write("ready\n");
  await bus.closed;
}

function initialAudio(pids) {
  return {
    hang: null,
    slow: null,
    noise: 0,
    no_output: false,
    failures: 0,
    drop_subscribers: false,
    sink: { volume: 50, mute: false },
    inputs: [
      {
        index: 7,
        corked: false,
        mute: false,
        volume: 33,
        properties: { "application.name": "Something Else", "application.process.id": String(pids[FIRST]) },
      },
      {
        index: 9,
        corked: false,
        mute: false,
        volume: 70,
        properties: { "application.name": "notrack", "application.process.id": "1" },
      },
    ],
    default_source: "alsa_input.usb",
    sources: [
      {
        name: "alsa_output.speakers.monitor",
        description: "Monitor of Speakers",
        mute: false,
        monitor_of_sink: "alsa_output.speakers",
        properties: { "device.class": "monitor" },
      },
      {
        name: "alsa_input.usb",
        description: "USB Audio",
        mute: false,
        monitor_of_sink: "n/a",
        properties: { "node.nick": "Desk Mic", "device.class": "sound" },
      },
      {
        name: "bluez_input.headset",
        description: "Headset",
        mute: true,
        monitor_of_sink: "n/a",
        properties: { "device.product.name": "WH-1000XM4", "device.class": "sound" },
      },
    ],
  };
}

function readLines(path) {
  return existsSync(path)
    ? readFileSync(path, "utf8")
        .split("\n")
        .filter(Boolean)
        .map((line) => JSON.parse(line))
    : [];
}

async function until(label, check, ms = 8_000) {
  const deadline = Date.now() + patient(ms);
  for (;;) {
    const found = await check();
    if (found) return found;
    if (Date.now() > deadline) throw new Error(`timed out waiting for ${label}`);
    await sleep(50);
  }
}

function startDbus() {
  const daemon = spawn("dbus-daemon", ["--session", "--nofork", "--print-address=1"], { stdio: ["ignore", "pipe", "inherit"] });
  return new Promise((done, fail) => {
    let text = "";
    daemon.once("error", fail);
    daemon.stdout.setEncoding("utf8").on("data", (chunk) => {
      text += chunk;
      if (text.includes("\n")) done({ daemon, address: text.trim() });
    });
  });
}

class Client {
  constructor(socket) {
    this.socket = socket;
    this.state = null;
    this.history = [];
    this.toasts = [];
    socket.addEventListener("message", (event) => {
      const data = JSON.parse(event.data);
      if (data.type === "state") {
        this.state = data;
        this.history.push(data);
      } else if (data.type === "toast") this.toasts.push(data.text);
    });
  }

  static async open(port) {
    const socket = new WebSocket(`ws://127.0.0.1:${port}/ws`);
    await new Promise((done, fail) => {
      socket.addEventListener("open", done, { once: true });
      socket.addEventListener("error", () => fail(new Error("websocket failed to open")), { once: true });
    });
    return new Client(socket);
  }

  send(message) {
    this.socket.send(JSON.stringify(message));
  }

  async until(label, predicate, ms = 10_000) {
    const deadline = Date.now() + patient(ms);
    for (;;) {
      if (this.state !== null) {
        try {
          if (predicate(this.state)) return this.state;
        } catch (error) {
          if (!(error instanceof TypeError)) throw error;
        }
      }
      if (Date.now() > deadline) throw new Error(`timed out waiting for ${label}; last state: ${JSON.stringify(this.state)}`);
      await sleep(50);
    }
  }

  close() {
    this.socket.close();
  }
}

class Harness {
  constructor(t, root, address) {
    this.t = t;
    this.root = root;
    this.address = address;
    this.fakeBin = join(root, "bin");
    this.statePath = join(root, "audio.json");
    this.callsPath = join(root, "players.log");
    this.children = [];
    this.players = {};
    this.services = [];
  }

  ok(text) {
    this.t.diagnostic(`ok  ${text}`);
  }

  env() {
    const runtime = join(this.root, "runtime");
    mkdirSync(runtime, { mode: 0o700, recursive: true });
    return {
      PATH: this.fakeBin,
      HOME: this.root,
      XDG_RUNTIME_DIR: runtime,
      XDG_CONFIG_HOME: join(this.root, "config"),
      XDG_STATE_HOME: join(this.root, "state"),
      XDG_DATA_HOME: join(this.root, "data"),
      XDG_DATA_DIRS: join(this.root, "share"),
      PULSE_SERVER: `unix:${this.root}/no-pulse`,
      PIPEWIRE_REMOTE: join(this.root, "no-pipewire"),
      DBUS_SESSION_BUS_ADDRESS: this.address,
      [FAKE_STATE]: this.statePath,
      RUST_BACKTRACE: "1",
    };
  }

  installFakes() {
    const apps = join(this.root, "share", "applications");
    mkdirSync(apps, { recursive: true });
    writeFileSync(join(apps, "mock-desk.desktop"), "[Desktop Entry]\nName=Mock\nIcon=mock-icon\n");
    const icons = join(this.root, "data", "icons", "hicolor", "scalable", "apps");
    mkdirSync(icons, { recursive: true });
    writeFileSync(join(icons, "mock-icon.svg"), ICON_SVG);
    mkdirSync(this.fakeBin);
    for (const tool of ["pactl", "wpctl"]) {
      const script = join(this.fakeBin, tool);
      writeFileSync(script, `#!/bin/sh\nexec '${process.execPath}' '${SELF}' --fake-audio "\${0##*/}" "$@"\n`);
      chmodSync(script, 0o755);
    }
  }

  audioCalls() {
    return readLines(join(this.root, "audio.log"));
  }

  audioArgv() {
    return this.audioCalls().map((call) => call.argv);
  }

  playerReads() {
    return readFileSync(`${this.callsPath}.reads`, "utf8").length;
  }

  readsFrom(start, count) {
    return until(`${count} player reads`, () => this.playerReads() >= start + count, 20_000);
  }

  async quietAudio(reads = 12) {
    for (let i = 0; i < 6; i += 1) {
      const calls = this.audioCalls().length;
      await this.readsFrom(this.playerReads(), reads);
      if (this.audioCalls().length === calls) return calls;
    }
    throw new Error("the audio tools keep running with nobody connected");
  }

  playerCalls() {
    return readLines(this.callsPath);
  }

  waitCall(label, predicate) {
    return until(label, () => this.playerCalls().filter(predicate).at(-1));
  }

  track(child) {
    this.children.push(child);
    child.exited = new Promise((done) => child.once("exit", (code, signal) => done(code ?? signal)));
    return child;
  }

  async startPlayer(name) {
    const child = this.track(
      spawn(process.execPath, [SELF, "--player", name, this.callsPath], {
        env: { ...process.env, DBUS_SESSION_BUS_ADDRESS: this.address },
        stdio: ["ignore", "pipe", "inherit"],
      }),
    );
    this.players[name] = child;
    let text = "";
    await new Promise((done, fail) => {
      const timer = setTimeout(() => fail(new Error(`player ${name} failed to start`)), patient(10_000));
      child.stdout.setEncoding("utf8").on("data", (chunk) => {
        text += chunk;
        if (text.includes("ready\n")) {
          clearTimeout(timer);
          done();
        }
      });
    });
    return child.pid;
  }

  async startService(...flags) {
    const service = { stdout: "", stderr: "" };
    const child = this.track(spawn(BINARY, [...flags, "--port", "0"], { env: this.env(), stdio: ["ignore", "pipe", "pipe"] }));
    service.child = child;
    this.services.push(service);
    child.stderr.setEncoding("utf8").on("data", (chunk) => {
      service.stderr += chunk;
    });
    service.port = await new Promise((done, fail) => {
      const timer = setTimeout(() => fail(new Error(`no listening line:\n${service.stdout}`)), patient(15_000));
      child.once("exit", (code) => fail(new Error(`service exited early (${code})`)));
      child.stdout.setEncoding("utf8").on("data", (chunk) => {
        service.stdout += chunk;
        const match = LISTENING.exec(service.stdout);
        if (match) {
          clearTimeout(timer);
          done(Number(match[1]));
        }
      });
    });
    return service;
  }

  async interrupt(service) {
    service.child.kill("SIGINT");
    const code = await Promise.race([service.child.exited, sleep(patient(10_000)).then(() => "timeout")]);
    assert.equal(code, 0, `service exited with ${code}`);
  }

  async admin(op, args = null) {
    const socket = createConnection(join(this.root, "runtime", "tuxthing", "admin.sock"));
    socket.setEncoding("utf8");
    socket.write(JSON.stringify({ id: 1, op, args }) + "\n");
    const reply = await new Promise((done, fail) => {
      let text = "";
      const timer = setTimeout(() => fail(new Error(`admin ${op} timed out`)), patient(10_000));
      socket.on("data", (chunk) => {
        text += chunk;
        if (!text.includes("\n")) return;
        clearTimeout(timer);
        done(JSON.parse(text.slice(0, text.indexOf("\n"))));
      });
      socket.on("error", fail);
    });
    socket.end();
    assert.ok(reply.ok, JSON.stringify(reply));
    return reply.result;
  }

  async waitForHung() {
    const hung = join(this.root, "audio.hung");
    const text = await until("hung fake audio call", () => existsSync(hung) && readFileSync(hung, "utf8").trim(), 20_000);
    return Number(text.split("\n")[0]);
  }

  cleanup() {
    for (const child of this.children) {
      if (child.exitCode === null && child.signalCode === null) child.kill("SIGKILL");
    }
    const hung = join(this.root, "audio.hung");
    if (existsSync(hung)) {
      for (const pid of readFileSync(hung, "utf8").split(/\s+/).filter(Boolean).map(Number)) {
        if (alive(pid)) process.kill(pid, "SIGKILL");
      }
    }
  }
}

async function scenario(h) {
  const bus = await Bus.connect(h.address);
  const names = await bus.listNames();
  bus.close();
  assert.deepEqual(
    names.filter((name) => name.startsWith(PREFIX)),
    [],
    "private bus already has MPRIS players",
  );
  h.ok("private bus starts with no MPRIS players");
  h.installFakes();
  const pids = {};
  for (const name of Object.keys(PLAYERS)) pids[name] = await h.startPlayer(name);
  writeFileSync(h.statePath, JSON.stringify(initialAudio(pids)));

  const service = await h.startService();
  const base = `http://127.0.0.1:${service.port}`;
  h.ok(`service listening on 127.0.0.1:${service.port}, PATH holds only fake pactl/wpctl`);
  const status = await (await fetch(`${base}/status`)).json();
  assert.equal(status.mode, "native", JSON.stringify(status));
  assert.equal(status.control, true, JSON.stringify(status));

  await until("the first audio read", () => h.audioCalls().length > 0);
  const unheard = await h.quietAudio();
  await h.readsFrom(h.playerReads(), 12);
  assert.equal(h.audioCalls().length, unheard, "audio read with nobody connected");
  h.ok(`no audio tool runs while nobody is connected (${unheard} calls at the start)`);
  lockedState(h.statePath, (st) => {
    st.inputs[0].volume = 40;
  });

  const c = await Client.open(service.port);
  let s = await c.until(
    "first player with stream volume and mic",
    (s) => s.audioAvailable && s.player.id === FIRST && s.volume.target === "player" && s.mic.present,
  );
  const p = s.player;
  assert.deepEqual([p.name, p.title, p.artist, p.album], ["Mock Player", "First Song", "A, B", "Album"]);
  assert.deepEqual([p.lengthMs, p.status, p.canSeek, p.canGoPrevious, p.canPlayPause], [180_000, "Playing", true, true, true]);
  assert.ok(p.positionMs >= 12_345 && p.positionMs <= 12_346, JSON.stringify(p));
  assert.deepEqual(new Set(s.players.map((x) => x.id)), new Set(Object.keys(PLAYERS)));
  assert.equal(Object.fromEntries(s.players.map((x) => [x.id, x.name]))[SECOND], "notrack");
  assert.deepEqual([s.volume.level, s.volume.muted, s.volume.playerId], [40, false, FIRST]);
  assert.deepEqual(s.mic, { present: true, muted: false, name: "Desk Mic" });
  assert.deepEqual(c.history.filter((s) => s.audioAvailable && s.volume.level !== 40), [], "a level from before the page was sent as known");
  h.ok("metadata, Identity fallback, pid-matched stream volume and default mic read correctly");

  const icon = `/icon/${FIRST}`;
  s = await c.until("player icon from DesktopEntry", (s) => s.player.iconUrl === icon);
  assert.equal(s.volume.iconUrl, icon);
  const served = await fetch(`${base}${icon}`);
  assert.equal(served.status, 200);
  assert.equal(served.headers.get("content-type"), "image/svg+xml");
  assert.equal(served.headers.get("content-security-policy"), "sandbox, frame-ancestors 'none'");
  assert.equal(await served.text(), ICON_SVG);
  assert.equal((await fetch(`${base}/icon/${SECOND}`)).status, 404);
  h.ok("DesktopEntry resolves the player and volume icon, served as svg with a sandbox CSP");

  c.send({ type: "play_pause" });
  await h.waitCall("PlayPause", (call) => call.player === FIRST && call.member === "PlayPause");
  await c.until("paused status", (s) => s.player.status === "Paused");
  c.send({ type: "next" });
  await h.waitCall("Next", (call) => call.member === "Next");
  c.send({ type: "previous" });
  await h.waitCall("Previous", (call) => call.member === "Previous");
  h.ok("play_pause/next/previous reach the selected player and status refreshes");

  c.send({ type: "seek_to", position_ms: 30_000 });
  let call = await h.waitCall("SetPosition", (call) => call.member === "SetPosition");
  assert.deepEqual(call.args, [TRACK, 30_000_000]);
  c.send({ type: "seek_to", position_ms: 10 ** 12 });
  call = await h.waitCall("clamped SetPosition", (call) => call.member === "SetPosition" && call.args[1] !== 30_000_000);
  assert.deepEqual(call.args, [TRACK, 180_000_000]);
  await c.until("position after seek", (s) => s.player.positionMs === 180_000);
  h.ok("seek_to uses SetPosition(trackid, us) and clamps to track length");

  c.send({ type: "volume_step", id: 5, steps: 3 });
  await c.until("stream volume 46", (s) => s.volumeAck === 5 && s.volume.level === 46);
  assert.ok(h.audioArgv().some((a) => a.join(" ") === "pactl set-sink-input-volume 7 46%"));
  c.send({ type: "mute_toggle" });
  await c.until("stream muted", (s) => s.volume.muted);
  c.send({ type: "volume_step", id: 6, steps: 1 });
  await c.until("unmuted by step up", (s) => s.volumeAck === 6 && !s.volume.muted && s.volume.level === 48);
  let argv = h.audioArgv().map((a) => a.join(" "));
  assert.ok(argv.includes("pactl set-sink-input-mute 7 1") && argv.includes("pactl set-sink-input-mute 7 0"), argv.join("\n"));
  assert.ok(!h.audioArgv().some((a) => a[1].startsWith("set-sink-input") && a[2] === "9"), "touched another player's stream");
  h.ok("volume_step/mute_toggle target only the player's own sink-input and ack the step id");

  const spinner = await Client.open(service.port);
  const setsBefore = h.audioArgv().filter((a) => a[1] === "set-sink-input-volume").length;
  for (let id = 1; id <= 60; id += 1) spinner.send({ type: "volume_step", id, steps: id <= 40 ? -1 : 1 });
  await spinner.until("the whole spin applied", (s) => s.volumeAck === 60 && s.volume.level === 40);
  const sets = h.audioArgv().filter((a) => a[1] === "set-sink-input-volume").length - setsBefore;
  assert.ok(sets <= 10, `${sets} volume changes for one spin`);
  assert.deepEqual(spinner.toasts, []);
  assert.ok(spinner.history.every((s) => s.volumeAck <= 60) && c.history.every((s) => s.volumeAck <= 6));
  spinner.send({ type: "volume_step", id: 61, steps: 4 });
  await c.until("back at 48", (s) => s.volume.level === 48);
  spinner.close();
  h.ok(`a fast spin of 60 steps is ${sets} volume changes, lands where single steps would and drops none`);

  const beforeFailures = c.history.length;
  lockedState(h.statePath, (st) => {
    st.failures = 2;
  });
  await until("two failed stream lists", () => lockedState(h.statePath).failures === 0);
  lockedState(h.statePath, (st) => {
    st.inputs[0].volume = 47;
  });
  await c.until("the level after the failed reads", (s) => s.volume.level === 47);
  const during = c.history.slice(beforeFailures).map((s) => `${s.volume.target} ${s.volume.level} ${s.audioAvailable} ${s.mic.present}`);
  assert.deepEqual([...new Set(during)].filter((v) => v !== "player 48 true true"), ["player 47 true true"]);
  lockedState(h.statePath, (st) => {
    st.inputs[0].volume = 48;
  });
  await c.until("back at 48 again", (s) => s.volume.level === 48);
  h.ok("two failed volume reads show no other volume, target or microphone");

  const subscriptions = () => h.audioArgv().filter((a) => a[1] === "subscribe").length;
  assert.equal(subscriptions(), 1);
  await h.quietAudio();
  h.ok("with a page connected the audio tools run on events, not every second");
  lockedState(h.statePath, (st) => {
    st.drop_subscribers = true;
  });
  await until("a new subscription refused again", () => subscriptions() >= 2);
  lockedState(h.statePath, (st) => {
    st.drop_subscribers = false;
    st.inputs[0].volume = 45;
  });
  await c.until("a change without a subscription", (s) => s.volume.level === 45);
  await h.quietAudio();
  lockedState(h.statePath, (st) => {
    st.inputs[0].volume = 48;
  });
  await c.until("a change with the new subscription", (s) => s.volume.level === 48);
  h.ok("a subscription that ends is replaced, and changes show meanwhile");

  const roundTool = "pactl get-default-source";
  const rounds = (since) => h.audioArgv().slice(since).filter((a) => a.join(" ") === roundTool).length;
  const beforeNoise = h.audioCalls().length;
  lockedState(h.statePath, (st) => {
    st.slow = roundTool;
  });
  const noise = setInterval(() => lockedState(h.statePath, (st) => (st.noise += 1)), 50);
  await until("six slow reads during steady events", () => rounds(beforeNoise) >= 6, 30_000);
  clearInterval(noise);
  const beforeStep = h.audioCalls().length;
  c.send({ type: "volume_step", id: 7, steps: 0 });
  await c.until("a knob step after steady events", (s) => s.volumeAck === 7, 30_000);
  assert.ok(rounds(beforeStep) <= 2, `${rounds(beforeStep)} reads ran before the knob step`);
  lockedState(h.statePath, (st) => {
    st.slow = null;
  });
  h.ok("a knob step waits for at most two reads, however many events came");

  const usbToggles = () => h.audioArgv().filter((a) => a.join(" ") === "pactl set-source-mute alsa_input.usb toggle").length;
  c.send({ type: "mic_toggle" });
  await c.until("mic muted", (s) => s.mic.muted);
  c.send({ type: "mic_toggle" });
  await c.until("mic unmuted", (s) => s.mic.present && !s.mic.muted);
  assert.equal(usbToggles(), 2);
  assert.ok(!h.audioArgv().some((a) => a[1].startsWith("set-") && a.join(" ").includes("monitor")));
  h.ok("mic_toggle flips the default source twice, never a monitor");

  assert.deepEqual(await h.admin("mics"), [
    { name: "alsa_input.usb", description: "USB Audio", isDefault: true, muted: false },
    { name: "bluez_input.headset", description: "Headset", isDefault: false, muted: true },
  ]);
  h.ok("mics lists non-monitor inputs with description, default and mute");

  await h.admin("config.set", { mic: { match: "wh-1000" } });
  await c.until("pinned headset", (s) => s.mic.present && s.mic.muted && s.mic.name === "Headset");
  c.send({ type: "mic_toggle" });
  await c.until("headset unmuted", (s) => s.mic.name === "Headset" && !s.mic.muted);
  assert.ok(h.audioArgv().some((a) => a.join(" ") === "pactl set-source-mute bluez_input.headset toggle"));
  assert.equal(usbToggles(), 2);
  lockedState(h.statePath, (st) => {
    st.sources = st.sources.filter((x) => x.name !== "bluez_input.headset");
  });
  await c.until("pinned mic unplugged", (s) => !s.mic.present && s.mic.name === "wh-1000");
  let before = h.audioCalls().length;
  c.send({ type: "mic_toggle" });
  await sleep(1_500);
  assert.ok(!h.audioCalls().slice(before).some((x) => x.argv[1] === "set-source-mute"), "toggled the default instead of the pinned mic");
  await h.admin("config.set", { mic: { match: "" } });
  await c.until("default mic again", (s) => s.mic.present && !s.mic.muted && s.mic.name === "Desk Mic");
  h.ok("mic.match pins an input by product name live; a missing pinned mic is never swapped for the default");

  await h.admin("config.set", { knob: { target: "system" } });
  await c.until("system target with a stream present", (s) => s.volume.target === "system" && s.volume.level === 50);
  c.send({ type: "volume_step", id: 8, steps: 1 });
  await c.until("system 52", (s) => s.volumeAck === 8 && s.volume.level === 52);
  assert.ok(h.audioArgv().some((a) => a.join(" ") === "wpctl set-volume @DEFAULT_AUDIO_SINK@ 52%"));
  lockedState(h.statePath, (st) => {
    st.sink.volume = 50;
  });
  await h.admin("config.set", { knob: { target: "player" } });
  await c.until("player target again", (s) => s.volume.target === "player" && s.volume.level === 48);
  h.ok("knob.target system steps the default sink though the player has a stream, and switches back live");

  c.send({ type: "mic_toggle" });
  await c.until("mic muted before the player change", (s) => s.mic.muted);
  const beforeCycle = c.history.length;
  c.send({ type: "cycle_player" });
  s = await c.until("second player pinned", (s) => s.player.id === SECOND && s.volume.playerId === SECOND);
  assert.equal(s.pinned, SECOND);
  assert.ok(c.history.slice(beforeCycle).some((x) => !x.audioAvailable), "no state between the players' volumes");
  assert.deepEqual(c.history.slice(beforeCycle).filter((x) => !x.mic.present || !x.mic.muted || x.mic.name !== "Desk Mic"), []);
  c.send({ type: "mic_toggle" });
  await c.until("mic unmuted after the player change", (s) => s.mic.present && !s.mic.muted);
  const volumes = (since) => new Set(c.history.slice(since).map(({ volume: v }) => `${v.target} ${v.playerId} ${v.level}`));
  assert.deepEqual([...volumes(beforeCycle)], [`player ${FIRST} 48`, `player ${SECOND} 70`]);
  h.ok("the mic and volume states stay put while the player changes");
  assert.equal(s.volume.level, 70);
  assert.equal(s.player.lengthMs, 60_000);
  assert.equal(s.player.artist, "Solo");
  c.send({ type: "seek_to", position_ms: 20_000 });
  call = await h.waitCall("relative Seek", (call) => call.player === SECOND && call.member === "Seek");
  assert.deepEqual(call.args, [15_000_000]);
  h.ok("cycle pins the second player; name-matched stream; relative Seek without trackid");

  const beforeStall = c.history.length;
  h.players[SECOND].kill("SIGSTOP");
  await sleep(3_200);
  h.players[SECOND].kill("SIGCONT");
  await sleep(1_500);
  assert.deepEqual(c.history.slice(beforeStall).filter((x) => x.pinned !== SECOND || x.player.id !== SECOND), []);
  h.ok("a player that misses a read stays pinned");

  const beforeLeaving = c.history.length;
  h.players[SECOND].kill("SIGTERM");
  await h.players[SECOND].exited;
  await c.until("pin cleared when player leaves", (s) => s.player.id === FIRST && s.pinned === null && s.players.length === 1);
  lockedState(h.statePath, (st) => {
    st.inputs = [];
  });
  await c.until("system volume via wpctl", (s) => s.volume.target === "system" && s.volume.level === 50);
  assert.deepEqual(
    [...volumes(beforeLeaving)].filter((v) => ![`player ${SECOND} 70`, `player ${FIRST} 48`, "system null 50"].includes(v)),
    [],
    "a closing player showed a volume nobody has",
  );
  c.send({ type: "volume_step", id: 9, steps: -5 });
  await c.until("system volume 40", (s) => s.volumeAck === 9 && s.volume.level === 40);
  assert.ok(h.audioArgv().some((a) => a.join(" ") === "wpctl set-volume @DEFAULT_AUDIO_SINK@ 40%"));
  h.ok("vanished player unpins; without a stream, volume falls back to the wpctl default sink");

  const beforeSilence = c.history.length;
  lockedState(h.statePath, (st) => {
    st.no_output = true;
  });
  await c.until("volume unknown", (s) => !s.audioAvailable);
  const shown = c.history.slice(beforeSilence).map((s) => `${s.volume.target} ${s.volume.level} ${s.mic.name} ${s.mic.present}`);
  assert.deepEqual([...new Set(shown)], ["system 40 Desk Mic true"], "an unknown volume keeps the last values");
  const togglesBefore = usbToggles();
  c.send({ type: "mic_toggle" });
  await c.until("mic muted without a readable output", (s) => s.mic.present && s.mic.muted);
  await sleep(1_500);
  assert.ok(c.state.mic.present && c.state.mic.muted, "the mute shows after a refresh too");
  c.send({ type: "mic_toggle" });
  await c.until("mic unmuted without a readable output", (s) => s.mic.present && !s.mic.muted);
  assert.equal(usbToggles(), togglesBefore + 2);
  lockedState(h.statePath, (st) => {
    st.no_output = false;
  });
  await c.until("output back", (s) => s.audioAvailable && s.volume.level === 40);
  h.ok("mic_toggle works and the mute shows while the output can't be read");

  lockedState(h.statePath, (st) => {
    st.default_source = "alsa_output.speakers.monitor";
  });
  await c.until("monitor default is not a mic", (s) => !s.mic.present);
  before = h.audioCalls().length;
  const seen = c.history.length;
  c.send({ type: "mic_toggle" });
  await sleep(2_500);
  assert.ok(!h.audioCalls().slice(before).some((x) => x.argv[1] === "set-source-mute"), "toggled a monitor source");
  assert.ok(
    c.history.slice(seen).every((x) => x.audioAvailable && x.volume.level === 40),
    "failed mic toggle dropped audio state",
  );
  lockedState(h.statePath, (st) => {
    st.default_source = "alsa_input.usb";
  });
  await c.until("mic back", (s) => s.mic.present);
  h.ok("a monitor as default input reports no mic; mic_toggle leaves it alone and keeps volume state");

  lockedState(h.statePath, (st) => {
    st.hang = ["pactl", "get-default-source"];
  });
  const pid = await h.waitForHung();
  const started = Date.now();
  while (alive(pid) && Date.now() - started < patient(6_000)) await sleep(50);
  assert.ok(!alive(pid), `hung pactl ${pid} still running`);
  const killedAfter = (Date.now() - started) / 1000;
  lockedState(h.statePath, (st) => {
    st.hang = null;
  });
  const presses = () => h.playerCalls().filter((x) => x.member === "PlayPause").length;
  const pressed = presses();
  c.send({ type: "play_pause" });
  await until("PlayPause after hang", () => presses() > pressed);
  h.ok(`hung pactl ${pid} was killed and reaped ${killedAfter.toFixed(1)}s after detection (timeout 2s)`);
  c.close();
  await h.quietAudio();
  h.ok("the audio tools stop once the last client has left");

  const children = childPids(service.child.pid);
  await h.interrupt(service);
  assert.deepEqual(
    children.filter((child) => alive(child)),
    [],
    "service left children running",
  );
  await sleep(500);
  const stray = h.audioCalls().filter((x) => alive(x.pid));
  assert.deepEqual(stray, [], "fake audio processes still alive");
  assert.ok(!service.stderr.includes("panicked"), service.stderr);
  h.ok(`SIGINT exits 0 with no child processes left; ${h.audioCalls().length} fake audio calls, none alive`);

  lockedState(h.statePath, (st) => {
    st.hang = ["pactl", "subscribe"];
  });
  rmSync(join(h.root, "audio.hung"));
  const readonly = await h.startService("--allow-control", "--read-only");
  await until("the volume read at the start", async () => {
    const { volume } = await (await fetch(`http://127.0.0.1:${readonly.port}/status`)).json();
    return volume.level === 40;
  });
  lockedState(h.statePath, (st) => {
    st.sink.volume = 42;
    st.slow = "wpctl get-volume @DEFAULT_AUDIO_SINK@";
  });
  const r = await Client.open(readonly.port);
  await r.until("read-only state", (s) => s.player.id === FIRST);
  assert.deepEqual([r.history[0].volume.level, r.history[0].audioAvailable], [40, false], "an old volume was sent as known");
  lockedState(h.statePath, (st) => {
    st.slow = null;
  });
  await r.until("the fresh volume", (s) => s.audioAvailable && s.volume.level === 42);
  assert.deepEqual(r.history.filter((s) => s.audioAvailable && s.volume.level !== 42), []);
  h.ok("while the first read is slow, a page gets the old volume only as unknown");
  const silentSubscription = await h.waitForHung();
  await h.quietAudio(6);
  lockedState(h.statePath, (st) => {
    st.sink.volume = 44;
  });
  await r.until("a change nobody announced", (s) => s.volume.level === 44, 20_000);
  h.ok("a subscription that never says anything is covered by a slow read");
  const playersBefore = h.playerCalls().length;
  const audioBefore = h.audioCalls().length;
  for (const type of ["play_pause", "next", "mic_toggle", "mute_toggle"]) r.send({ type });
  r.send({ type: "volume_step", id: 1, steps: 1 });
  await sleep(2_000);
  assert.equal(r.toasts.filter((text) => text === "Controls are read-only").length, 5, JSON.stringify(r.toasts));
  assert.equal(h.playerCalls().length, playersBefore);
  assert.ok(!h.audioCalls().slice(audioBefore).some((x) => x.argv[1].startsWith("set-")));
  await h.startPlayer(WORDY);
  const wordy = await r.until("the wordy player", (s) => s.player.id === WORDY);
  assert.deepEqual([wordy.player.title, wordy.player.artist], [`${"t".repeat(300)}…`, `${"a".repeat(300)}…`]);
  assert.equal((await h.admin("status")).player.id, WORDY);
  h.ok("a 100 KB title is cut, and the admin status still fits its limit");
  h.ok("with --read-only, even beside --allow-control, every command is refused and nothing is changed");

  rmSync(join(h.root, "audio.hung"));
  lockedState(h.statePath, (st) => {
    st.hang = ["pactl", "-f", "json", "list", "sources"];
  });
  const hung = await h.waitForHung();
  await h.interrupt(readonly);
  r.close();
  await sleep(500);
  assert.ok(!alive(hung), `pactl ${hung} outlived the service`);
  assert.ok(!alive(silentSubscription), "the subscription outlived the service");
  h.ok(`pactl ${hung} hanging when the service gets SIGINT dies with it`);
}

const mode = process.argv[2];
if (mode === "--player") {
  await mockPlayer(process.argv[3], process.argv[4]);
} else if (mode === "--fake-audio") {
  process.exitCode = fakeAudio(process.argv[3], process.argv.slice(4));
} else {
  const { test } = await import("node:test");
  const missing = process.platform !== "linux" || spawnSync("dbus-daemon", ["--version"]).error;
  test("MPRIS players and PipeWire tools on a private session bus", { skip: missing && "needs Linux and dbus-daemon", timeout: patient(180_000) }, async (t) => {
    const root = mkdtempSync(join(tmpdir(), "tuxthing-mpris-"));
    const { daemon, address } = await startDbus();
    const h = new Harness(t, root, address);
    t.after(() => {
      h.cleanup();
      daemon.kill("SIGKILL");
      rmSync(root, { recursive: true, force: true });
    });
    try {
      await scenario(h);
    } catch (error) {
      for (const [index, service] of h.services.entries()) t.diagnostic(`service ${index} stderr:\n${service.stderr}`);
      throw error;
    }
  });
}
