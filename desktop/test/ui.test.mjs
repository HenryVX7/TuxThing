import { after, before, test } from "node:test";
import assert from "node:assert/strict";
import { startBrowser } from "./browser.mjs";
import { Backend, OFFLINE, SERIAL, held, refused, teamList } from "./backend.mjs";

const NAME = "…A1B2";
const STEP = 'input[max="10"]';
const SLIDER = 'input[type="range"]';
const COMMAND = (slot) => `fieldset.slot:nth-of-type(${{ 1: 1, 3: 2, 4: 3 }[slot]}) .stack input`;
const labelled = (label) => `[aria-label="${label}"]`;
const DEVICE = labelled(`Car Thing ${NAME}`);

let browser;
before(async () => (browser = await startBrowser()));
after(() => browser?.close());

function check(name, changes, act, options) {
  test(name, async (t) => {
    const backend = new Backend(changes);
    const page = await browser.open(backend, options);
    t.after(() => page.close());
    await act(page, backend);
    assert.deepEqual(page.problems, []);
  });
}

async function openSettings(page, ready = "Restart") {
  await page.click("nav.bar button:last-child");
  await page.says(ready);
}

async function pass(page, polls = 2) {
  await page.run((wait) => new Promise((done) => setTimeout(done, wait)), polls * 5000);
}

async function readAgain(page, backend, op) {
  const before = backend.sent(op).length;
  for (let wait = 0; wait < 20; wait++) {
    if (backend.sent(op).length > before) return;
    await pass(page, 0.2);
  }
  assert.fail(`${op} was not read again`);
}

check("the window shows what is playing", {}, async (page) => {
  await page.says("Song");
  await page.says("Connected");
});

// ---- page motion ----

const motion = (page, selector) => page.run((selector) => getComputedStyle(document.querySelector(selector)).animationName, selector);

check("pages move in the direction they open and close", {}, async (page) => {
  await page.says("Song");
  assert.equal(await motion(page, "main"), "none");
  await page.click(".disclose");
  assert.equal(await motion(page, ".details"), "from-below");
  await page.click("nav.bar button:nth-child(2)");
  await page.says("Logs");
  assert.equal(await motion(page, "main"), "from-right");
  await page.click(labelled("Back"));
  await page.until("only the page moves", () => document.querySelector(".details") && getComputedStyle(document.querySelector("main")).animationName === "from-left");
  assert.equal(await motion(page, ".details"), "none");
  await page.click(".disclose");
  assert.equal(await motion(page, ".plate"), "from-above");
  await openSettings(page);
  assert.equal(await motion(page, "main"), "from-right");
  await page.click(labelled("Back"));
  await page.says("Song");
  assert.equal(await motion(page, "main"), "from-left");
});

check("pages do not move when reduced motion is on", {}, async (page) => {
  await openSettings(page);
  assert.equal(await motion(page, "main"), "none");
}, { calm: true });

// ---- installs ----

check("a failed install is reported after the window was closed and opened again", {}, async (page, backend) => {
  const install = held();
  backend.on["device.install"] = () => install.reply;
  await openSettings(page);
  await page.click(labelled(`Install on ${NAME}`));
  await page.says(`Installing on ${NAME}`);
  await page.load();
  await openSettings(page, `Installing on ${NAME}`);
  assert.equal(await page.disabled(labelled(`Install on ${NAME}`)), true);
  install.refuse(refused("No space left on 8550TESTA1B2"));
  await page.says(`Install failed. No space left on ${NAME}`);
  await page.silent(`Installing on ${NAME}`);
  assert.equal(await page.disabled(labelled(`Install on ${NAME}`)), false);
  assert.equal(await page.disabled(labelled(`Restart ${NAME}`)), false);
});

check("an install that ended while the window was closed is reported once", {}, async (page, backend) => {
  backend.job = { action: "uninstall", serial: SERIAL, started: Date.now(), reply: { ok: true, value: { warnings: [] } } };
  await openSettings(page);
  await page.says(`Uninstalled from ${NAME}.`);
  await page.load();
  await openSettings(page);
  assert.equal(await page.note(), "");
});

check("an install started elsewhere blocks the buttons until it ends", {}, async (page, backend) => {
  backend.status.working = backend.status.installing = [SERIAL];
  await openSettings(page, "Installing");
  assert.equal(await page.disabled(labelled(`Install on ${NAME}`)), true);
  backend.status.working = [];
  await page.says("In use");
  assert.equal(await page.disabled(labelled(`Install on ${NAME}`)), false);
});

// ---- saving ----

check("a clamped number shows the value that was saved", {}, async (page, backend) => {
  backend.config.knob.volume_step = 10;
  backend.on["config.set"] = () => ({ changed: false, warnings: [], config: backend.config });
  await openSettings(page);
  await page.fill(STEP, "50");
  await page.key("Enter");
  await page.says("Adjusted to 10");
  assert.equal(await page.value(STEP), "10");
});

check("a number that was not saved goes back to the saved one", {}, async (page, backend) => {
  backend.on["config.set"] = () => {
    throw refused("Service error: cannot save config.toml");
  };
  await openSettings(page);
  await page.fill(STEP, "7");
  await page.key("Enter");
  await page.says("Not saved.");
  await page.until("the saved step shows", (step) => document.querySelector(step).value === "5", STEP);
});

check("a switch follows what was saved", {}, async (page, backend) => {
  const LYRICS = 'input[name="lyrics"]';
  const checked = () => page.run((field) => document.querySelector(field).checked, LYRICS);
  await openSettings(page);
  await page.click(LYRICS);
  await page.says("Saved");
  assert.deepEqual(backend.sent("config.set"), [{ features: { lyrics: false } }]);
  assert.equal(await checked(), false);
  await page.press(LYRICS, "Space");
  await page.until("the switch is on again", (field) => document.querySelector(field).checked, LYRICS);
  backend.on["config.set"] = () => {
    throw refused("Service error: cannot save config.toml");
  };
  await page.click(LYRICS);
  await page.says("Not saved.");
  assert.equal(await checked(), true);
});

const CONTROLS = 'input[name="controls"]';
const SWITCHABLE = { controls: { switchable: true, stored: true, unit: false } };

