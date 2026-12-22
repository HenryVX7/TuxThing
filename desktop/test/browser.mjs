import { spawn } from "node:child_process";
import { accessSync, constants } from "node:fs";
import { mkdtemp, readFile, rm } from "node:fs/promises";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { extname, join, resolve } from "node:path";

const DESKTOP = resolve(import.meta.dirname, "..");
const DIST = process.env.TUXTHING_UI_DIST ?? join(DESKTOP, "dist");
const BROWSERS = ["google-chrome-stable", "google-chrome", "chromium", "chromium-browser"];
const TYPES = { ".html": "text/html", ".js": "text/javascript", ".css": "text/css", ".woff": "font/woff", ".woff2": "font/woff2" };
const KEYS = {
  Tab: ["Tab", 9],
  Enter: ["Enter", 13, "\r"],
  Escape: ["Escape", 27],
  Space: [" ", 32, " "],
  ArrowRight: ["ArrowRight", 39],
  ArrowLeft: ["ArrowLeft", 37],
};
const WAIT_MS = 5_000;

function installed(name) {
  if (name.includes("/")) return name;
  for (const dir of (process.env.PATH ?? "").split(":")) {
    try {
      accessSync(join(dir, name), constants.X_OK);
      return join(dir, name);
    } catch {}
  }
  return null;
}

async function serve() {
  const { app } = JSON.parse(await readFile(join(DESKTOP, "src-tauri/tauri.conf.json"), "utf8"));
  const server = createServer(async (request, response) => {
    const path = new URL(request.url, "http://localhost").pathname;
    if (path === "/favicon.ico") return response.writeHead(204).end();
    try {
      const body = await readFile(join(DIST, path === "/" ? "index.html" : path));
      response.writeHead(200, { "content-type": TYPES[extname(path)] ?? "text/html", "content-security-policy": app.security.csp });
      response.end(body);
    } catch {
      response.writeHead(404).end();
    }
  });
  await new Promise((done) => server.listen(0, "127.0.0.1", done));
  const [{ width, height }] = app.windows;
  return { server, url: `http://127.0.0.1:${server.address().port}/`, width, height };
}

async function launch() {
  const program = [process.env.TUXTHING_BROWSER, ...BROWSERS].filter(Boolean).map(installed).find(Boolean);
  if (!program) throw new Error("No Chrome or Chromium found; set TUXTHING_BROWSER to one");
  const profile = await mkdtemp(join(tmpdir(), "tuxthing-ui-"));
  const child = spawn(
    program,
    [
      "--headless=new",
      "--remote-debugging-port=0",
      `--user-data-dir=${profile}`,
      "--no-first-run",
      "--disable-dev-shm-usage",
      ...(process.env.TUXTHING_BROWSER_ARGS ?? "").split(" ").filter(Boolean),
      "about:blank",
    ],
    { stdio: ["ignore", "ignore", "pipe"] },
  );
  const exited = new Promise((done) => child.once("exit", done));
  const endpoint = await new Promise((found, failed) => {
    let text = "";
    child.stderr.on("data", (chunk) => {
      text += chunk;
      const match = /DevTools listening on (ws:\S+)/.exec(text);
      if (match) found(match[1]);
    });
    child.once("error", failed);
    child.once("exit", () => failed(new Error(`The browser did not start: ${text}`)));
  });
  return {
    endpoint,
    async close() {
      child.kill();
      await exited;
      await rm(profile, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 });
    },
  };
}

async function connect(endpoint) {
  const socket = new WebSocket(endpoint);
  await new Promise((open, failed) => {
    socket.onopen = open;
    socket.onerror = () => failed(new Error("Could not reach the browser"));
  });
  const waiting = new Map();
  const listeners = new Set();
  let last = 0;
  socket.onmessage = ({ data }) => {
    const message = JSON.parse(data);
    if (message.id) {
      const { done, failed } = waiting.get(message.id);
      waiting.delete(message.id);
      if (message.error) failed(new Error(message.error.message));
      else done(message.result);
    } else {
      for (const listener of listeners) listener(message);
    }
  };
  return {
    listeners,
    close: () => socket.close(),
    send: (method, params = {}, sessionId) =>
      new Promise((done, failed) => {
        waiting.set(++last, { done, failed });
        socket.send(JSON.stringify({ id: last, method, params, sessionId }));
      }),
  };
}

