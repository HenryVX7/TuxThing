<script lang="ts" module>
  import type { Config as Settings, Patch as Change, Reply as Answer, Team } from "./status";

  const LEAGUES = ["nfl", "nba", "mlb", "nhl", "mls", "wnba"];
  const MAX_TEAMS = 30;
  const teamLists = $state<Record<string, Answer<Team[]>>>({});

  let config = $state<Answer<Settings>>();
  let saves = $state(0);
  let chosen = $state.raw<Change>({});
  let overlapped = false;
  let changes = 0;
  let sentSaves = 0;
  let shownSave = 0;
  let failures: { patch: Change; text: string; sent: number }[] = [];
  let tell: ((text: string, warn?: boolean) => void) | null = null;

  function merged<T extends Change>(base: T, patch: Change): T {
    const out: Record<string, object | undefined> = { ...base };
    for (const [section, fields] of Object.entries(patch)) out[section] = { ...out[section], ...fields };
    return out as T;
  }

  function without(base: Change, patch: Change): Change {
    const dropped = patch as Record<string, Record<string, unknown>>;
    return Object.fromEntries(
      Object.entries(base).map(([section, fields]) => [section, Object.fromEntries(Object.entries(fields ?? {}).filter(([key, value]) => dropped[section]?.[key] !== value))]),
    );
  }
</script>