check("the controls switch waits for the restart and keeps focus", SWITCHABLE, async (page, backend) => {
  const restart = held();
  backend.on.set_controls = () => restart.reply;
  const state = () => page.run((field) => {
    const { checked, ariaDisabled } = document.querySelector(field);
    return { checked, waiting: ariaDisabled === "true", focused: document.activeElement === document.querySelector(field) };
  }, CONTROLS);
  await openSettings(page);
  await page.press(CONTROLS, "Space");
  await page.says("Restarting the service…");
  await page.key("Space");
  assert.deepEqual(await state(), { checked: true, waiting: true, focused: true });
  backend.status.macros = backend.controls.stored = false;
  restart.release({ endpoint: "", status: backend.status });
  await page.says("Controls off.");
  await page.until("the switch can be used again", (field) => document.querySelector(field).ariaDisabled === "false", CONTROLS);
  assert.deepEqual(await state(), { checked: false, waiting: false, focused: true });
  assert.deepEqual(backend.sent("set_controls"), [{ allow: false }]);
});

check("a failed restart leaves the controls switch as it was", structuredClone(SWITCHABLE), async (page, backend) => {
  backend.on.set_controls = () => {
    throw refused("Could not restart the service.");
  };
  await openSettings(page);
  await page.click(CONTROLS);
  await page.says("Could not restart the service.");
  assert.equal(await page.run((field) => document.querySelector(field).checked, CONTROLS), true);
});

check("the controls switch is unavailable during an install", structuredClone(SWITCHABLE), async (page, backend) => {
  backend.status.working = [SERIAL];
  await openSettings(page, "Installing");
  assert.equal(await page.disabled(CONTROLS), true);
});

check("a switch follows a change made elsewhere", {}, async (page, backend) => {
  await openSettings(page);
  backend.config.features.lyrics = false;
  await page.until("the switch goes off", () => !document.querySelector('input[name="lyrics"]').checked);
});

check("Retry can be reached in a short window", { down: true, help: { start: "start", restarts: true, logs: ["one.log", "two.log"] } }, async (page) => {
  await page.says("Service offline");
  await page.focus("main > button");
  assert.equal(await page.run(() => document.querySelector("main > button").getBoundingClientRect().bottom <= innerHeight), true);
}, { height: 300 });

check("a failed macro test keeps the unsaved text of the other buttons", {}, async (page, backend) => {
  backend.on["macros.set"] = () => {
    throw refused("Service error: cannot save macros.toml");
  };
  await openSettings(page);
  await page.fill(COMMAND(3), "echo unsaved");
  await page.key("Tab");
  await page.says("Not saved.");
  backend.on["macros.test"] = () => {
    throw refused("Service error: the command changed");
  };
  backend.macros.slots[1].command = "changed elsewhere";
  await page.click("fieldset.slot:nth-of-type(1) button");
  await page.says("the command changed");
  await page.until("button 1 reloads", (field) => document.querySelector(field).value === "changed elsewhere", COMMAND(1));
  assert.equal(await page.value(COMMAND(3)), "echo unsaved");
});

check("text typed while a macro is being saved stays", {}, async (page, backend) => {
  const saving = held();
  backend.on["macros.set"] = () => saving.reply;
  await openSettings(page);
  await page.fill(COMMAND(1), "first");
  await page.key("Enter");
  await page.says("Saving…");
  await page.type(" and more");
  backend.macros.slots[1].command = "first";
  saving.release(backend.macros);
  await page.says("Saved");
  assert.equal(await page.value(COMMAND(1)), "first and more");
});

const BROKEN = "TOML parse error at line 4, column 10\n  |\n4 | [macros.4\n  |          ^\nunclosed table, expected `]`\n";
const REASON = "TOML parse error at line 4, column 10: unclosed table, expected `]`";

check("a macros file that cannot be read is shown above the buttons until it is repaired", {}, async (page, backend) => {
  backend.macros.error = BROKEN;
  await openSettings(page);
  await page.says("macros.toml can't be read");
  await page.says(`${REASON}. Saving a button here replaces the file and keeps yours as macros.toml.bak.`);
  const above = await page.run(() => {
    const [warning, slot] = ["#macros-error", "fieldset.slot"].map((selector) => document.querySelector(selector).getBoundingClientRect());
    return warning.bottom <= slot.top;
  });
  assert.equal(above, true);
  await page.fill(COMMAND(3), "echo unsaved");
  delete backend.macros.error;
  await page.silent("macros.toml can't be read");
  assert.equal(await page.value(COMMAND(3)), "echo unsaved");
});

check("a macro saved over an unreadable file says where the old version is", {}, async (page, backend) => {
  const warning = "macros.toml was unreadable, your version is kept as /home/me/macros.toml.bak";
  backend.macros.error = BROKEN;
  backend.on["macros.set"] = (args) => {
    delete backend.macros.error;
    Object.assign(backend.macros.slots, args);
    return { ...backend.macros, warnings: [warning] };
  };
  await openSettings(page);
  await page.fill(COMMAND(1), "first");
  await page.key("Enter");
  await page.says(`Saved. ${warning}`);
  assert.equal(await page.run(() => document.querySelector(".note").classList.contains("warn")), true);
  await page.silent("macros.toml can't be read");
  delete backend.on["macros.set"];
  await page.fill(COMMAND(1), "second");
  await page.key("Enter");
  await page.until("the note says Saved", () => document.querySelector(".note").textContent === "Saved");
});

check("the buttons work again as soon as an install has ended", {}, async (page, backend) => {
  backend.on["device.install"] = () => {
    backend.status.installing = [SERIAL];
    throw refused("No space left");
  };
  await openSettings(page);
  await page.click(labelled(`Install on ${NAME}`));
  await page.says("Install failed. No space left");
  await pass(page);
  assert.match(await page.text(), /In use/);
  assert.equal(await page.disabled(labelled(`Install on ${NAME}`)), false);
  assert.equal(await page.disabled(labelled(`Restart ${NAME}`)), false);
});

check("a result that was shown is not shown again", {}, async (page, backend) => {
  backend.on["device.install"] = () => {
    throw refused("No space left");
  };
  await openSettings(page);
  await page.click(labelled(`Install on ${NAME}`));
  await page.says("Install failed. No space left");
  await pass(page, 0.2);
  assert.equal(backend.job, null);
  await page.key("Escape");
  await page.says("Song");
  await openSettings(page);
  assert.equal(await page.note(), "");
});

check("forgetting says only what happened", {}, async (page) => {
  await openSettings(page);
  await page.click(labelled(`Forget ${NAME}`));
  await page.until("the note says it", (text) => document.querySelector(".note").textContent === text, `Forgot ${NAME}.`);
});

// ---- refreshing ----

function failOnceSettingsOpens(backend, read) {
  backend.on.mics = () => {
    delete backend.on.mics;
    backend.on.read_status = read;
    return backend.service("mics");
  };
}

