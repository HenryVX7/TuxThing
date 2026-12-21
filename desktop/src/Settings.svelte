<script lang="ts">
  import { onMount, tick } from "svelte";
  import { admin, masked, readControls, readStatus, redact, setControls, type Config, type Controls, type Devices, type Discord, type Input, type Macros, type Patch, type Reply, type Slot } from "./status";

  let { onback }: { onback: () => void } = $props();

  let config = $state<Reply<Config>>();
  let mics = $state<Input[]>([]);
  let discord = $state<Reply<Discord>>();
  let discordBusy = $state(false);
  let saving = $state(false);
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
  let confirming = $state<string | null>(null);
  let serials = $derived(devices?.ok ? [...devices.value.devices.map((d) => d.serial), ...devices.value.enrolled, ...devices.value.other.map((d) => d.serial)] : []);
  let rows = $derived(devices?.ok ? [
    ...devices.value.devices.map((d) => ({ ...d, connected: true })),
    ...devices.value.enrolled.filter((serial) => !devices?.ok || !devices.value.devices.some((d) => d.serial === serial)).map((serial) => ({ serial, enrolled: true, forwarding: false, connected: false })),
  ] : []);
  let otherStates = $derived(devices?.ok ? devices.value.other.map((d) => d.state) : []);

  let values = $derived(config?.ok ? config.value : null);
  let micMatch = $derived(values?.mic.match ?? "");
  let micFound = $derived(!micMatch || mics.some((mic) => mic.description.toLowerCase().includes(micMatch.toLowerCase())));
  let micListed = $derived(!micMatch || mics.some((mic) => mic.description === micMatch));
  let discordReady = $derived(!!values?.discord.enabled && !!values?.discord.client_id);
  let discordLinked = $derived(discord?.ok && ["connected", "reconnecting", "authorizing", "error"].includes(discord.value.state));

  const SLOTS = [1, 3, 4];
  const JOB_KEY = "tuxthing.deviceJob";
  const RESULT_KEY = "tuxthing.deviceResult";
  const JOB_LIMIT_MS = 150_000;
  const RESULT_KEEP_MS = 600_000;

  type Job = { action: "install" | "uninstall"; device: string; started: number };

  function storedJob(): Job | null {
    try {
      const found = JSON.parse(localStorage.getItem(JOB_KEY) ?? "null") as Job | null;
      if (found && Date.now() - found.started < JOB_LIMIT_MS) return found;
    } catch {}
    localStorage.removeItem(JOB_KEY);
    return null;
  }

  function storedResult() {
    try {
      const found = JSON.parse(localStorage.getItem(RESULT_KEY) ?? "null") as { text: string; warn: boolean; at: number } | null;
      localStorage.removeItem(RESULT_KEY);
      if (found && Date.now() - found.at < RESULT_KEEP_MS) say(found.text, found.warn);
    } catch {}
  }

  function elapsed(started: number) {
    const seconds = Math.max(0, Math.floor((now - started) / 1000));
    return `${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, "0")}`;
  }

  function deviceState(row: { connected: boolean; enrolled: boolean; forwarding: boolean }) {
    if (!row.connected) return "Not connected";
    if (row.forwarding) return "In use";
    return row.enrolled ? "Enrolled" : "Not enrolled";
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
    const [settings, inputs] = await Promise.all([admin.config(), admin.mics()]);
    config = settings;
    if (inputs.ok) mics = inputs.value;
    await Promise.all([readDiscord(), readMacros(), readDevices(), readControlState()]);
  }

  async function readControlState() {
    controls = await readControls();
  }

  function controlLabel() {
    if (!gate) return "Unknown";
    if (gate.mode === "demo") return "Demo mode";
    return gate.macros ? "On" : "Off";
  }

  function chooseControls(event: MouseEvent, allow: boolean) {
    event.preventDefault();
    if (gate?.macros !== allow) void switchControls(allow);
  }

  async function switchControls(allow: boolean) {
    switching = true;
    say("Restarting the service…");
    const reply = await setControls(allow);
    switching = false;
    if ("status" in reply) {
      gate = { macros: reply.status.macros, mode: reply.status.mode };
      say(allow ? "Controls on. The Car Thing reconnects." : "Controls off. The Car Thing reconnects.");
    } else {
      say(reply.message, true);
      const status = await readStatus();
      gate = "status" in status ? { macros: status.status.macros, mode: status.status.mode } : null;
    }
    await readControlState();
  }

  async function readDevices() {
    devices = await admin.devices();
  }

  async function deviceAction(action: "enroll" | "forget", serial: string) {
    deviceBusy = true;
    say(action === "enroll" ? "Enrolling…" : "Forgetting…");
    const reply = await admin[action](serial);
    deviceBusy = false;
    if (reply.ok) say(action === "enroll" ? `Enrolled ${masked(serial)}.` : `Forgot ${masked(serial)}. Unplug it to disconnect.`);
    else say(redact(reply.message, serials), true);
    await readDevices();
  }

  async function runJob(action: Job["action"], serial: string) {
    confirming = null;
    const known = [...serials];
    const started: Job = { action, device: masked(serial), started: Date.now() };
    job = started;
    now = started.started;
    localStorage.setItem(JOB_KEY, JSON.stringify(started));
    say(action === "install" ? "Installing…" : "Uninstalling…");
    const reply = action === "install" ? await admin.install(serial) : await admin.uninstall(serial);
    localStorage.removeItem(JOB_KEY);
    job = null;
    const done = action === "install" ? `Installed on ${masked(serial)}.` : `Uninstalled from ${masked(serial)}.`;
    const text = reply.ok ? [done, ...reply.value.warnings].join(" ") : `${action === "install" ? "Install" : "Uninstall"} failed. ${reply.message}`;
    const result = { text: redact(text, known), warn: !reply.ok || reply.value.warnings.length > 0, at: Date.now() };
    localStorage.setItem(RESULT_KEY, JSON.stringify(result));
    say(result.text, result.warn);
    await readDevices();
  }

  function savedSlot(slot: number): Slot {
    return macros?.ok ? (macros.value.slots[slot] ?? { label: "", command: "" }) : { label: "", command: "" };
  }

  async function readMacros() {
    const [reply, status] = await Promise.all([admin.macros(), readStatus()]);
    macros = reply;
    if ("status" in status) gate = { macros: status.status.macros, mode: status.status.mode };
    if (reply.ok) drafts = Object.fromEntries(SLOTS.map((slot) => [slot, { ...savedSlot(slot) }]));
  }

  async function saveMacro(slot: number) {
    const draft = drafts[slot];
    const saved = savedSlot(slot);
    if (draft.label === saved.label && draft.command === saved.command) return;
    if (!draft.command.trim() && !saved.command) {
      if (draft.label.trim()) say(`Add a command to keep button ${slot}.`);
      return;
    }
    saving = true;
    say("Saving…");
    const reply = await admin.saveMacro(slot, { label: draft.label, command: draft.command });
    saving = false;
    if (!reply.ok) {
      say(`Not saved. ${reply.message}`, true);
      return;
    }
    macros = reply;
    drafts[slot] = { ...savedSlot(slot) };
    say(draft.command.trim() ? "Saved" : `Button ${slot} cleared`);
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

  function adjusted(patch: Patch, saved: Config) {
    for (const [section, fields] of Object.entries(patch)) {
      for (const [key, value] of Object.entries(fields ?? {})) {
        const got = (saved as Record<string, Record<string, unknown>>)[section]?.[key];
        if (got !== value) return got;
      }
    }
    return undefined;
  }

  function choose(event: MouseEvent, chosen: boolean, patch: Patch) {
    event.preventDefault();
    if (!chosen) void save(patch);
  }

  async function save(patch: Patch) {
    saving = true;
    say("Saving…");
    const reply = await admin.save(patch);
    saving = false;
    if (!reply.ok) {
      say(`Not saved. ${reply.message}`, true);
      config = await admin.config();
      return;
    }
    config = { ok: true, value: reply.value.config };
    const changed = adjusted(patch, reply.value.config);
    if (reply.value.warnings.length) say(`Not saved. ${reply.value.warnings.join(" ")}`, true);
    else if (changed !== undefined) say(`Adjusted to ${changed}`);
    else say("Saved");
    if ("discord" in patch) void readDiscord();
  }

  function saveNumber<S extends "knob" | "seek" | "idle" | "device">(section: S, key: keyof Config[S], input: HTMLInputElement) {
    const value = Number(input.value);
    if (input.value.trim() === "" || !Number.isInteger(value)) {
      say(`Enter a whole number from ${input.min} to ${input.max}.`, true);
      if (values) input.value = String(values[section][key]);
      return;
    }
    void save({ [section]: { [key]: value } });
  }

  function saveDigits(input: HTMLInputElement) {
    const value = input.value.trim();
    if (!/^[0-9]{0,32}$/.test(value)) {
      say("Use digits only, at most 32.", true);
      return;
    }
    void save({ discord: { client_id: value } });
  }

  async function discordAction(action: "connect" | "disconnect") {
    discordBusy = true;
    say(action === "connect" ? "Connecting…" : "Disconnecting…");
    const reply = await admin[action]();
    discordBusy = false;
    say(reply.ok ? "" : reply.message, !reply.ok);
    await readDiscord();
  }

  $effect(() => {
    if (!job) return;
    const ticker = window.setInterval(() => {
      now = Date.now();
      if (job && now - job.started >= JOB_LIMIT_MS) {
        job = null;
        localStorage.removeItem(JOB_KEY);
        void readDevices();
      }
    }, 1000);
    return () => window.clearInterval(ticker);
  });

  onMount(() => {
    job = storedJob();
    void load();
    storedResult();
    void tick().then(() => back?.focus());
    const timer = window.setInterval(async () => {
      if (switching) return;
      const inputs = await admin.mics();
      if (inputs.ok) mics = inputs.value;
      if (!discord || discord.ok || !discord.unsupported) await readDiscord();
      if (!document.hidden && !deviceBusy && (!devices || devices.ok || !devices.unsupported)) await readDevices();
    }, 5000);
    const commit = () => {
      const field = document.activeElement;
      if (field instanceof HTMLInputElement && (field.type === "number" || field.type === "text")) field.blur();
    };
    window.addEventListener("blur", commit);
    const escape = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      event.preventDefault();
      if (confirming) confirming = null;
      else onback();
    };
    window.addEventListener("keydown", escape, { capture: true });
    return () => {
      window.clearInterval(timer);
      window.removeEventListener("keydown", escape, { capture: true });
      window.removeEventListener("blur", commit);
    };
  });