<script lang="ts">
  import { onMount, tick, untrack } from "svelte";
  import { mdiArrowDown, mdiArrowLeft, mdiArrowUp, mdiClose, mdiPlus } from "@mdi/js";
  import Help, { hideHelp } from "./Help.svelte";
  import Icon from "./Icon.svelte";
  import { admin, copyText, elapsed, failedSaveShown, lastFailedSave, masked, readControls, readStatus, redact, saveTurn, setControls, takeDeviceJob, type Config, type Controls, type DeviceInfo, type Devices, type Discord, type Input, type Job, type Macros, type Patch, type Power, type Reply, type Saved, type Slot } from "./status";

  let { onback, onsetup, prompt = null, carThing = false }: { onback: () => void; onsetup: (serial?: string) => void; prompt?: { action: Power; at: number } | null; carThing?: boolean } = $props();

  if (!untrack(() => saves)) config = undefined;

  let mics = $state<Input[]>([]);
  let discord = $state<Reply<Discord>>();
  let discordBusy = $state(false);
  let savingMacro = $state(false);
  let saving = $derived(saves > 0 || savingMacro);
  let note = $state("");
  let noteWarn = $state(false);
  let back = $state<HTMLButtonElement>();
  let macros = $state<Reply<Macros>>();
  let drafts = $state<Record<number, Slot>>({});
  let testing = $state<number | null>(null);
  let gate = $state<{ macros: boolean; mode: string } | null>(null);
  let controls = $state<Controls | null>(null);
  let switching = $state(false);
  let devices = $state<Reply<Devices>>();
  let deviceBusy = $state(false);
  let job = $state<Job | null>(null);
  let now = $state(Date.now());
  let confirming = $state<{ serial: string; action: "uninstall" | Power } | null>(null);
  let infos = $state<Record<string, { reply: Reply<DeviceInfo>; at: number }>>({});
  let leaving = $state<Record<string, { action: Power; at: number }>>({});
  let shades = $state<Record<string, number>>({});
  let keep = $state<HTMLButtonElement>();
  let reading = new Set<string>();
  let prompted = 0;
  let mounted = true;
  let polling = false;
  let ownJob = false;
  let working = $state<string[]>([]);
  let more = $state<string | null>(null);
  let league = $state<string | null>(null);
  let listing = $state<string[]>([]);
  let named = new Set<string>();
  let timesOff = 0;
  let brightnessTimer = 0;
  let sensorTimer = 0;
  let waitingBrightness: number | null = null;
  let serials = $derived(devices?.ok ? [...devices.value.devices.map((d) => d.serial), ...devices.value.enrolled, ...devices.value.other.map((d) => d.serial)] : []);
  let rows = $derived(devices?.ok ? [
    ...devices.value.devices.map((d) => ({ ...d, connected: true })),
    ...devices.value.enrolled.filter((serial) => !devices?.ok || !devices.value.devices.some((d) => d.serial === serial)).map((serial) => ({ serial, enrolled: true, forwarding: false, connected: false })),
  ] : []);
  let otherStates = $derived(devices?.ok ? devices.value.other.map((d) => d.state) : []);
  let live = $derived(rows.filter((row) => row.connected && row.enrolled));
  let identifiers = $derived([
    ...serials,
    ...Object.values(infos).flatMap(({ reply }) => (reply.ok ? [reply.value.usid, reply.value.btMac].filter((id): id is string => !!id) : [])),
  ]);

  let values = $derived(config?.ok ? config.value : null);
  let shown = $derived(values && merged(values, chosen));
  let micMatch = $derived(values?.mic.match ?? "");
  let micChosen = $derived(shown?.mic.match ?? "");
  let micFound = $derived(!micMatch || mics.some((mic) => mic.description.toLowerCase().includes(micMatch.toLowerCase())));
  let micListed = $derived(!micMatch || mics.some((mic) => mic.description === micMatch));
  let discordReady = $derived(!!values?.discord.enabled && !!values?.discord.client_id);
  let installBusy = $derived(!!job || working.length > 0);
  let discordLinked = $derived(discord?.ok && ["connected", "reconnecting", "authorizing", "error"].includes(discord.value.state));

  let followed = $derived(savedTeams() ?? []);
  let followedRows = $derived(followed.map(teamRow));
  let teamsFull = $derived(followed.length >= MAX_TEAMS);
  let teamList = $derived(league ? teamLists[league] : undefined);
  let offered = $derived(teamList?.ok ? teamList.value.filter((team) => !follows(followed, team.key)) : []);

  const SLOTS = [1, 3, 4];
  const POLL_MS = 5000;
  const SENSOR_MS = 1000;
  const SENSOR_READS = 6;
  const BRIGHTNESS_PAUSE_MS = 400;
  const INFO_RETRY_MS = 30_000;
  const LEAVING_MS = 60_000;

  async function collectJob() {
    const found = await takeDeviceJob();
    if (ownJob) return;
    if (found?.reply) {
      job = null;
      report(found);
      await readService();
      await readDevices();
      return;
    }
    if (found) now = Date.now();
    job = found;
  }

  function report({ action, serial, reply }: Job) {
    if (!reply) return;
    const install = action === "install";
    const done = install ? `Installed on ${masked(serial)}.` : `Uninstalled from ${masked(serial)}.`;
    const text = reply.ok ? [done, ...reply.value.warnings].join(" ") : `${install ? "Install" : "Uninstall"} failed. ${reply.message}`;
    say(redact(text, [serial, ...identifiers]), !reply.ok || reply.value.warnings.length > 0);
  }

  function deviceState(row: { serial: string; connected: boolean; enrolled: boolean; forwarding: boolean }) {
    if (working.includes(row.serial)) return "Installing";
    if (!row.connected) return "Not connected";
    if (row.forwarding) return "In use";
    return row.enrolled ? "Enrolled" : "Not set up";
  }

  const DISCORD_STATES: Record<string, string> = {
    no_client: "Discord not running",
    needs_auth: "Needs approval",
    authorizing: "Approve in Discord",
    connected: "Connected",
    reconnecting: "Reconnecting",
    error: "Error",
    disabled: "Off",
    off: "Off",
    not_configured: "Not set up",
  };

  function discordLabel(status: Discord) {
    if (status.state === "connected" && status.inCall) return "In a call";
    return DISCORD_STATES[status.state] ?? status.state.replaceAll("_", " ");
  }

  function say(text: string, warn = false) {
    note = text;
    noteWarn = warn;
  }

  async function load() {
    const seen = changes;
    const [settings, inputs] = await Promise.all([admin.config(), admin.mics()]);
    if (seen === changes && !saves) config = settings;
    if (inputs.ok) mics = inputs.value;
    if (carThing) await showCarThing();
    await Promise.all([readDiscord(), readMacros(), readDevices(), readControlState(), readService()]);
    if (carThing && document.activeElement?.id === "s-carthing") await showCarThing();
  }

  async function showCarThing() {
    await tick();
    const heading = document.getElementById("s-carthing");
    heading?.focus({ preventScroll: true });
    heading?.closest("section")?.scrollIntoView({ block: "start" });
  }

  function editing() {
    const field = document.activeElement;
    return field instanceof HTMLInputElement && (field.type === "number" || field.type === "text");
  }

  async function readService() {
    const status = await readStatus();
    gate = "status" in status ? { macros: status.status.macros, mode: status.status.mode } : null;
    working = "status" in status ? status.status.working : [];
  }

  async function readSettings() {
    const seen = changes;
    const [status, settings, stored] = await Promise.all([readStatus(), admin.config(), readControls()]);
    if (seen !== changes || saving || switching) return;
    const online = "status" in status;
    gate = online ? { macros: status.status.macros, mode: status.status.mode } : null;
    working = online ? status.status.working : [];
    controls = stored;
    if (editing() || (!settings.ok && online && values)) return;
    const brightness = values?.device.brightness;
    config = settings;
    if (settings.ok && settings.value.device.brightness !== brightness) for (const row of live) void readInfo(row.serial);
  }

  async function poll() {
    if (polling || switching) return;
    polling = true;
    const held = document.activeElement;
    if (!saving) await readSettings();
    const inputs = await admin.mics();
    if (inputs.ok) mics = inputs.value;
    if (!discord || discord.ok || !discord.unsupported) await readDiscord();
    if (macros && (macros.ok ? macros.value.error : !macros.unsupported)) await readMacros();
    if (job && !ownJob) await collectJob();
    if (!document.hidden && !deviceBusy && (!devices || devices.ok || !devices.unsupported)) await readDevices();
    await tick();
    if (held && held !== document.body && !held.isConnected && document.activeElement === document.body) back?.focus();
    polling = false;
  }

  async function keepFocus(serial: string) {
    await tick();
    const held = document.activeElement;
    if (held && held !== document.body && !held.matches(":disabled")) return;
    const device = document.getElementById(`device-${serial}`);
    (device ?? back)?.focus({ preventScroll: true });
  }

  function ask(serial: string, action: "uninstall" | Power) {
    confirming = { serial, action };
    void tick().then(() => keep?.focus());
  }

  async function dropQuestion() {
    if (!confirming) return;
    const { serial, action } = confirming;
    confirming = null;
    await tick();
    document.getElementById(`${action}-${serial}`)?.focus();
    await keepFocus(serial);
  }

  async function readControlState() {
    controls = await readControls();
  }

  function controlLabel() {
    if (!gate) return "Unknown";
    if (gate.mode === "demo") return "Demo mode";
    return gate.macros ? "On" : "Off";
  }

  function toggleControls(event: MouseEvent) {
    event.preventDefault();
    if (gate && !switching) void switchControls(!gate.macros);
  }

  async function switchControls(allow: boolean) {
    switching = true;
    changes += 1;
    say("Restarting the service…");
    const reply = await setControls(allow);
    switching = false;
    changes += 1;
    if ("status" in reply) {
      gate = { macros: reply.status.macros, mode: reply.status.mode };
      say(allow ? "Controls on. The Car Thing reconnects." : "Controls off. The Car Thing reconnects.");
    } else {
      say(reply.message, true);
      await readService();
    }
    await readControlState();
  }

  async function readDevices() {
    devices = await admin.devices();
  }

  async function forget(serial: string) {
    deviceBusy = true;
    say("Forgetting…");
    void keepFocus(serial);
    const reply = await admin.forget(serial);
    deviceBusy = false;
    if (reply.ok) say(`Forgot ${masked(serial)}.`);
    else say(redact(reply.message, identifiers), true);
    await readDevices();
    await keepFocus(serial);
  }

  async function readInfo(serial: string) {
    if (reading.has(serial)) return;
    reading.add(serial);
    const reply = await admin.deviceInfo(serial);
    reading.delete(serial);
    if (!live.some((row) => row.serial === serial) || leaving[serial]) return;
    const known = infos[serial]?.reply;
    if (reply.ok && reply.value.brightness?.auto && reply.value.brightness.dimmed && known?.ok) {
      reply.value.brightness.percent = known.value.brightness.percent;
    }
    infos[serial] = { reply, at: Date.now() };
  }

  function followSensor(reads: number) {
    window.clearTimeout(sensorTimer);
    if (reads === 0) return;
    sensorTimer = window.setTimeout(() => {
      if (values?.device.brightness !== 0 || installBusy || deviceBusy) return;
      for (const row of live) void readInfo(row.serial);
      followSensor(reads - 1);
    }, SENSOR_MS);
  }

  function stale(serial: string) {
    const known = infos[serial];
    return !known || (!known.reply.ok && !known.reply.unsupported && Date.now() - known.at >= INFO_RETRY_MS);
  }

  function shade(serial: string, info: Reply<DeviceInfo> | undefined) {
    const saved = values?.device.brightness ?? 0;
    if (shades[serial] !== undefined) return shades[serial];
    if (saved > 0) return saved;
    return info?.ok ? info.value.brightness.percent : 100;
  }

  function automatic(info: Reply<DeviceInfo> | undefined) {
    const saved = values?.device.brightness;
    if (saved !== undefined) return saved === 0;
    return info?.ok ? info.value.brightness.auto : false;
  }

  async function saveBrightness(level: number, shown = level) {
    await save({ device: { brightness: level } });
    for (const row of live) {
      if (shades[row.serial] === shown) delete shades[row.serial];
      void readInfo(row.serial);
    }
    followSensor(level === 0 ? SENSOR_READS : 0);
  }

  function brightnessSoon(level: number) {
    window.clearTimeout(brightnessTimer);
    waitingBrightness = level;
    brightnessTimer = window.setTimeout(() => {
      if (saving) brightnessSoon(level);
      else brightnessNow();
    }, BRIGHTNESS_PAUSE_MS);
  }

  function brightnessNow() {
    window.clearTimeout(brightnessTimer);
    if (waitingBrightness === null) return;
    const level = waitingBrightness;
    waitingBrightness = null;
    void saveBrightness(level);
  }

  function chooseAuto(event: MouseEvent, serial: string, info: Reply<DeviceInfo> | undefined) {
    event.preventDefault();
    if (saving) return;
    window.clearTimeout(brightnessTimer);
    waitingBrightness = null;
    const shown = shade(serial, info);
    const level = automatic(info) ? Math.min(100, Math.max(1, Math.round(shown))) : 0;
    void saveBrightness(level, shown);
  }

  function identities(info: DeviceInfo) {
    return [
      { label: "Firmware", value: info.firmware },
      { label: "USID", value: info.usid },
      { label: "Bluetooth MAC", value: info.btMac },
    ];
  }

  async function copy(label: string, value: string) {
    const copied = await copyText(value);
    say(copied ? `Copied ${label}` : "Could not copy", !copied);
  }

  async function power(action: Power, serial: string) {
    confirming = null;
    deviceBusy = true;
    const known = [...identifiers];
    say(action === "reboot" ? "Restarting…" : "Powering off…");
    void keepFocus(serial);
    const reply = await admin[action](serial);
    deviceBusy = false;
    if (reply.ok) {
      leaving[serial] = { action, at: Date.now() };
      delete infos[serial];
      delete shades[serial];
      say(action === "reboot" ? `Restarting ${masked(serial)}.` : `Powered off ${masked(serial)}.`);
    } else {
      say(redact(reply.message, known), true);
    }
    await readDevices();
    await keepFocus(serial);
  }

  async function runJob(action: Job["action"], serial: string) {
    confirming = null;
    const started: Job = { action, serial, started: Date.now(), reply: null };
    ownJob = true;
    job = started;
    now = started.started;
    say(action === "install" ? "Installing…" : "Uninstalling…");
    void keepFocus(serial);
    const reply = action === "install" ? await admin.install(serial) : await admin.uninstall(serial);
    if (!mounted) return;
    ownJob = false;
    job = null;
    report({ ...started, reply });
    void takeDeviceJob();
    await readService();
    await readDevices();
    await keepFocus(serial);
  }

  function savedSlot(slot: number): Slot {
    return macros?.ok ? (macros.value.slots[slot] ?? { label: "", command: "" }) : { label: "", command: "" };
  }

  async function readMacros() {
    const seen = macros;
    const reply = await admin.macros();
    if (savingMacro || macros !== seen) return;
    const before = new Map(SLOTS.map((slot) => [slot, savedSlot(slot)]));
    macros = reply;
    if (reply.ok) for (const slot of SLOTS) settle(slot, before.get(slot)!);
  }

  function settle(slot: number, before: Slot) {
    const saved = savedSlot(slot);
    const draft = drafts[slot] ?? before;
    drafts[slot] = {
      label: draft.label === before.label ? saved.label : draft.label,
      command: draft.command === before.command ? saved.command : draft.command,
    };
  }

  function brief(error: string) {
    const lines = error.trim().split("\n");
    return lines.length > 1 ? `${lines[0]}: ${lines.at(-1)}` : lines[0];
  }

  async function saveMacro(slot: number) {
    const draft = { ...drafts[slot] };
    const saved = savedSlot(slot);
    if (draft.label === saved.label && draft.command === saved.command) return;
    if (!draft.command.trim() && !saved.command) {
      if (draft.label.trim()) say(`Add a command to keep button ${slot}.`);
      return;
    }
    savingMacro = true;
    say("Saving…");
    const reply = await admin.saveMacro(slot, { label: draft.label, command: draft.command });
    savingMacro = false;
    if (!reply.ok) {
      say(`Not saved. ${reply.message}`, true);
      return;
    }
    macros = reply;
    settle(slot, draft);
    const warnings = reply.value.warnings ?? [];
    const done = draft.command.trim() ? "Saved" : `Button ${slot} cleared`;
    say(warnings.length ? `${done}. ${warnings.join(" ")}` : done, warnings.length > 0);
  }

  async function testMacro(slot: number) {
    testing = slot;
    say(`Running button ${slot}…`);
    const reply = await admin.testMacro(slot, savedSlot(slot).command);
    testing = null;
    if (!reply.ok) {
      say(reply.message, true);
      await readMacros();
    } else if (reply.value.phase === "failed") {
      say(`Button ${slot} exited with code ${reply.value.code}.`, true);
    } else {
      say(`Button ${slot} started`);
    }
  }

  async function readDiscord() {
    discord = await admin.discord();
  }

  function savedTeams() {
    if (!shown?.sports) return null;
    const keys = shown.sports.teams.split(",").map((key) => key.trim()).filter(Boolean);
    return keys.filter((key, at) => !follows(keys.slice(0, at), key));
  }

  function follows(keys: string[], key: string) {
    return keys.some((known) => known.toLowerCase() === key.toLowerCase());
  }

  function teamName(key: string) {
    const list = teamLists[key.toLowerCase().split("/")[0]];
    return list?.ok ? list.value.find((team) => team.key === key.toLowerCase())?.name : undefined;
  }

  function teamRow(key: string) {
    const [first, abbr] = key.toUpperCase().split("/", 2);
    const name = teamName(key);
    if (!abbr) return { key, name: key, league: "", label: key };
    return { key, name: name ?? abbr, league: first, label: name ?? `${abbr} ${first}` };
  }

  async function readTeams(id: string) {
    if (teamLists[id]?.ok || listing.includes(id)) return;
    listing.push(id);
    const asked = timesOff;
    const reply = await admin.teams(id);
    if (asked !== timesOff) return;
    listing = listing.filter((other) => other !== id);
    if (reply.ok) teamLists[id] = { ok: true, value: reply.value.teams };
    else if (league === id) teamLists[id] = reply;
  }

  function forgetFailedTeams() {
    timesOff += 1;
    named.clear();
    league = null;
    listing = [];
    for (const [id, list] of Object.entries(teamLists)) if (!list.ok) delete teamLists[id];
  }

  function openLeague(id: string) {
    league = league === id ? null : id;
    if (league) void readTeams(league);
  }

  async function retryTeams(id: string) {
    await readTeams(id);
    await focusFirst([...offered.map((team) => `add-${team.key}`), "retry-teams", `league-${id}`]);
  }

  async function focusFirst(ids: string[]) {
    await tick();
    const held = document.activeElement;
    if (!mounted || (held && held !== document.body && !held.matches(":disabled"))) return;
    const found = ids.map((id) => document.getElementById(id)).find((element) => element && !element.matches(":disabled"));
    (found ?? back)?.focus({ preventScroll: true });
  }

  async function changeTeams(change: (keys: string[]) => string[], focus: string[]) {
    const keys = savedTeams();
    if (!keys) return;
    const next = change(keys);
    if (next.join() === keys.join()) return;
    const saved = save({ sports: { teams: next.join(", ") } });
    await focusFirst(focus);
    await saved;
    await focusFirst(focus);
  }

  function neighbours(keys: string[], key: string) {
    const at = keys.indexOf(key);
    return [...keys.slice(at + 1), ...keys.slice(0, at).reverse()];
  }

  function addTeam(key: string) {
    const focus = neighbours(offered.map((team) => team.key), key).map((other) => `add-${other}`);
    changeTeams((keys) => (keys.length >= MAX_TEAMS || follows(keys, key) ? keys : [...keys, key]), [...focus, `league-${league}`]);
  }

  function removeTeam(key: string) {
    const focus = neighbours(followed, key).map((other) => `remove-${other}`);
    changeTeams((keys) => keys.filter((other) => other !== key), [...focus, `league-${LEAGUES[0]}`]);
  }

  function moveTeam(key: string, by: -1 | 1) {
    const focus = by < 0 ? [`up-${key}`, `down-${key}`] : [`down-${key}`, `up-${key}`];
    changeTeams((keys) => {
      const from = keys.indexOf(key);
      const to = from + by;
      if (from < 0 || to < 0 || to >= keys.length) return keys;
      const next = [...keys];
      [next[from], next[to]] = [next[to], next[from]];
      return next;
    }, focus);
  }

  function adjusted(patch: Patch, saved: Config) {
    for (const [section, fields] of Object.entries(patch)) {
      for (const [key, value] of Object.entries(fields ?? {})) {
        const got = (saved as Record<string, Record<string, unknown>>)[section]?.[key];
        if (got !== value) return got;
      }
    }
    return undefined;
  }

  function choose(event: MouseEvent, already: boolean, patch: Patch) {
    if (already) event.preventDefault();
    else void save(patch);
  }

  async function save(patch: Patch) {
    if (saves) overlapped = true;
    else failures = [];
    saves += 1;
    changes += 1;
    const sent = ++sentSaves;
    chosen = merged(chosen, patch);
    tell?.("Saving…");
    const reply = await admin.save(patch, saveTurn(sent));
    if (reply.ok && sent > shownSave) {
      shownSave = sent;
      config = { ok: true, value: reply.value.config };
    }
    if (!reply.ok || reply.value.warnings.length) chosen = without(chosen, patch);
    reportSave(patch, reply, sent);
    if (!reply.ok) overlapped = true;
    while (saves === 1 && overlapped) {
      const seen = changes;
      const kept = await admin.config();
      if (seen !== changes) continue;
      if (kept.ok) config = kept;
      overlapped = false;
    }
    if (saves === 1) chosen = {};
    saves -= 1;
    if (reply.ok && "discord" in patch) void readDiscord();
  }

  function reportSave(patch: Patch, reply: Reply<Saved>, sent: number) {
    const problem = !reply.ok ? reply.message : reply.value.warnings.join(" ");
    failures = failures.filter((failure) => problem || failure.sent > sent || !replaces(patch, failure.patch));
    if (problem) failures.push({ patch, text: `Not saved. ${problem}`, sent });
    if (problem && tell) void failedSaveShown(saveTurn(sent));
    const failure = failures.at(-1);
    const changed = reply.ok ? adjusted(patch, reply.value.config) : undefined;
    if (failure) tell?.(failure.text, true);
    else if (changed !== undefined) tell?.(`Adjusted to ${changed}`);
    else tell?.("Saved");
  }

  async function reportMissedSave() {
    const missed = await lastFailedSave();
    if (!missed || !mounted) return;
    say(`Not saved. ${missed.message}`, true);
    void failedSaveShown(missed.turn);
  }

  function replaces(patch: Patch, failed: Patch) {
    const sections = patch as Record<string, object | undefined>;
    return Object.entries(failed).every(([section, fields]) => Object.keys(fields ?? {}).every((key) => key in (sections[section] ?? {})));
  }

  async function saveNumber<S extends "knob" | "seek" | "idle" | "device">(section: S, key: keyof Config[S], input: HTMLInputElement) {
    const value = Number(input.value);
    if (input.value.trim() === "" || !Number.isInteger(value)) {
      say(`Enter a whole number from ${input.min} to ${input.max}.`, true);
      if (values) input.value = String(values[section][key]);
      return;
    }
    const typed = input.value;
    await save({ [section]: { [key]: value } });
    if (values && input.value === typed) input.value = String(values[section][key]);
  }

  async function saveDigits(input: HTMLInputElement) {
    const value = input.value.trim();
    if (!/^[0-9]{0,32}$/.test(value)) {
      say("Use digits only, at most 32.", true);
      return;
    }
    const typed = input.value;
    await save({ discord: { client_id: value } });
    if (values && input.value === typed) input.value = values.discord.client_id;
  }

  async function discordAction(action: "connect" | "disconnect") {
    discordBusy = true;
    say(action === "connect" ? "Connecting…" : "Disconnecting…");
    const reply = await admin[action]();
    discordBusy = false;
    if (!reply.ok) say(reply.message, true);
    else say(action === "connect" ? "" : "Disconnected");
    await readDiscord();
  }

  $effect(() => {
    if (!job) return;
    const ticker = window.setInterval(() => (now = Date.now()), 1000);
    return () => window.clearInterval(ticker);
  });

  $effect(() => {
    const present = live.map((row) => row.serial);
    const connected = rows.filter((row) => row.connected).map((row) => row.serial);
    const paused = installBusy;
    untrack(() => {
      if (confirming && !(confirming.action === "uninstall" ? connected : present).includes(confirming.serial)) confirming = null;
      for (const serial of Object.keys(infos)) if (!present.includes(serial)) delete infos[serial];
      for (const serial of Object.keys(shades)) if (!present.includes(serial)) delete shades[serial];
      for (const [serial, left] of Object.entries(leaving)) {
        if (!present.includes(serial) || Date.now() - left.at >= LEAVING_MS) delete leaving[serial];
      }
      if (paused) return;
      for (const serial of present) if (!leaving[serial] && (stale(serial) || values?.device.brightness === 0)) void readInfo(serial);
    });
  });

  $effect(() => {
    if (!values) return;
    if (!values.features.sports) {
      untrack(forgetFailedTeams);
      return;
    }
    const leagues = LEAGUES.filter((id) => followed.some((key) => key.toLowerCase().startsWith(`${id}/`)));
    untrack(() => {
      for (const id of leagues) {
        if (named.has(id)) continue;
        named.add(id);
        void readTeams(id);
      }
    });
  });

  $effect(() => {
    if (!prompt || prompt.at === prompted || !devices) return;
    prompted = prompt.at;
    if (!devices.ok) {
      say(redact(devices.message, identifiers), true);
      return;
    }
    const row = live.find((row) => !leaving[row.serial]);
    if (!row) {
      say("No enrolled Car Thing connected", true);
      return;
    }
    ask(row.serial, prompt.action);
  });

  onMount(() => {
    tell = say;
    void load();
    void reportMissedSave();
    void collectJob();
    void tick().then(() => {
      if (document.activeElement?.id !== "s-carthing") back?.focus();
    });
    const timer = window.setInterval(poll, POLL_MS);
    const commit = () => {
      if (editing()) (document.activeElement as HTMLInputElement).blur();
      brightnessNow();
    };
    window.addEventListener("blur", commit);
    const escape = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      event.preventDefault();
      if (hideHelp()) return;
      if (confirming) void dropQuestion();
      else onback();
    };
    window.addEventListener("keydown", escape, { capture: true });
    return () => {
      mounted = false;
      tell = null;
      brightnessNow();
      window.clearInterval(timer);
      window.clearTimeout(sensorTimer);
      window.removeEventListener("keydown", escape, { capture: true });
      window.removeEventListener("blur", commit);
    };
  });