check("one failed status read does not stick", {}, async (page, backend) => {
  let reads = 0;
  failOnceSettingsOpens(backend, () => {
    if (++reads < 3) throw refused("No reply from the service in 3 s.");
    return backend.desktop("read_status");
  });
  await openSettings(page, "Unknown");
  await page.says("Can run them");
  await page.until("restart is available", (restart) => !document.querySelector(restart).disabled, labelled(`Restart ${NAME}`));
});

check("an unknown state gives no advice about --read-only", {}, async (page, backend) => {
  failOnceSettingsOpens(backend, () => {
    throw refused("No reply from the service in 3 s.");
  });
  await openSettings(page, "Runs in");
  const text = await page.text();
  assert.doesNotMatch(text, /read-only|Cannot run them/);
});

check("settings changed elsewhere show up", {}, async (page, backend) => {
  await openSettings(page);
  backend.config.device.brightness = 80;
  backend.config.knob.volume_step = 9;
  backend.status.macros = false;
  await page.says("80%");
  await page.says("Cannot run them");
  assert.equal(await page.value(STEP), "9");
  assert.equal(await page.value(SLIDER), "80");
});

check("Settings says so when the service stops, and comes back with it", {}, async (page, backend) => {
  await openSettings(page);
  backend.down = true;
  await page.says("The service is not running.");
  await page.silent("Volume step");
  backend.down = false;
  await page.says("Volume step");
});

check("a refresh leaves the field being edited alone", {}, async (page, backend) => {
  await openSettings(page);
  await page.fill(STEP, "8");
  backend.config.knob.volume_step = 3;
  backend.status.macros = false;
  await page.says("Cannot run them");
  await pass(page);
  assert.equal(await page.value(STEP), "8");
  assert.equal(await page.run((step) => document.activeElement === document.querySelector(step), STEP), true);
});

check("a refresh that started before a save does not undo it", {}, async (page, backend) => {
  await openSettings(page);
  const stale = structuredClone(backend.config);
  const reading = held();
  backend.on["config.get"] = () => reading.reply;
  await readAgain(page, backend, "config.get");
  await page.click('input[name="target"]:not(:checked)');
  await page.says("Saved");
  delete backend.on["config.get"];
  reading.release(stale);
  await page.run(() => new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done))));
  assert.equal(await page.run(() => document.querySelectorAll('input[name="target"]')[1].checked), true);
});

// ---- keyboard ----

check("arrow keys move the brightness slider without losing it and save once", {}, async (page, backend) => {
  await openSettings(page);
  await page.focus(SLIDER);
  await Promise.all(Array.from({ length: 5 }, () => page.key("ArrowRight")));
  await page.says("55%");
  await page.says("Saved");
  assert.deepEqual(backend.sent("config.set"), [{ device: { brightness: 55 } }]);
  assert.equal(await page.run((slider) => document.activeElement === document.querySelector(slider), SLIDER), true);
  assert.equal(await page.value(SLIDER), "55");
}, { speed: 1 });

check("with automatic on, the slider follows the light sensor but not the idle dim", {}, async (page, backend) => {
  const reading = (percent, dimmed = false) => () => ({
    serial: SERIAL, firmware: null, usid: null, btMac: null, slot: null,
    brightness: { percent, raw: 1, max: 255, auto: true, dimmed },
  });
  backend.config.device.brightness = 50;
  backend.on["device.info"] = reading(50);
  await openSettings(page);
  await page.says("50%");
  await page.click(`${DEVICE} .brightness input[type="checkbox"]`);
  await page.says("Saved");
  backend.on["device.info"] = reading(27);
  await page.until("the slider follows", (slider) => document.querySelector(slider).value === "27", SLIDER);
  backend.on["device.info"] = reading(1, true);
  await readAgain(page, backend, "device.info");
  assert.equal(await page.value(SLIDER), "27");
}, { speed: 1 });

check("a brightness change is saved when Settings closes right after it", {}, async (page, backend) => {
  await openSettings(page);
  await page.focus(SLIDER);
  await page.key("ArrowLeft");
  await page.key("Escape");
  await page.says("Song");
  assert.deepEqual(backend.sent("config.set"), [{ device: { brightness: 49 } }]);
}, { speed: 1 });

for (const [action, button, keep] of [
  ["reboot", `Restart ${NAME}`, "Cancel"],
  ["poweroff", `Power off ${NAME}`, "Cancel"],
  ["uninstall", `Uninstall from ${NAME}`, "Cancel"],
]) {
  check(`focus follows the ${action} question and back`, {}, async (page, backend) => {
    await openSettings(page);
    for (const leave of ["Enter", "Escape"]) {
      await page.press(labelled(button));
      await page.until("Cancel has focus", (keep) => document.activeElement.innerText === keep, keep);
      await page.key(leave);
      await page.until("the button has focus again", (button) => document.activeElement.getAttribute("aria-label") === button, button);
    }
    await page.press(labelled(button));
    await page.until("Cancel has focus", (keep) => document.activeElement.innerText === keep, keep);
    await page.run(() => document.activeElement.previousElementSibling.focus());
    await page.key("Enter");
    await page.until("the operation ran and the device has focus", (device) => document.activeElement === document.querySelector(device), DEVICE);
    assert.equal(backend.sent(`device.${action}`).length, 1);
  });
}

check("Retry keeps focus through its own checks", {}, async (page, backend) => {
  backend.down = true;
  await page.says("Service offline");
  await page.focus("main > button");
  const checking = held();
  backend.on.read_status = () => checking.reply;
  await readAgain(page, backend, "read_status");
  await page.says("Checking…");
  assert.equal(await page.focused(), "Checking…");
  delete backend.on.read_status;
  checking.refuse(OFFLINE);
  await page.says("Retry");
  assert.equal(await page.focused(), "Retry");
});

// ---- help ----

const ABOUT = labelled("About controls");
const REPAIR = labelled("About Repair automatically");
const OPEN = ".tip:popover-open";

const tips = (page) => page.run((open) => [...document.querySelectorAll(open)].map((tip) => tip.textContent.trim().replace(/\s+/g, " ")), OPEN);
const tipOpens = (page, text) => page.until(`the tooltip "${text}" opens`, (open, text) => document.querySelector(open)?.textContent.includes(text), OPEN, text);
const tipCloses = (page) => page.until("the tooltip closes", (open) => !document.querySelector(open), OPEN);
const centre = (page, selector) => page.run((selector) => {
  const { x, y, width, height } = document.querySelector(selector).getBoundingClientRect();
  return [x + width / 2, y + height / 2];
}, selector);