</script>

<main class="settings">
  <header class="top">
    <button type="button" class="quiet" bind:this={back} onclick={onback}>Back</button>
    <h1>Settings</h1>
  </header>

  {#if !config}
    <p class="hint" role="status">Loading…</p>
  {:else if !values}
    <div class="sections" role="alert">
      <p>{config.ok ? "" : config.message}</p>
      <button type="button" onclick={load}>Retry</button>
    </div>
  {:else}
    <div class="sections" aria-busy={saving || switching}>
      <section aria-labelledby="s-controls">
        <h2 id="s-controls">Controls</h2>
        {#if controls?.switchable}
          <fieldset class="field" disabled={switching || !!job}>
            <legend>Control this PC</legend>
            <div class="segments">
              <label><input type="radio" name="controls" checked={gate?.macros === true} onclick={(event) => chooseControls(event, true)} />On</label>
              <label><input type="radio" name="controls" checked={gate?.macros === false} onclick={(event) => chooseControls(event, false)} />Off</label>
            </div>
          </fieldset>
        {:else}
          <p class="field state" role="status">
            <span>Control this PC</span>
            <strong>{controlLabel()}</strong>
          </p>
        {/if}
        {#if controls?.switchable && gate && gate.mode !== "demo" && gate.macros !== controls.stored && !switching}
          <p class="hint"><span class="warn">The service is still {gate.macros ? "on" : "off"}; {controls.stored ? "on" : "off"} is saved for its next start.</span></p>
        {:else if controls?.unit}
          <p class="hint">To change it, run systemctl --user edit tuxthing and {gate?.macros === false ? "remove" : "add"} --read-only.</p>
        {:else if controls && !controls.switchable}
          <p class="hint">Start the service without --read-only.</p>
        {/if}
      </section>

      <section aria-labelledby="s-lyrics">
        <h2 id="s-lyrics">Lyrics</h2>
        {#if values.features.lyrics === null}
          <div class="ask" role="group" aria-labelledby="s-lyrics" aria-describedby="lyrics-ask">
            <p id="lyrics-ask">Show synced lyrics on the Car Thing? Track titles, browser videos included, go to lrclib.net.</p>
            <div class="pair">
              <button type="button" disabled={saving} onclick={() => save({ features: { lyrics: true } })}>Turn on</button>
              <button type="button" class="quiet" disabled={saving} onclick={() => save({ features: { lyrics: false } })}>Keep off</button>
            </div>
          </div>
        {:else}
          <fieldset class="field">
            <legend>Lyrics page</legend>
            <div class="segments">
              <label><input type="radio" name="lyrics" checked={values.features.lyrics} onclick={(event) => choose(event, !!values.features.lyrics, { features: { lyrics: true } })} />On</label>
              <label><input type="radio" name="lyrics" checked={!values.features.lyrics} onclick={(event) => choose(event, !values.features.lyrics, { features: { lyrics: false } })} />Off</label>
            </div>
          </fieldset>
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
            <label><input type="radio" name="target" checked={values.knob.target === "player"} onclick={(event) => choose(event, values.knob.target === "player", { knob: { target: "player" } })} />Player</label>
            <label><input type="radio" name="target" checked={values.knob.target === "system"} onclick={(event) => choose(event, values.knob.target === "system", { knob: { target: "system" } })} />System</label>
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
        <h2 id="s-idle">Idle</h2>
        <label class="field">
          <span>Clock after pause</span>
          <span class="number"><input type="number" inputmode="numeric" min="0" max="3600" step="1" value={values.idle.auto_clock_s} onchange={(event) => saveNumber("idle", "auto_clock_s", event.currentTarget)} /><span class="unit">s</span></span>
        </label>
        <label class="field">
          <span>Dim after</span>
          <span class="number"><input type="number" inputmode="numeric" min="0" max="240" step="1" value={values.idle.dim_min} onchange={(event) => saveNumber("idle", "dim_min", event.currentTarget)} /><span class="unit">min</span></span>
        </label>
        <p class="hint">0 means never.</p>
      </section>

      <section aria-labelledby="s-mic">
        <h2 id="s-mic">Microphone</h2>
        <fieldset class="options">
          <legend>Muted by the mic button</legend>
          <label><input type="radio" name="mic" checked={micMatch === ""} onclick={(event) => choose(event, micMatch === "", { mic: { match: "" } })} /><span>System default</span></label>
          {#each mics as mic (mic.name)}
            <label><input type="radio" name="mic" checked={micMatch === mic.description} onclick={(event) => choose(event, micMatch === mic.description, { mic: { match: mic.description } })} /><span>{mic.description}{#if mic.isDefault}<small>Default</small>{/if}</span></label>
          {/each}
          {#if !micListed}<label><input type="radio" name="mic" checked /><span>Matching {micMatch}</span></label>{/if}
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
          <fieldset class="field">
            <legend>Voice page</legend>
            <div class="segments">
              <label><input type="radio" name="discord" checked={values.discord.enabled} onclick={(event) => choose(event, values.discord.enabled, { discord: { enabled: true } })} />On</label>
              <label><input type="radio" name="discord" checked={!values.discord.enabled} onclick={(event) => choose(event, !values.discord.enabled, { discord: { enabled: false } })} />Off</label>
            </div>
          </fieldset>
          <label class="stack">
            <span>Application ID</span>
            <input type="text" inputmode="numeric" autocomplete="off" spellcheck="false" maxlength="32" value={values.discord.client_id} onchange={(event) => saveDigits(event.currentTarget)} />
          </label>
          <div class="pair">
            <button type="button" disabled={!discordReady || discordBusy || discordLinked} onclick={() => discordAction("connect")}>Connect</button>
            <button type="button" class="quiet" disabled={discordBusy || !discordLinked} onclick={() => discordAction("disconnect")}>Disconnect</button>
          </div>
        {/if}
      </section>

      <section aria-labelledby="s-carthing">
        <h2 id="s-carthing">Car Thing</h2>
        {#if job}
          <p class="field state" role="status">
            <span>{job.action === "install" ? "Installing on" : "Uninstalling from"} {job.device}</span>
            <strong>{elapsed(job.started)}</strong>
          </p>
          <p class="hint">Takes up to 2 minutes and keeps going if this window closes.</p>
        {/if}
        {#if !devices}
          <p class="hint">Checking…</p>
        {:else if !devices.ok}
          <p class="hint">{devices.unsupported ? "Needs a newer service" : redact(devices.message, serials)}</p>
        {:else}
          {#each rows as row (row.serial)}
            <div class="device" role="group" aria-label="Car Thing {masked(row.serial)}">
              <p class="field state">
                <span>Car Thing {masked(row.serial)}</span>
                <strong>{deviceState(row)}</strong>
              </p>
              {#if confirming === row.serial}
                <p class="hint">Restore the stock software on {masked(row.serial)} and forget it?</p>
                <div class="pair">
                  <button type="button" disabled={!!job} onclick={() => runJob("uninstall", row.serial)}>Uninstall</button>
                  <button type="button" class="quiet" onclick={() => (confirming = null)}>Keep it</button>
                </div>
              {:else}
                <div class="pair">
                  {#if row.connected}
                    <button type="button" class="quiet" disabled={!!job || deviceBusy} aria-label="Install on {masked(row.serial)}" onclick={() => runJob("install", row.serial)}>Install</button>
                  {/if}
                  {#if row.enrolled}
                    <button type="button" class="quiet" disabled={!!job || deviceBusy} aria-label="Forget {masked(row.serial)}" onclick={() => deviceAction("forget", row.serial)}>Forget</button>
                  {:else}
                    <button type="button" class="quiet" disabled={!!job || deviceBusy} aria-label="Enroll {masked(row.serial)}" onclick={() => deviceAction("enroll", row.serial)}>Enroll</button>
                  {/if}
                  {#if row.connected}
                    <button type="button" class="quiet" disabled={!!job || deviceBusy} aria-label="Uninstall from {masked(row.serial)}" onclick={() => (confirming = row.serial)}>Uninstall</button>
                  {/if}
                </div>
              {/if}
            </div>
          {:else}
            <p class="hint">No Car Thing connected</p>
          {/each}
          {#if otherStates.length}
            <p class="hint">{otherStates.length} other adb {otherStates.length === 1 ? "device" : "devices"} ({otherStates.join(", ")})</p>
          {/if}
        {/if}
        <label class="field">
          <span>Screen off after</span>
          <span class="number"><input type="number" inputmode="numeric" min="1" max="1440" step="1" value={values.device.sleep_after_min} onchange={(event) => saveNumber("device", "sleep_after_min", event.currentTarget)} /><span class="unit">min</span></span>
        </label>
        <label class="field">
          <span>Touch wakes for</span>
          <span class="number"><input type="number" inputmode="numeric" min="5" max="600" step="1" value={values.device.wake_for_s} onchange={(event) => saveNumber("device", "wake_for_s", event.currentTarget)} /><span class="unit">s</span></span>
        </label>
        <fieldset class="field">
          <legend>Repair automatically</legend>
          <div class="segments">
            <label><input type="radio" name="repair" checked={values.device.auto_repair} onclick={(event) => choose(event, values.device.auto_repair, { device: { auto_repair: true } })} />On</label>
            <label><input type="radio" name="repair" checked={!values.device.auto_repair} onclick={(event) => choose(event, !values.device.auto_repair, { device: { auto_repair: false } })} />Off</label>
          </div>
        </fieldset>
        <p class="hint">Screen off counts from when the PC goes out of reach. Repair reinstalls TuxThing on an enrolled Car Thing that lost it.</p>
      </section>

      <section aria-labelledby="s-macros">
        <h2 id="s-macros">Macros</h2>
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
            <strong>{gate?.macros ? "Can run them" : "Cannot run them"}</strong>
          </p>
          <p class="hint">
            {#if gate?.macros}
              Hold 1, 3 or 4 on the Car Thing. Commands start in your home folder.
            {:else if gate?.mode === "demo"}
              Off in demo mode.
            {:else if controls?.switchable}
              Turn on Controls above.
            {:else}
              Start the service without --read-only.
            {/if}
          </p>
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