function bridge(speed) {
  const waiting = new Map();
  let last = 0;
  window.__TAURI_INTERNALS__ = {
    invoke: (command, args) =>
      new Promise((done, failed) => {
        waiting.set(++last, { done, failed });
        window.toBackend(JSON.stringify({ id: last, command, args }));
      }),
  };
  window.fromBackend = (id, ok, value) => {
    const { done, failed } = waiting.get(id) ?? {};
    waiting.delete(id);
    (ok ? done : failed)?.(value);
  };
  const { setTimeout, setInterval } = window;
  window.setTimeout = (act, delay) => setTimeout(act, delay / speed);
  window.setInterval = (act, delay) => setInterval(act, delay / speed);
}

export async function startBrowser() {
  const site = await serve();
  const browser = await launch();
  const devtools = await connect(browser.endpoint);

  async function open(backend, { speed = 20, dark = false, calm = false, width = site.width, height = site.height } = {}) {
    const { browserContextId } = await devtools.send("Target.createBrowserContext");
    const { targetId } = await devtools.send("Target.createTarget", { url: "about:blank", browserContextId });
    const { sessionId } = await devtools.send("Target.attachToTarget", { targetId, flatten: true });
    const send = (method, params) => devtools.send(method, params, sessionId);
    const problems = [];
    const listener = async (message) => {
      if (message.sessionId !== sessionId) return;
      if (message.method === "Runtime.exceptionThrown") problems.push(message.params.exceptionDetails.exception?.description ?? message.params.exceptionDetails.text);
      if (message.method === "Log.entryAdded" && message.params.entry.level === "error") problems.push(message.params.entry.text);
      if (message.method !== "Runtime.bindingCalled") return;
      const { id, command, args } = JSON.parse(message.params.payload);
      const reply = await backend.answer(command, args).then(
        (value) => [id, true, value ?? null],
        (error) => [id, false, error],
      );
      await send("Runtime.evaluate", {
        expression: `window.fromBackend?.(...${JSON.stringify(reply)})`,
        contextId: message.params.executionContextId,
      }).catch(() => {});
    };
    devtools.listeners.add(listener);
    await send("Runtime.enable");
    await send("Log.enable");
    await send("Page.enable");
    await send("Runtime.addBinding", { name: "toBackend" });
    await send("Page.addScriptToEvaluateOnNewDocument", { source: `(${bridge})(${speed})` });
    await send("Emulation.setDeviceMetricsOverride", { width, height, deviceScaleFactor: 2, mobile: false });
    await send("Emulation.setFocusEmulationEnabled", { enabled: true });
    await send("Emulation.setEmulatedMedia", { features: [{ name: "prefers-color-scheme", value: dark ? "dark" : "light" }, { name: "prefers-reduced-motion", value: calm ? "reduce" : "no-preference" }] });

    const page = {
      problems,
      async run(act, ...args) {
        const { result, exceptionDetails } = await send("Runtime.evaluate", {
          expression: `(${act})(...${JSON.stringify(args)})`,
          awaitPromise: true,
          returnByValue: true,
        });
        if (exceptionDetails) throw new Error(exceptionDetails.exception?.description ?? exceptionDetails.text);
        return result.value;
      },
      async until(what, act, ...args) {
        const deadline = Date.now() + WAIT_MS;
        while (Date.now() < deadline) {
          if (await page.run(act, ...args)) return;
          await new Promise((next) => setTimeout(next, 20));
        }
        throw new Error(`Never happened: ${what}. The page says:\n${await page.text()}`);
      },
      text: () => page.run(() => document.body.innerText),
      note: () => page.run(() => document.querySelector(".note")?.textContent),
      says: (text) => page.until(`"${text}" shows`, (text) => document.body.innerText.includes(text), text),
      silent: (text) => page.until(`"${text}" goes`, (text) => !document.body.innerText.includes(text), text),
      focused: () =>
        page.run(() => {
          const { activeElement: held } = document;
          return held === document.body ? null : (held.getAttribute("aria-label") ?? held.innerText?.trim()) || held.id;
        }),
      async load() {
        const loaded = new Promise((done) => {
          const once = (message) => {
            if (message.sessionId !== sessionId || message.method !== "Page.loadEventFired") return;
            devtools.listeners.delete(once);
            done();
          };
          devtools.listeners.add(once);
        });
        await send("Page.navigate", { url: site.url });
        await loaded;
      },
      async key(name, text) {
        const [key, code, typed] = KEYS[name] ?? [name, name.toUpperCase().charCodeAt(0), name];
        await send("Input.dispatchKeyEvent", { type: typed ? "keyDown" : "rawKeyDown", key, code: KEYS[name] ? name : undefined, windowsVirtualKeyCode: code, text: text ?? typed });
        await send("Input.dispatchKeyEvent", { type: "keyUp", key, code: KEYS[name] ? name : undefined, windowsVirtualKeyCode: code });
      },
      async type(text) {
        await send("Input.insertText", { text });
      },
      async reach(selector, block = "center") {
        await page.until(`${selector} can be reached`, (selector) => {
          const found = document.querySelector(selector);
          return !!found && !found.matches(":disabled");
        }, selector);
        return page.run(async (selector, block) => {
          await Promise.allSettled(document.getAnimations().map((motion) => motion.finished));
          const found = document.querySelector(selector);
          found.scrollIntoView({ block });
          const box = found.getBoundingClientRect();
          return { x: box.x + box.width / 2, y: box.y + box.height / 2 };
        }, selector, block);
      },
      async point(x, y) {
        await send("Input.dispatchMouseEvent", { type: "mouseMoved", x, y });
      },
      async hover(selector, block) {
        const { x, y } = await page.reach(selector, block);
        await page.point(x, y);
      },
      async tap(selector) {
        const at = await page.reach(selector);
        await send("Input.dispatchTouchEvent", { type: "touchStart", touchPoints: [at] });
        await send("Input.dispatchTouchEvent", { type: "touchEnd", touchPoints: [] });
      },
      async click(selector) {
        const at = await page.reach(selector);
        for (const type of ["mousePressed", "mouseReleased"]) await send("Input.dispatchMouseEvent", { type, ...at, button: "left", clickCount: 1 });
      },
      async drag(selector) {
        const [from, to] = await page.run((selector) => {
          const lines = [...document.querySelector(selector).getClientRects()];
          const last = lines.at(-1);
          return [{ x: lines[0].left, y: lines[0].y + lines[0].height / 2 }, { x: last.right, y: last.y + last.height / 2 }];
        }, selector);
        await page.point(from.x, from.y);
        await send("Input.dispatchMouseEvent", { type: "mousePressed", ...from, button: "left", buttons: 1, clickCount: 1 });
        await send("Input.dispatchMouseEvent", { type: "mouseMoved", ...to, button: "left", buttons: 1 });
        await send("Input.dispatchMouseEvent", { type: "mouseReleased", ...to, button: "left", clickCount: 1 });
      },
      async press(selector, key = "Enter") {
        await page.focus(selector);
        await page.key(key);
      },
      async focus(selector) {
        await page.until(`${selector} takes focus`, (selector) => {
          const found = document.querySelector(selector);
          found?.focus();
          return !!found && document.activeElement === found;
        }, selector);
      },
      async fill(selector, text) {
        await page.focus(selector);
        await page.run((selector) => document.querySelector(selector).select(), selector);
        await page.type(text);
      },
      value: (selector) => page.run((selector) => document.querySelector(selector)?.value, selector),
      disabled: (selector) => page.run((selector) => document.querySelector(selector)?.matches(":disabled"), selector),
      async picture() {
        const { data } = await send("Page.captureScreenshot", { format: "png" });
        return Buffer.from(data, "base64");
      },
      async close() {
        devtools.listeners.delete(listener);
        await devtools.send("Target.disposeBrowserContext", { browserContextId });
      },
    };
    await page.load();
    return page;
  }

  return {
    open,
    async close() {
      devtools.close();
      await browser.close();
      site.server.close();
    },
  };
}