check("help opens on hover and stays open under the pointer", {}, async (page) => {
  await openSettings(page);
  assert.doesNotMatch(await page.text(), /systemctl|home folder|0 means never|out of reach|lost it/);
  await page.hover(ABOUT);
  await tipOpens(page, "systemctl --user edit tuxthing");
  assert.deepEqual(await tips(page), ["To change it, run systemctl --user edit tuxthing and add --read-only."]);
  await page.point(...(await centre(page, `${OPEN} code`)));
  await page.run(() => new Promise((done) => setTimeout(done, 500)));
  assert.equal((await tips(page)).length, 1);
  await page.point(2, 2);
  await tipCloses(page);
}, { speed: 1 });

check("text in a tooltip can be selected", {}, async (page) => {
  await openSettings(page);
  await page.hover(ABOUT);
  await tipOpens(page, "systemctl");
  await page.drag(`${OPEN} code`);
  assert.equal(await page.run(() => getSelection().toString().trim()), "systemctl --user edit tuxthing");
  assert.equal((await tips(page)).length, 1);
}, { speed: 1 });

check("help opens on keyboard focus and closes when focus moves on", {}, async (page) => {
  await openSettings(page);
  await page.focus(labelled("Back"));
  await page.key("Tab");
  assert.equal(await page.focused(), "About controls");
  await tipOpens(page, "systemctl");
  assert.equal(await page.run((about) => document.getElementById(document.querySelector(about).getAttribute("aria-describedby")).matches(":popover-open"), ABOUT), true);
  await page.key("Tab");
  await tipCloses(page);
});

check("only one tooltip is open at a time", {}, async (page) => {
  await openSettings(page);
  await page.key("Tab");
  await page.focus(ABOUT);
  await tipOpens(page, "systemctl");
  await page.hover(labelled("About idle"), "nearest");
  await tipOpens(page, "0 means never.");
  assert.equal((await tips(page)).length, 1);
});

check("a tap opens help and a tap elsewhere closes it", {}, async (page) => {
  await openSettings(page);
  await page.tap(ABOUT);
  await tipOpens(page, "systemctl");
  await pass(page);
  assert.equal((await tips(page)).length, 1);
  await page.tap("h1");
  await tipCloses(page);
});

check("help does not switch the setting next to it", {}, async (page, backend) => {
  await openSettings(page);
  await page.click(REPAIR);
  await tipOpens(page, "Reinstalls TuxThing");
  await pass(page);
  assert.deepEqual(backend.sent("config.set"), []);
  await page.click('label[for="repair"]');
  await page.says("Saved");
  assert.deepEqual(backend.sent("config.set"), [{ device: { auto_repair: false } }]);
});

check("Escape closes help first, then the question, then Settings", {}, async (page) => {
  await openSettings(page);
  await page.press(labelled(`Restart ${NAME}`));
  await page.until("Cancel has focus", () => document.activeElement.innerText === "Cancel");
  await page.hover(REPAIR, "nearest");
  await tipOpens(page, "Reinstalls TuxThing");
  await page.key("Escape");
  await tipCloses(page);
  assert.equal(await page.focused(), "Cancel");
  await page.key("Escape");
  await page.silent("Restart the Car Thing?");
  await page.until("the button has focus again", (button) => document.activeElement.getAttribute("aria-label") === button, `Restart ${NAME}`);
  await page.key("Escape");
  await page.says("Song");
});

check("help closes when its icon scrolls away", {}, async (page) => {
  await openSettings(page);
  await page.key("Tab");
  await page.focus(ABOUT);
  await tipOpens(page, "systemctl");
  await page.run(() => document.querySelector(".sections").scrollTo(0, 1000));
  await tipCloses(page);
});

for (const [size, options] of [
  ["the window", {}],
  ["a short window", { height: 220 }],
  ["a narrow window", { width: 200 }],
]) {
  check(`every tooltip stays inside ${size}`, {}, async (page, backend) => {
    await openSettings(page);
    backend.status.macros = false;
    await page.says("Cannot run them");
    await page.key("Tab");
    const labels = await page.run(() => [...document.querySelectorAll(".help button")].map((button) => button.getAttribute("aria-label")));
    assert.deepEqual(labels, ["About controls", "About idle", "How to turn on controls", "About Screen off after", "About Repair automatically", "About macros", "How to turn on controls"]);
    for (const at of labels.keys()) {
      for (const block of ["start", "center", "end"]) {
        await page.run((at, block) => {
          const button = document.querySelectorAll(".help button")[at];
          document.activeElement.blur();
          button.scrollIntoView({ block });
          button.focus({ preventScroll: true });
        }, at, block);
        await page.until("its tooltip opens", (open, at) => document.querySelectorAll(".help")[at].contains(document.querySelector(open)), OPEN, at);
        const inside = await page.run((open) => {
          const tip = document.querySelector(open);
          const { left, top, right, bottom } = tip.getBoundingClientRect();
          return left >= 0 && top >= 0 && right <= innerWidth && bottom <= innerHeight && tip.scrollHeight <= tip.clientHeight && tip.scrollWidth <= tip.clientWidth;
        }, OPEN);
        assert.equal(inside, true, `${labels[at]} at ${block}`);
      }
    }
  }, options);
}

check("controls that are off say why, and help says how to turn them on", structuredClone(SWITCHABLE), async (page, backend) => {
  backend.status.macros = backend.controls.stored = false;
  await openSettings(page, "Controls are off.");
  assert.equal(await page.disabled(labelled(`Restart ${NAME}`)), true);
  await page.hover(labelled("How to turn on controls"));
  await tipOpens(page, "Turn on Controls above.");
});

// ---- offline ----

check("the offline view shows how to start the service and where its log is on Linux", { down: true }, async (page) => {
  await page.says("Service offline");
  const text = await page.text();
  assert.match(text, /systemctl --user enable --now tuxthing/);
  assert.match(text, /journalctl --user -u tuxthing/);
  assert.doesNotMatch(text, /not running/);
});

check(
  "the offline view shows both logs on Windows",
  { down: true, help: { start: null, restarts: true, logs: ["C:\\logs\\service.log", "C:\\logs\\service.old.log"] } },
  async (page) => {
    await page.says("Starts again within 30 seconds.");
    const text = await page.text();
    assert.match(text, /C:\\logs\\service\.log/);
    assert.match(text, /C:\\logs\\service\.old\.log/);
    assert.doesNotMatch(text, /systemctl/);
  },
);