</script>

{#snippet offHint()}
  {#if gate?.mode === "demo"}
    <p class="hint">Off in demo mode.</p>
  {:else}
    <div class="named">
      <p class="hint">Controls are off.</p>
      <Help label="How to turn on controls">
        {#if controls?.switchable}Turn on Controls above.{:else}Start the service without <code>--read-only</code>.{/if}
      </Help>
    </div>
  {/if}
{/snippet}

{#snippet askPower(action: Power, serial: string)}
  <p class="hint">{action === "reboot" ? "Restart the Car Thing?" : "It stays off until you unplug and replug it."}</p>
  <div class="pair">
    <button type="button" disabled={installBusy || deviceBusy || !gate?.macros} onclick={() => power(action, serial)}>{action === "reboot" ? "Restart" : "Power off"}</button>
    <button type="button" class="quiet" bind:this={keep} onclick={dropQuestion}>Cancel</button>
  </div>
{/snippet}

{#snippet deviceControls(serial: string, info: Reply<DeviceInfo> | undefined)}
  {#if leaving[serial]}
    <p class="hint">{leaving[serial].action === "reboot" ? "Restarting…" : "Powering off…"}</p>
  {:else}
    {#if !info}
      <p class="hint">Reading…</p>
    {:else if !info.ok}
      <p class="hint">{info.unsupported ? "Needs a newer service" : redact(info.message, identifiers)}</p>
    {:else}
      {#each identities(info.value) as { label, value } (label)}
        <p class="field state">
          <span>{label}</span>
          <span class="value">
            <strong>{value ?? "unknown"}</strong>
            {#if value}<button type="button" class="quiet" aria-label="Copy {label}" onclick={() => copy(label, value)}>Copy</button>{/if}
          </span>
        </p>
      {/each}
    {/if}
    {#if values?.device.brightness !== undefined && !(info && !info.ok && info.unsupported)}
      <div class="field brightness">
        <label for="brightness-{serial}">Brightness</label>
        <span class="number">
          <input id="brightness-{serial}" type="range" style:--fill="{shade(serial, info)}%" min="1" max="100" step="1" value={shade(serial, info)} disabled={!gate?.macros} oninput={(event) => (shades[serial] = Number(event.currentTarget.value))} onchange={(event) => brightnessSoon(Number(event.currentTarget.value))} />
          <span class="unit">{shade(serial, info)}%</span>
          <span class="segments"><label><input type="checkbox" checked={automatic(info)} disabled={!gate?.macros} onclick={(event) => chooseAuto(event, serial, info)} />Auto</label></span>
        </span>
      </div>
    {/if}
    {#if confirming?.serial !== serial}
      <div class="pair">
        <button type="button" class="quiet" id="reboot-{serial}" disabled={installBusy || deviceBusy || !gate?.macros} aria-label="Restart {masked(serial)}" onclick={() => ask(serial, "reboot")}>Restart</button>
        <button type="button" class="quiet" id="poweroff-{serial}" disabled={installBusy || deviceBusy || !gate?.macros} aria-label="Power off {masked(serial)}" onclick={() => ask(serial, "poweroff")}>Power off</button>
      </div>
    {/if}
    {#if gate && !gate.macros}{@render offHint()}{/if}
  {/if}
{/snippet}

{#snippet teamPicker()}
  {#if followed.length}
    <ol class="followed" aria-label="Followed teams">
      {#each followedRows as { key, league, name, label }, at (key)}
        <li class="field">
          <span class="team">{name}{#if league}<small>{league}</small>{/if}</span>
          <span class="moves">
            <button type="button" class="quiet icon" id="up-{key}" aria-label="Move {label} up" disabled={at === 0} onclick={() => moveTeam(key, -1)}><Icon path={mdiArrowUp} /></button>
            <button type="button" class="quiet icon" id="down-{key}" aria-label="Move {label} down" disabled={at === followed.length - 1} onclick={() => moveTeam(key, 1)}><Icon path={mdiArrowDown} /></button>
            <button type="button" class="quiet icon" id="remove-{key}" aria-label="Remove {label}" onclick={() => removeTeam(key)}><Icon path={mdiClose} /></button>
          </span>
        </li>
      {/each}
    </ol>
  {/if}
  <div role="group" aria-labelledby="add-teams">
    <p class="field" id="add-teams">Add teams</p>
    <div class="segments leagues">
      {#each LEAGUES as id (id)}
        <label><input type="checkbox" id="league-{id}" checked={league === id} onchange={() => openLeague(id)} />{id.toUpperCase()}</label>
      {/each}
    </div>
    {#if teamsFull}<p class="hint">{MAX_TEAMS} teams at most</p>{/if}
    {#if league && !teamList}
      <p class="hint" role="status">Loading…</p>
    {:else if league && teamList && !teamList.ok}
      <div role="alert">
        <p class="hint">{teamList.unsupported ? "Needs a newer service" : teamList.message}</p>
        <div class="pair"><button type="button" class="quiet" id="retry-teams" aria-busy={listing.includes(league)} onclick={() => retryTeams(league!)}>{listing.includes(league) ? "Loading…" : "Retry"}</button></div>
      </div>
    {:else if league}
      <ul class="teams" aria-label="{league.toUpperCase()} teams">
        {#each offered as team (team.key)}
          <li class="field">
            <span class="team">{team.name}</span>
            <button type="button" class="quiet icon" id="add-{team.key}" aria-label="Add {team.name}" disabled={teamsFull} onclick={() => addTeam(team.key)}><Icon path={mdiPlus} /></button>
          </li>
        {:else}
          <li class="hint">No more teams</li>
        {/each}
      </ul>
    {/if}
  </div>
{/snippet}

<main class="forward">
  <header class="top">
    <button type="button" class="quiet icon" aria-label="Back" bind:this={back} onclick={onback}><Icon path={mdiArrowLeft} /></button>
    <h1>Settings</h1>
  </header>

  {#if !config}
    <p class="hint" role="status">Loading…</p>
  {:else if !values || !shown}
    <div class="sections" role="alert">
      <p>{config.ok ? "" : config.message}</p>
      <button type="button" onclick={load}>Retry</button>
    </div>
  {:else}
    <div class="sections" aria-busy={saving || switching}>
      <section aria-labelledby="s-controls">
        <div class="named">
          <h2 id="s-controls">Controls</h2>
          {#if controls && !controls.switchable && gate && (controls.unit || !gate.macros)}
            <Help label="About controls">
              {#if controls.unit}
                To change it, run <code>systemctl --user edit tuxthing</code> and {gate.macros ? "add" : "remove"} <code>--read-only</code>.
              {:else}
                Start the service without <code>--read-only</code>.
              {/if}
            </Help>
          {/if}
        </div>
        {#if controls?.switchable}
          <div class="field">
            <label for="controls">Control this PC</label>
            <input type="checkbox" role="switch" class="switch" id="controls" name="controls" checked={gate?.macros === true} disabled={installBusy || !gate} aria-disabled={switching} onclick={toggleControls} />
          </div>
          {#if !gate}<p class="hint">Unknown, no answer from the service.</p>{/if}
        {:else}
          <p class="field state" role="status">
            <span>Control this PC</span>
            <strong>{controlLabel()}</strong>
          </p>
        {/if}
        {#if controls?.switchable && gate && gate.mode !== "demo" && gate.macros !== controls.stored && !switching}
          <p class="hint"><span class="warn">The service is still {gate.macros ? "on" : "off"}; {controls.stored ? "on" : "off"} is saved for its next start.</span></p>
        {/if}
      </section>

      <section aria-labelledby="s-lyrics">
        <h2 id="s-lyrics">Lyrics</h2>
        {#if values.features.lyrics === null}
          <div role="group" aria-labelledby="s-lyrics" aria-describedby="lyrics-ask">
            <p id="lyrics-ask">Show synced lyrics on the Car Thing? Track titles, browser videos included, go to lrclib.net.</p>
            <div class="pair">
              <button type="button" disabled={saving} onclick={() => save({ features: { lyrics: true } })}>Turn on</button>
              <button type="button" class="quiet" disabled={saving} onclick={() => save({ features: { lyrics: false } })}>Keep off</button>
            </div>
          </div>
        {:else}
          <label class="field">
            <span>Lyrics page</span>
            <input type="checkbox" role="switch" class="switch" name="lyrics" checked={shown.features.lyrics} onclick={(event) => choose(event, false, { features: { lyrics: !shown.features.lyrics } })} />
          </label>
        {/if}
      </section>

      <section aria-labelledby="s-sports">
        <h2 id="s-sports">Sports</h2>
        {#if values.features.sports === undefined || !values.sports}
          <p class="hint">Needs a newer service</p>
        {:else if values.features.sports === null}
          <div role="group" aria-labelledby="s-sports" aria-describedby="sports-ask">
            <p id="sports-ask">Show live scores of the teams you follow on the Car Thing? They come from ESPN.</p>
            <div class="pair">
              <button type="button" disabled={saving} onclick={() => save({ features: { sports: true } })}>Turn on</button>
              <button type="button" class="quiet" disabled={saving} onclick={() => save({ features: { sports: false } })}>Keep off</button>
            </div>
          </div>
        {:else}
          <label class="field">
            <span>Sports page</span>
            <input type="checkbox" role="switch" class="switch" name="sports" checked={shown.features.sports} onclick={(event) => choose(event, false, { features: { sports: !shown.features.sports } })} />
          </label>
          {#if values.features.sports}
            {@render teamPicker()}
          {/if}
        {/if}
      </section>

      <section aria-labelledby="s-knob">
        <h2 id="s-knob">Knob</h2>
        <label class="field">
          <span>Volume step</span>
          <span class="number"><input type="number" inputmode="numeric" min="1" max="10" step="1" value={values.knob.volume_step} onchange={(event) => saveNumber("knob", "volume_step", event.currentTarget)} /><span class="unit">%</span></span>
        </label>
        <fieldset class="field">
          <legend>Volume of</legend>
          <div class="segments">
            <label><input type="radio" name="target" checked={shown.knob.target === "player"} onclick={(event) => choose(event, shown.knob.target === "player", { knob: { target: "player" } })} />Player</label>
            <label><input type="radio" name="target" checked={shown.knob.target === "system"} onclick={(event) => choose(event, shown.knob.target === "system", { knob: { target: "system" } })} />System</label>
          </div>
        </fieldset>
      </section>

      <section aria-labelledby="s-seek">
        <h2 id="s-seek">Seek</h2>
        <label class="field">
          <span>Step</span>
          <span class="number"><input type="number" inputmode="numeric" min="1" max="30" step="1" value={values.seek.step_s} onchange={(event) => saveNumber("seek", "step_s", event.currentTarget)} /><span class="unit">s</span></span>
        </label>
        <label class="field">
          <span>Leave after idle</span>
          <span class="number"><input type="number" inputmode="numeric" min="1" max="60" step="1" value={values.seek.idle_s} onchange={(event) => saveNumber("seek", "idle_s", event.currentTarget)} /><span class="unit">s</span></span>
        </label>
      </section>

      <section aria-labelledby="s-idle">
        <div class="named">
          <h2 id="s-idle">Idle</h2>
          <Help label="About idle">0 means never.</Help>
        </div>
        <label class="field">
          <span>Clock after pause</span>
          <span class="number"><input type="number" inputmode="numeric" min="0" max="3600" step="1" value={values.idle.auto_clock_s} onchange={(event) => saveNumber("idle", "auto_clock_s", event.currentTarget)} /><span class="unit">s</span></span>
        </label>
        <label class="field">
          <span>Dim after</span>
          <span class="number"><input type="number" inputmode="numeric" min="0" max="240" step="1" value={values.idle.dim_min} onchange={(event) => saveNumber("idle", "dim_min", event.currentTarget)} /><span class="unit">min</span></span>
        </label>
      </section>

      <section aria-labelledby="s-mic">
        <h2 id="s-mic">Microphone</h2>
        <fieldset class="options">
          <legend>Muted by the mic button</legend>
          <label><input type="radio" name="mic" checked={micChosen === ""} onclick={(event) => choose(event, micChosen === "", { mic: { match: "" } })} /><span>System default</span></label>
          {#each mics as mic (mic.name)}
            <label><input type="radio" name="mic" checked={micChosen === mic.description} onclick={(event) => choose(event, micChosen === mic.description, { mic: { match: mic.description } })} /><span>{mic.description}{#if mic.isDefault}<small>Default</small>{/if}</span></label>
          {/each}
          {#if !micListed}<label><input type="radio" name="mic" checked={micChosen === micMatch} onclick={(event) => choose(event, micChosen === micMatch, { mic: { match: micMatch } })} /><span>Matching {micMatch}</span></label>{/if}
        </fieldset>
        {#if !micFound}<p class="hint"><span class="warn">Not connected</span></p>{/if}
      </section>

      <section aria-labelledby="s-discord">
        <h2 id="s-discord">Discord</h2>
        {#if !discord}
          <p class="hint">Checking…</p>
        {:else if !discord.ok && discord.unsupported}
          <p class="hint">Needs a newer service</p>
        {:else}
          <p class="field state" role="status">
            <span>Status</span>
            {#if discord.ok}
              <strong class={{ warn: discord.value.state === "error" }}>{discordLabel(discord.value)}</strong>
            {:else}
              <strong class="warn">Unknown</strong>
            {/if}
          </p>
          {#if discord.ok && discord.value.error}<p class="hint">{discord.value.error}</p>{/if}
          {#if !discord.ok}<p class="hint">{discord.message}</p>{/if}
          <label class="field">
            <span>Voice page</span>
            <input type="checkbox" role="switch" class="switch" name="discord" checked={shown.discord.enabled} onclick={(event) => choose(event, false, { discord: { enabled: !shown.discord.enabled } })} />
          </label>
          <label class="stack">
            <span>Application ID</span>
            <input type="text" inputmode="numeric" autocomplete="off" spellcheck="false" maxlength="32" value={values.discord.client_id} onchange={(event) => saveDigits(event.currentTarget)} />
          </label>
          <div class="pair">
            <button type="button" disabled={!discordReady || discordBusy || discordLinked} onclick={() => discordAction("connect")}>Connect</button>
            <button type="button" class="quiet" disabled={discordBusy || !(discordLinked || values.discord.client_id)} onclick={() => discordAction("disconnect")}>Disconnect</button>
          </div>
        {/if}
      </section>

      <section aria-labelledby="s-carthing">
        <h2 id="s-carthing" tabindex="-1">Car Thing</h2>
        {#if job}
          <p class="field state" role="status">
            <span>{job.action === "install" ? "Installing on" : "Uninstalling from"} {masked(job.serial)}</span>
            <strong>{elapsed(job.started, now)}</strong>
          </p>
          <p class="hint">Takes up to 2 minutes and keeps going if this window closes.</p>
        {/if}
        {#if !devices}
          <p class="hint">Checking…</p>
        {:else if !devices.ok}
          <p class="hint">{devices.unsupported ? "Needs a newer service" : redact(devices.message, identifiers)}</p>
        {:else}
          {#each rows as row (row.serial)}
            <div class="device" id="device-{row.serial}" role="group" tabindex="-1" aria-label="Car Thing {masked(row.serial)}">
              <p class="field state">
                <span>Car Thing {masked(row.serial)}</span>
                <strong>{deviceState(row)}</strong>
              </p>
              {#if confirming?.serial === row.serial && confirming.action === "uninstall"}
                <p class="hint">Restore the stock software on {masked(row.serial)} and forget it?</p>
                <div class="pair">
                  <button type="button" disabled={installBusy} onclick={() => runJob("uninstall", row.serial)}>Uninstall</button>
                  <button type="button" class="quiet" bind:this={keep} onclick={dropQuestion}>Cancel</button>
                </div>
              {:else if confirming?.serial === row.serial && confirming.action !== "uninstall"}
                {@render askPower(confirming.action, row.serial)}
              {:else}
                <div class="pair">
                  {#if !row.enrolled}
                    <button type="button" disabled={installBusy || deviceBusy} aria-label="Set up {masked(row.serial)}" onclick={() => onsetup(row.serial)}>Set up</button>
                    <button type="button" class="quiet" aria-expanded={more === row.serial} aria-label="More for {masked(row.serial)}" onclick={() => (more = more === row.serial ? null : row.serial)}>{more === row.serial ? "Less" : "More"}</button>
                  {:else}
                    {#if row.connected}
                      <button type="button" class="quiet" disabled={installBusy || deviceBusy} aria-label="Install on {masked(row.serial)}" onclick={() => runJob("install", row.serial)}>Install</button>
                    {/if}
                    <button type="button" class="quiet" disabled={installBusy || deviceBusy} aria-label="Forget {masked(row.serial)}" onclick={() => forget(row.serial)}>Forget</button>
                  {/if}
                  {#if row.connected && (row.enrolled || more === row.serial)}
                    <button type="button" class="quiet" id="uninstall-{row.serial}" disabled={installBusy || deviceBusy} aria-label="Uninstall from {masked(row.serial)}" onclick={() => ask(row.serial, "uninstall")}>Uninstall</button>
                  {/if}
                </div>
              {/if}
              {#if row.connected && row.enrolled}
                {@render deviceControls(row.serial, infos[row.serial]?.reply)}
              {/if}
            </div>
          {:else}
            <p class="hint">No Car Thing connected</p>
          {/each}
          {#if otherStates.length}
            <p class="hint">{otherStates.length} other adb {otherStates.length === 1 ? "device" : "devices"} ({otherStates.join(", ")})</p>
          {/if}
        {/if}
        {#if devices && (devices.ok || !devices.unsupported)}
          <div class="pair"><button type="button" class="quiet" disabled={installBusy} onclick={() => onsetup()}>{rows.length ? "Set up another Car Thing" : "Set up a Car Thing"}</button></div>
        {/if}
        <div class="field">
          <div class="named">
            <label for="sleep-after">Screen off after</label>
            <Help label="About Screen off after">Counts from when the PC goes out of reach.</Help>
          </div>
          <span class="number"><input id="sleep-after" type="number" inputmode="numeric" min="1" max="1440" step="1" value={values.device.sleep_after_min} onchange={(event) => saveNumber("device", "sleep_after_min", event.currentTarget)} /><span class="unit">min</span></span>
        </div>
        <label class="field">
          <span>Touch wakes for</span>
          <span class="number"><input type="number" inputmode="numeric" min="5" max="600" step="1" value={values.device.wake_for_s} onchange={(event) => saveNumber("device", "wake_for_s", event.currentTarget)} /><span class="unit">s</span></span>
        </label>
        <div class="field">
          <div class="named">
            <label for="repair">Repair automatically</label>
            <Help label="About Repair automatically">Reinstalls TuxThing on an enrolled Car Thing that lost it.</Help>
          </div>
          <input type="checkbox" role="switch" class="switch" id="repair" name="repair" checked={shown.device.auto_repair} onclick={(event) => choose(event, false, { device: { auto_repair: !shown.device.auto_repair } })} />
        </div>
      </section>

      <section aria-labelledby="s-macros">
        <div class="named">
          <h2 id="s-macros">Macros</h2>
          {#if macros?.ok}<Help label="About macros">Hold 1, 3 or 4 on the Car Thing. Commands start in your home folder.</Help>{/if}
        </div>
        {#if !macros}
          <p class="hint">Checking…</p>
        {:else if !macros.ok}
          <p class="hint">{macros.unsupported ? "Needs a newer service" : macros.message}</p>
        {:else}
          <p class="field state">
            <span>Runs in</span>
            <strong>{macros.value.shell === "powershell" ? "Windows PowerShell" : "sh"}</strong>
          </p>
          <p class="field state">
            <span>Car Thing</span>
            <strong>{!gate ? "Unknown" : gate.macros ? "Can run them" : "Cannot run them"}</strong>
          </p>
          {#if gate && !gate.macros}{@render offHint()}{/if}
          {#if macros.value.error}
            <p class="hint" id="macros-error"><span class="warn">macros.toml can't be read</span></p>
            <p class="hint">{brief(macros.value.error)}. Saving a button here replaces the file and keeps yours as macros.toml.bak.</p>
          {/if}
          {#each SLOTS as slot (slot)}
            {#if drafts[slot]}
              <fieldset class="slot" aria-busy={testing === slot}>
                <legend>Button {slot}</legend>
                <label class="field">
                  <span>Label</span>
                  <input type="text" autocomplete="off" spellcheck="false" maxlength="200" placeholder="Macro {slot}" bind:value={drafts[slot].label} onchange={() => saveMacro(slot)} />
                </label>
                <label class="stack">
                  <span>Command</span>
                  <input type="text" autocomplete="off" spellcheck="false" maxlength="4000" bind:value={drafts[slot].command} onchange={() => saveMacro(slot)} />
                </label>
                <div class="pair">
                  <button type="button" class="quiet" disabled={testing !== null || saving || !savedSlot(slot).command || drafts[slot].command !== savedSlot(slot).command} aria-busy={testing === slot} onclick={() => testMacro(slot)}>{testing === slot ? "Running…" : `Test button ${slot}`}</button>
                </div>
              </fieldset>
            {/if}
          {/each}
        {/if}
      </section>
    </div>
  {/if}

  <p class={["note", { warn: noteWarn }]} role="status">{note}</p>
</main>