check("another failure says what it is and does not offer to start the service", {}, async (page, backend) => {
  await page.says("Song");
  backend.on.read_status = () => {
    throw refused("Access denied.");
  };
  await page.says("Access denied.");
  const text = await page.text();
  assert.match(text, /journalctl/);
  assert.doesNotMatch(text, /systemctl/);
});

// ---- tray requests and unplugging ----

check("a tray request reaches a window that is already open", {}, async (page, backend) => {
  await page.says("Song");
  backend.prompt = "reboot";
  await page.run(() => window.dispatchEvent(new Event("device-prompt")));
  await page.says("Restart the Car Thing?");
  await page.until("Cancel has focus", () => document.activeElement.innerText === "Cancel");
  assert.equal(backend.prompt, null);
});

check("a tray request shows why the device list failed", { prompt: "reboot" }, async (page, backend) => {
  backend.on["device.list"] = () => {
    throw refused("Service error: adb is missing");
  };
  await page.until("the note shows the error", () => document.querySelector(".note")?.textContent === "Service error: adb is missing");
});

for (const button of [`Power off ${NAME}`, `Uninstall from ${NAME}`]) {
  check(`unplugging drops the question after ${button}`, {}, async (page, backend) => {
    await openSettings(page);
    await page.press(labelled(button));
    await page.says("Cancel");
    const { devices } = backend.devices;
    backend.devices.devices = [];
    await page.says("Not connected");
    await page.silent("Cancel");
    assert.equal(await page.focused(), "Back");
    backend.devices.devices = devices;
    await page.says("In use");
    assert.doesNotMatch(await page.text(), /Cancel/);
  });
}

// ---- Discord ----

const DISCONNECT = "[aria-labelledby=s-discord] .pair button.quiet";
const DISCORD_OFF = { state: "off", inCall: false, error: null };

for (const state of ["off", "needs_auth", "no_client"]) {
  check(`a saved login can be deleted while Discord is ${state}`, { discord: { ...DISCORD_OFF, state } }, async (page, backend) => {
    backend.config.discord.client_id = "123456";
    await openSettings(page);
    await page.click(DISCONNECT);
    await page.says("Disconnected");
    assert.equal(backend.sent("discord.disconnect").length, 1);
  });
}

check("a login the keyring kept is reported and can be deleted again", {}, async (page, backend) => {
  const kept = "Disconnected, but the saved Discord login could not be removed from the keyring. Unlock the keyring and disconnect again.";
  backend.config.discord.client_id = "123456";
  backend.on["discord.disconnect"] = () => {
    throw refused(`Service error: ${kept}`);
  };
  await openSettings(page);
  await page.click(DISCONNECT);
  await page.says(kept);
  delete backend.on["discord.disconnect"];
  await page.click(DISCONNECT);
  await page.until("the note says Disconnected", () => document.querySelector(".note").textContent === "Disconnected");
});

check("Disconnect is unavailable when no application is set", {}, async (page) => {
  await openSettings(page);
  assert.equal(await page.disabled(DISCONNECT), true);
});

// ---- sports ----

const SPORTS = "[aria-labelledby=s-sports]";
const SPORTS_SWITCH = 'input[name="sports"]';
const LEAGUE = (id) => `#league-${id}`;

const follows = (teams, changes = {}) => {
  const { config } = new Backend();
  return { config: { ...config, features: { lyrics: true, sports: true }, sports: { teams } }, ...changes };
};
const savedTeams = (backend) => backend.sent("config.set").map((patch) => patch.sports?.teams);
const followedRows = (page) => page.run(() => [...document.querySelectorAll(".followed .team")].map((team) => team.firstChild.data));
const followedAre = (page, ...names) => page.until(`the followed teams are ${names}`, (names) => [...document.querySelectorAll(".followed .team")].map((team) => team.firstChild.data).join() === names, names.join());
const offeredAre = (page, ...names) => page.until(`the offered teams are ${names}`, (names) => [...document.querySelectorAll(".teams .team")].map((team) => team.textContent).join() === names, names.join());
const focusIs = (page, label) => page.until(`${label} has focus`, (label) => (document.activeElement.getAttribute("aria-label") ?? document.activeElement.id) === label, label);

check("sports asks once and requests nothing until a league is opened", {}, async (page, backend) => {
  backend.config.features.sports = null;
  await openSettings(page);
  await page.says("They come from ESPN.");
  assert.equal(await page.run((field) => document.querySelector(field), SPORTS_SWITCH), null);
  assert.equal(await page.run((field) => document.querySelector(field), LEAGUE("nfl")), null);
  await page.click(`${SPORTS} .pair button:first-child`);
  await page.says("Add teams");
  assert.deepEqual(backend.sent("config.set"), [{ features: { sports: true } }]);
  assert.equal(await page.run((field) => document.querySelector(field).checked, SPORTS_SWITCH), true);
  await pass(page);
  assert.deepEqual(backend.sent("sports.teams"), []);
  await page.click(LEAGUE("nfl"));
  await offeredAre(page, "Buffalo Bills", "Kansas City Chiefs", "New England Patriots");
  assert.deepEqual(backend.sent("sports.teams"), [{ league: "nfl" }]);
});

check("Keep off leaves only the switch", follows("nfl/kc"), async (page, backend) => {
  backend.config.features.sports = null;
  await openSettings(page);
  await page.click(`${SPORTS} .pair button:last-child`);
  await page.says("Sports page");
  assert.deepEqual(backend.sent("config.set"), [{ features: { sports: false } }]);
  assert.doesNotMatch(await page.text(), /Add teams|KC|Kansas/);
  assert.deepEqual(backend.sent("sports.teams"), []);
});

check("turning sports off hides the teams and keeps them", follows("nfl/kc"), async (page, backend) => {
  await openSettings(page);
  await page.click(SPORTS_SWITCH);
  await page.silent("Add teams");
  assert.equal(backend.config.sports.teams, "nfl/kc");
  await page.click(SPORTS_SWITCH);
  await followedAre(page, "Kansas City Chiefs");
});

check("a sports switch that was not saved goes back", follows("nfl/kc"), async (page, backend) => {
  backend.on["config.set"] = () => {
    throw refused("Service error: cannot save config.toml");
  };
  await openSettings(page);
  await page.click(SPORTS_SWITCH);
  await page.says("Not saved.");
  assert.equal(await page.run((field) => document.querySelector(field).checked, SPORTS_SWITCH), true);
  await followedAre(page, "Kansas City Chiefs");
});

check("teams are added across leagues, each list is read once and names stay known", follows(""), async (page, backend) => {
  await openSettings(page);
  await page.click(LEAGUE("nfl"));
  await page.press(labelled("Add Kansas City Chiefs"));
  await followedAre(page, "Kansas City Chiefs");
  await offeredAre(page, "Buffalo Bills", "New England Patriots");
  await focusIs(page, "Add New England Patriots");
  await page.click(LEAGUE("nba"));
  await page.click(labelled("Add Los Angeles Lakers"));
  await followedAre(page, "Kansas City Chiefs", "Los Angeles Lakers");
  assert.deepEqual(savedTeams(backend), ["nfl/kc", "nfl/kc, nba/lal"]);
  await page.click(LEAGUE("nfl"));
  await offeredAre(page, "Buffalo Bills", "New England Patriots");
  await page.click(LEAGUE("nfl"));
  await offeredAre(page);
  await page.click(labelled("Back"));
  await page.says("Song");
  await openSettings(page);
  await followedAre(page, "Kansas City Chiefs", "Los Angeles Lakers");
  await page.click(LEAGUE("nba"));
  await offeredAre(page, "Boston Celtics");
  assert.deepEqual(backend.sent("sports.teams"), [{ league: "nfl" }, { league: "nba" }]);
});

check("teams are ordered and removed from the keyboard, and an unknown key survives", follows("nfl/kc,NFL/xyz, nba/lal"), async (page, backend) => {
  await openSettings(page);
  await page.click(LEAGUE("nfl"));
  await followedAre(page, "Kansas City Chiefs", "XYZ", "Los Angeles Lakers");
  assert.equal(await page.disabled(labelled("Move Kansas City Chiefs up")), true);
  assert.equal(await page.disabled(labelled("Move Los Angeles Lakers down")), true);
  await page.press(labelled("Move Los Angeles Lakers up"));
  await followedAre(page, "Kansas City Chiefs", "Los Angeles Lakers", "XYZ");
  await focusIs(page, "Move Los Angeles Lakers up");
  await page.key("Enter");
  await followedAre(page, "Los Angeles Lakers", "Kansas City Chiefs", "XYZ");
  await focusIs(page, "Move Los Angeles Lakers down");
  await page.press(labelled("Remove Kansas City Chiefs"), "Space");
  await followedAre(page, "Los Angeles Lakers", "XYZ");
  await focusIs(page, "Remove XYZ NFL");
  assert.deepEqual(savedTeams(backend), ["nfl/kc, nba/lal, NFL/xyz", "nba/lal, nfl/kc, NFL/xyz", "nba/lal, NFL/xyz"]);
  await page.key("Enter");
  await focusIs(page, "Remove Los Angeles Lakers");
  await page.key("Enter");
  await focusIs(page, "league-nfl");
  assert.equal(backend.config.sports.teams, "");
});

check("changes made while a save is running are all kept, in order", follows("nfl/buf, nfl/kc, nba/lal"), async (page, backend) => {
  const first = held();
  backend.on["config.set"] = async (patch) => {
    delete backend.on["config.set"];
    await first.reply;
    return backend.service("config.set", patch);
  };
  await openSettings(page);
  await page.click(labelled("Move Los Angeles Lakers up"));
  await page.says("Saving…");
  await page.click(labelled("Move Los Angeles Lakers up"));
  await page.click('input[name="target"]:not(:checked)');
  await page.click(labelled("Remove Buffalo Bills"));
  assert.equal(backend.sent("config.set").length, 4);
  first.release();
  await followedAre(page, "Los Angeles Lakers", "Kansas City Chiefs");
  await page.says("Saved");
  assert.equal(backend.config.sports.teams, "nba/lal, nfl/kc");
  assert.equal(backend.config.knob.target, "system");
});

check("a team change that was not saved shows the saved order", follows("nfl/buf, nfl/kc"), async (page, backend) => {
  await openSettings(page);
  backend.on["config.set"] = () => {
    throw refused("Service error: cannot save config.toml");
  };
  await page.click(labelled("Remove Buffalo Bills"));
  await page.says("Not saved.");
  assert.deepEqual(await followedRows(page), ["Buffalo Bills", "Kansas City Chiefs"]);
  delete backend.on["config.set"];
  await page.click(labelled("Move Kansas City Chiefs up"));
  await followedAre(page, "Kansas City Chiefs", "Buffalo Bills");
});

check("a team list that failed can be read again and leaves the followed teams alone", follows("nfl/kc"), async (page, backend) => {
  backend.on["sports.teams"] = () => {
    throw refused("Service error: ESPN did not answer");
  };
  await openSettings(page);
  await page.click(LEAGUE("nfl"));
  await page.says("Service error: ESPN did not answer");
  assert.deepEqual(await followedRows(page), ["KC"]);
  await page.press("#retry-teams");
  await page.until("the list was read again", () => document.querySelector("#retry-teams")?.innerText === "Retry");
  assert.equal(backend.sent("sports.teams").length, 3);
  delete backend.on["sports.teams"];
  await page.press("#retry-teams");
  await followedAre(page, "Kansas City Chiefs");
  await focusIs(page, "Add Buffalo Bills");
  assert.deepEqual(backend.sent("config.set"), []);
});

check("sports turned off elsewhere fails the list and then hides it", follows("nfl/kc"), async (page, backend) => {
  await openSettings(page);
  const reading = held();
  backend.on["config.get"] = () => reading.reply;
  backend.config.features.sports = false;
  await page.click(LEAGUE("nba"));
  await page.says("Service error: Sports is off");
  delete backend.on["config.get"];
  reading.release(backend.config);
  await page.silent("Add teams");
  assert.equal(backend.config.sports.teams, "nfl/kc");
});

check("no team can be added past thirty", follows(Array.from({ length: 29 }, (_, at) => `mlb/t${at}`).join(", ")), async (page, backend) => {
  await openSettings(page);
  await page.click(LEAGUE("nfl"));
  await page.press(labelled("Add Buffalo Bills"));
  await page.says("30 teams at most");
  assert.equal(await page.disabled(labelled("Add Kansas City Chiefs")), true);
  await focusIs(page, "league-nfl");
  await page.click(labelled("Remove T0 MLB"));
  await page.silent("30 teams at most");
  assert.equal(await page.disabled(labelled("Add Kansas City Chiefs")), false);
  assert.equal(backend.config.sports.teams.split(", ").length, 29);
});

check("followed teams get their names without opening a league, one request per league", follows("nfl/kc, nba/lal, nfl/buf"), async (page, backend) => {
  await openSettings(page);
  await followedAre(page, "Kansas City Chiefs", "Los Angeles Lakers", "Buffalo Bills");
  assert.equal(await page.run(() => document.querySelector(".teams")), null);
  await pass(page);
  await page.click(labelled("Back"));
  await page.says("Song");
  await openSettings(page);
  await followedAre(page, "Kansas City Chiefs", "Los Angeles Lakers", "Buffalo Bills");
  assert.deepEqual(backend.sent("sports.teams"), [{ league: "nfl" }, { league: "nba" }]);
});

check("a team reads as its abbreviation over its league until the list arrives", follows("mlb/nyy, odd"), async (page, backend) => {
  const reading = held();
  backend.on["sports.teams"] = () => reading.reply;
  await openSettings(page);
  const rows = () => page.run(() => [...document.querySelectorAll(".followed .team")].map((team) => [...team.childNodes].map((part) => part.textContent).filter(Boolean)));
  assert.deepEqual(await rows(), [["NYY", "MLB"], ["odd"]]);
  await page.focus(labelled("Remove NYY MLB"));
  reading.release(teamList("mlb", [["nyy", "New York Yankees"]]));
  await followedAre(page, "New York Yankees", "odd");
  assert.deepEqual(await rows(), [["New York Yankees", "MLB"], ["odd"]]);
  await focusIs(page, "Remove New York Yankees");
});

for (const sports of [false, null]) {
  check(`no team list is requested while sports is ${sports === null ? "unset" : "off"}`, follows("nfl/kc, nba/lal"), async (page, backend) => {
    backend.config.features.sports = sports;
    await openSettings(page);
    await pass(page);
    assert.deepEqual(backend.sent("sports.teams"), []);
  });
}

check("a failed background list is silent and changes nothing", follows("nfl/kc, nba/lal"), async (page, backend) => {
  backend.on["sports.teams"] = ({ league }) => {
    if (league === "nfl") throw refused("Service error: ESPN did not answer");
    return teamList(league);
  };
  await openSettings(page);
  await followedAre(page, "KC", "Los Angeles Lakers");
  await pass(page);
  assert.doesNotMatch(await page.text(), /ESPN|Retry/);
  assert.equal(await page.note(), "");
  assert.equal(backend.sent("sports.teams").length, 2);
  assert.deepEqual(backend.sent("config.set"), []);
  assert.equal(backend.config.sports.teams, "nfl/kc, nba/lal");
  await page.click(labelled("Move KC NFL down"));
  await followedAre(page, "Los Angeles Lakers", "KC");
  assert.equal(backend.config.sports.teams, "nba/lal, nfl/kc");
  await page.click(LEAGUE("nfl"));
  await page.says("Service error: ESPN did not answer");
});

check("a service without sports says so", {}, async (page, backend) => {
  delete backend.config.features.sports;
  delete backend.config.sports;
  await openSettings(page);
  assert.match(await page.run((section) => document.querySelector(section).innerText, SPORTS), /Needs a newer service/);
});

check("the sports section fits the window", follows("nba/okc, nfl/kc"), async (page, backend) => {
  backend.on["sports.teams"] = ({ league }) => teamList(league, league === "nba" ? [["okc", "Oklahoma City Thunder"], ["por", "Portland Trail Blazers"]] : Array.from({ length: 32 }, (_, at) => [`t${at}`, `Team number ${at}`]));
  await openSettings(page);
  await page.click(LEAGUE("nba"));
  await followedAre(page, "Oklahoma City Thunder", "KC");
  await page.click(LEAGUE("wnba"));
  await page.says("Team number 31");
  const wide = await page.run((section) => {
    const card = document.querySelector(section).getBoundingClientRect();
    const outside = [...document.querySelectorAll(`${section} *`)].filter((part) => {
      const { left, right } = part.getBoundingClientRect();
      return left < card.left || right > card.right;
    });
    const scrolls = [...document.querySelectorAll(".sections, .teams, .leagues label")].filter((part) => part.scrollWidth > part.clientWidth);
    return [...outside, ...scrolls].map((part) => part.className || part.tagName);
  }, SPORTS);
  assert.deepEqual(wide, []);
});

// ---- save order and team lists ----

check("a league that failed while sports was off is read again when sports is back on", follows(""), async (page, backend) => {
  const reading = held();
  backend.on["sports.teams"] = () => reading.reply;
  await openSettings(page);
  await page.click(LEAGUE("nba"));
  await page.says("Loading…");
  await page.click(SPORTS_SWITCH);
  await page.silent("Add teams");
  delete backend.on["sports.teams"];
  reading.refuse(refused("Service error: Sports is off"));
  await pass(page, 0.5);
  await page.click(SPORTS_SWITCH);
  await page.says("Add teams");
  await pass(page);
  assert.doesNotMatch(await page.text(), /Sports is off/);
});

check("a failed save is still reported when the next one succeeds", {}, async (page, backend) => {
  const first = held();
  backend.on["config.set"] = async () => {
    delete backend.on["config.set"];
    return first.reply;
  };
  await openSettings(page);
  await page.click('input[name="target"]:not(:checked)');
  await page.says("Saving…");
  await page.click('input[name="lyrics"]');
  await pass(page, 0.1);
  first.refuse(refused("No reply from the service in 3 s."));
  await page.until("the second save ended", () => !document.querySelector('input[name="lyrics"]').checked && !document.querySelector("[aria-busy=true]"));
  await pass(page, 0.1);
  assert.match(await page.note(), /Not saved/);
});

check("a change made while a save is running survives the window closing", {}, async (page, backend) => {
  const first = held();
  backend.on["config.set"] = async (patch) => {
    delete backend.on["config.set"];
    await first.reply;
    return backend.service("config.set", patch);
  };
  await openSettings(page);
  await page.click('input[name="target"]:not(:checked)');
  await page.says("Saving…");
  await page.click('input[name="lyrics"]');
  await pass(page, 0.1);
  await page.load();
  first.release();
  await pass(page, 0.5);
  assert.equal(backend.config.knob.target, "system");
  assert.equal(backend.config.features.lyrics, false);
});

check("a team moved in reopened Settings is not undone by the save still running", follows("nfl/buf, nfl/kc, nba/lal"), async (page, backend) => {
  const first = held();
  backend.on["config.set"] = async (patch) => {
    delete backend.on["config.set"];
    await first.reply;
    return backend.service("config.set", patch);
  };
  await openSettings(page);
  await page.click(labelled("Remove Buffalo Bills"));
  await page.says("Saving…");
  await page.click(labelled("Back"));
  await page.says("Song");
  await openSettings(page);
  await page.click(labelled("Move Los Angeles Lakers up"));
  await pass(page, 0.2);
  first.release();
  await pass(page);
  assert.equal(backend.config.sports.teams, "nba/lal, nfl/kc");
});

check("a failed save that was made good is no longer reported", {}, async (page, backend) => {
  const first = held();
  backend.on["config.set"] = async () => {
    delete backend.on["config.set"];
    return first.reply;
  };
  await openSettings(page);
  await page.fill(STEP, "7");
  await page.key("Enter");
  await page.says("Saving…");
  await page.fill(STEP, "8");
  await page.key("Enter");
  first.refuse(refused("No reply from the service in 3 s."));
  await page.until("the note says Saved", () => document.querySelector(".note").textContent === "Saved");
  assert.equal(backend.config.knob.volume_step, 8);
  assert.equal(await page.value(STEP), "8");
});

check("a league opened again after sports was off is asked for again", follows(""), async (page, backend) => {
  const reading = held();
  backend.on["sports.teams"] = () => reading.reply;
  await openSettings(page);
  await page.click(LEAGUE("nba"));
  await page.says("Loading…");
  await page.click(SPORTS_SWITCH);
  await page.silent("Add teams");
  delete backend.on["sports.teams"];
  await page.click(SPORTS_SWITCH);
  await page.click(LEAGUE("nba"));
  await offeredAre(page, "Boston Celtics", "Los Angeles Lakers");
  reading.refuse(refused("Service error: Sports is off"));
  await pass(page, 0.2);
  await offeredAre(page, "Boston Celtics", "Los Angeles Lakers");
});

// ---- failed saves ----

const failOnce = (backend, message = "No reply from the service in 3 s.") => {
  const first = held();
  backend.on["config.set"] = async () => {
    delete backend.on["config.set"];
    return first.reply;
  };
  return () => first.refuse(refused(message));
};

check("a save that fails after Settings was reopened is reported", follows("nfl/buf, nfl/kc"), async (page, backend) => {
  const fail = failOnce(backend);
  await openSettings(page);
  await page.click(labelled("Remove Buffalo Bills"));
  await page.click(labelled("Back"));
  await page.says("Song");
  await openSettings(page);
  const shown = await page.run(() => document.querySelector(".followed").innerText);
  assert.doesNotMatch(shown, /Buffalo/);
  fail();
  await page.says("Buffalo Bills");
  await pass(page, 0.5);
  assert.match(await page.note(), /Not saved/);
});

for (const [left, leave] of [
  ["Settings was closed", (page) => page.click(labelled("Back"))],
  ["the window was closed", (page) => page.load()],
]) {
  check(`a save that fails after ${left} is reported once, the next time Settings opens`, {}, async (page, backend) => {
    const fail = failOnce(backend);
    await openSettings(page);
    await page.click('input[name="lyrics"]');
    await page.says("Saving…");
    await leave(page);
    await page.says("Song");
    fail();
    await pass(page, 0.2);
    await openSettings(page);
    await page.says("Not saved. No reply from the service in 3 s.");
    await pass(page, 0.2);
    await page.click(labelled("Back"));
    await page.says("Song");
    await openSettings(page);
    await pass(page, 0.2);
    assert.equal(await page.note(), "");
  });
}

// ---- changing back during a save ----

check("a radio changed and changed back during a save ends as chosen last", {}, async (page, backend) => {
  const first = held();
  backend.on["config.set"] = async (patch) => {
    delete backend.on["config.set"];
    await first.reply;
    return backend.service("config.set", patch);
  };
  await openSettings(page);
  await page.click(".segments label:nth-child(2) input[name=target]");
  await page.says("Saving…");
  await page.click(".segments label:nth-child(1) input[name=target]");
  first.release();
  await pass(page);
  assert.equal(backend.config.knob.target, "player");
});

check("the sports switch pressed twice quickly ends where it started", follows(""), async (page, backend) => {
  const first = held();
  backend.on["config.set"] = async (patch) => {
    delete backend.on["config.set"];
    await first.reply;
    return backend.service("config.set", patch);
  };
  await openSettings(page);
  await page.click(SPORTS_SWITCH);
  await page.click(SPORTS_SWITCH);
  first.release();
  await pass(page);
  assert.equal(backend.config.features.sports, true);
});

for (const [name, section, key, config] of [
  ["lyrics", "features", "lyrics"],
  ["sports", "features", "sports", { sports: { teams: "" } }],
  ["discord", "discord", "enabled"],
  ["repair", "device", "auto_repair"],
]) {
  check(`the ${name} switch shows each press at once, and a refused one goes back`, {}, async (page, backend) => {
    Object.assign(backend.config, config);
    const field = `input[name="${name}"]`;
    const checked = () => page.run((field) => document.querySelector(field).checked, field);
    const first = held();
    backend.on["config.set"] = async (patch) => {
      delete backend.on["config.set"];
      await first.reply;
      return backend.service("config.set", patch);
    };
    await openSettings(page);
    const before = await checked();
    await page.click(field);
    await page.until("the press shows", (field, before) => document.querySelector(field).checked !== before, field, before);
    await page.press(field, "Space");
    await page.until("the second press shows", (field, before) => document.querySelector(field).checked === before, field, before);
    first.release();
    await page.says("Saved");
    await pass(page, 0.5);
    assert.equal(await checked(), before);
    assert.deepEqual(backend.sent("config.set"), [{ [section]: { [key]: !before } }, { [section]: { [key]: before } }]);
    backend.on["config.set"] = () => ({ changed: false, warnings: [`${section}.${key}: refused`], config: backend.config });
    await page.click(field);
    await page.says("Not saved.");
    await page.until("the switch is back", (field, before) => document.querySelector(field).checked === before, field, before);
  });
}

check("a microphone chosen and changed back during a save ends as chosen last", {}, async (page, backend) => {
  backend.config.mic.match = "Unplugged mic";
  const first = held();
  backend.on["config.set"] = async (patch) => {
    delete backend.on["config.set"];
    await first.reply;
    return backend.service("config.set", patch);
  };
  await openSettings(page);
  await page.click(".options label:nth-of-type(2) input");
  await page.says("Saving…");
  await page.click(".options label:nth-of-type(3) input");
  first.release();
  await page.says("Saved");
  await pass(page, 0.5);
  assert.equal(backend.config.mic.match, "Unplugged mic");
  assert.deepEqual(await page.run(() => [...document.querySelectorAll(".options input")].map((field) => field.checked)), [false, false, true]);
});
