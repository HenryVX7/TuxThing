<script lang="ts">
  import { onMount, tick } from "svelte";
  import { mdiArrowLeft, mdiCheck, mdiClose } from "@mdi/js";
  import Help, { hideHelp } from "./Help.svelte";
  import HoldButtons from "./HoldButtons.svelte";
  import Icon from "./Icon.svelte";
  import OpenPage from "./OpenPage.svelte";
  import { admin, elapsed, masked, readStatus, redact, takeDeviceJob, type Devices, type Flow, type Job, type Reply, type Step } from "./status";

  let { flow, onmove, onleave }: { flow: Flow; onmove: (flow: Flow) => void; onleave: () => void } = $props();

  const STEPS: Step[] = ["start", "firmware", "flash", "plug", "install"];
  const LOOK_MS = 2000;
  const SLOW_MS = 30_000;
  const WRONG_FIRMWARE = "can't work with the firmware";

  let devices = $state<Reply<Devices>>();
  let job = $state<Job | null>(null);
  let failure = $state<{ text: string; firmware: boolean } | null>(null);
  let warnings = $state<string[]>([]);
  let told = $state("");
  let slow = $state(false);
  let repairing = $state(false);
  let unsure = $state(false);
  let now = $state(Date.now());
  let way = $state("");
  let untouched = true;
  let arriving = true;
  let looking = false;
  let ownJob = false;
  let mounted = true;

  let at = $derived(STEPS.indexOf(flow.step) + 1);
  let refusedHere = $derived(!!flow.refused && !!devices?.ok && devices.value.devices.some((device) => device.serial === flow.refused));
  let already = $derived(devices?.ok ? devices.value.devices.find((device) => device.enrolled && flow.known?.includes(device.serial)) : undefined);
  let denied = $derived(!!devices?.ok && devices.value.other.some((device) => device.state === "no permissions"));
  let several = $derived(!!flow.serial && !!devices?.ok && new Set([...devices.value.enrolled, flow.serial]).size > 1);
  let name = $derived(masked(flow.serial ?? ""));

  function plain(message: string) {
    const text = redact(message.replace(/^Service error: /, ""), flow.serial ? [flow.serial] : []).trim();
    return /[.!?]$/.test(text) ? text : `${text}.`;
  }

  async function toHeading() {
    await tick();
    document.getElementById("setup-title")?.focus({ preventScroll: true });
  }

  function go(step: Step, more: Partial<Flow> = {}, back = false) {
    untouched = false;
    arriving = step === "plug";
    failure = null;
    repairing = false;
    unsure = false;
    way = back ? "back" : "forward";
    onmove({ ...flow, ...more, step });
    void toHeading();
  }

  function move(step: Step, more: Partial<Flow> = {}) {
    told = "";
    go(step, more);
  }

  function goBack() {
    if (job) return;
    told = "";
    if (flow.step === "firmware") go("start", {}, true);
    else if (flow.step === "flash") go("firmware", {}, true);
    else if (flow.step === "plug" || flow.step === "install") {
      const left = flow.step === "install" && flow.serial ? [flow.serial] : [];
      go(flow.flashing ? "flash" : "start", { known: [...(flow.known ?? []), ...left] }, true);
    }
    else onleave();
  }

  function found(serial: string, prior: Flow["prior"]) {
    told = `Found Car Thing ${masked(serial)}.`;
    go("install", { serial, prior, refused: null });
  }

  async function look() {
    const waits = flow.step === "done" || flow.step === "plug" || flow.step === "install" || untouched || !!flow.refused || !flow.known || flow.known.length > 0;
    if (looking || job || ownJob || (flow.step === "done" && devices) || !waits || document.hidden) return;
    looking = true;
    const reply = await admin.devices();
    const enrolled = reply.ok && reply.value.devices.some((device) => device.enrolled);
    const answer = enrolled ? await readStatus() : null;
    looking = false;
    if (!mounted || job || ownJob) return;
    devices = reply;
    if (!reply.ok) return;
    const opening = untouched;
    untouched = false;
    const listed = reply.value.devices;
    const present = (serial: string) => listed.some((device) => device.serial === serial);
    const status = answer && "status" in answer ? answer.status : null;
    const inUse = (serial: string) => !!status?.device && status.forwarding.length === 1 && status.forwarding[0] === serial;
    const noted = flow.known ?? listed.filter((device) => device.enrolled).map((device) => device.serial);
    const before = flow.step === "plug" && arriving ? listed.filter((device) => device.enrolled && inUse(device.serial)).map((device) => device.serial) : [];
    if (flow.step === "plug") arriving = false;
    const known = [...new Set([...noted.filter((serial) => present(serial) || flow.used.includes(serial)), ...before])];
    const used = known.filter((serial) => flow.used.includes(serial) || (!!status?.device && status.forwarding.includes(serial)));
    const refused = flow.refused && present(flow.refused) ? flow.refused : null;
    if (refused !== flow.refused || known.join() !== flow.known?.join() || used.join() !== flow.used.join()) onmove({ ...flow, known, used, refused });
    if (flow.step === "done") return;
    if (flow.step === "install") {
      const mine = listed.find((device) => device.serial === flow.serial);
      repairing = !!mine?.enrolled && !!status?.working.includes(mine.serial);
      if (repairing && failure) {
        failure = null;
        onmove({ ...flow, prior: "found" });
        void toHeading();
      }
      unsure = flow.prior === "found" && !!mine?.enrolled && !!status?.device && status.forwarding.length > 1 && status.forwarding.includes(mine.serial);
      if (mine?.enrolled && (!flow.prior || (flow.prior === "found" && !failure && inUse(mine.serial)))) go("done");
      else if (!mine && !failure) {
        told = "The Car Thing was unplugged.";
        go("plug", {}, true);
      }
      return;
    }
    if (flow.step !== "plug" && !opening) return;
    const next = listed.find((device) => device.serial !== refused && (!known.includes(device.serial) || (flow.step === "plug" && !device.enrolled)));
    if (!next) return;
    if (next.enrolled && inUse(next.serial)) {
      told = `Car Thing ${masked(next.serial)} is set up.`;
      go("done", { serial: next.serial });
    } else {
      found(next.serial, next.enrolled ? "found" : null);
    }
  }

  async function finish(reply: NonNullable<Job["reply"]>) {
    ownJob = true;
    const list = reply.ok ? null : await admin.devices();
    if (!mounted) return;
    ownJob = false;
    job = null;
    if (reply.ok) {
      warnings = reply.value.warnings.map(plain);
      go("done");
      return;
    }
    if (list?.ok) devices = list;
    const firmware = reply.message.includes(WRONG_FIRMWARE);
    const unplugged = !!list?.ok && !list.value.devices.some((device) => device.serial === flow.serial);
    const text = firmware
      ? "TuxThing can't work with this Car Thing's firmware. Nothing was changed."
      : unplugged
        ? "The Car Thing was unplugged. Plug it in and try again."
        : plain(reply.message);
    failure = { text, firmware };
    void toHeading();
  }

  async function install() {
    const { serial } = flow;
    if (!serial || job) return;
    told = "";
    failure = null;
    ownJob = true;
    now = Date.now();
    job = { action: "install", serial, started: now, reply: null };
    void toHeading();
    const reply = await admin.install(serial);
    if (!mounted) return;
    void takeDeviceJob(serial);
    await finish(reply);
  }

  async function collect() {
    if (flow.step !== "install" || ownJob) return;
    const kept = await takeDeviceJob(flow.serial);
    if (!mounted || ownJob) return;
    if (kept?.reply) {
      job = kept;
      await finish(kept.reply);
      return;
    }
    const started = !job && !!kept;
    job = kept;
    now = Date.now();
    if (started) void toHeading();
  }

  async function poll() {
    if (job && !ownJob) await collect();
    await look();
  }

  $effect(() => {
    if (flow.step !== "plug") return;
    slow = false;
    const timer = window.setTimeout(() => (slow = true), SLOW_MS);
    return () => window.clearTimeout(timer);
  });

  $effect(() => {
    if (!job) return;
    const ticker = window.setInterval(() => (now = Date.now()), 1000);
    return () => window.clearInterval(ticker);
  });

  onMount(() => {
    void toHeading();
    void collect().then(look);
    const timer = window.setInterval(poll, LOOK_MS);
    const escape = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      event.preventDefault();
      if (!hideHelp()) goBack();
    };
    window.addEventListener("keydown", escape, { capture: true });
    return () => {
      mounted = false;
      window.clearInterval(timer);
      window.removeEventListener("keydown", escape, { capture: true });
    };
  });
</script>

{#snippet title(text: string)}
  <h1 id="setup-title" tabindex="-1" aria-describedby="setup-at setup-text">{text}</h1>
{/snippet}

<main class="setup forward">
  <header class="top">
    {#if flow.step !== "start" && flow.step !== "done"}
      <button type="button" class="quiet icon" aria-label="Back" disabled={!!job} onclick={goBack}><Icon path={mdiArrowLeft} /></button>
    {/if}
    {#if at}
      <span class="dots" aria-hidden="true">{#each STEPS as step, index (step)}<i class={{ on: index + 1 === at }}></i>{/each}</span>
      <span class="visually-hidden" id="setup-at">Step {at} of {STEPS.length}</span>
    {/if}
    {#if flow.step !== "done"}
      <button type="button" class="quiet icon leave" aria-label="Close the setup" disabled={!!job} onclick={onleave}><Icon path={mdiClose} /></button>
    {/if}
  </header>
  <p class="visually-hidden" role="status">{told}</p>

  {#key flow.step}
    <div class={["step", way]}>
      {#if flow.step === "start"}
        {@render title("Set up your Car Thing")}
        <p id="setup-text">Does it still run Spotify's software?</p>
        <button type="button" class="choice" onclick={() => move("firmware", { flashing: true })}><strong>Yes, it starts Spotify</strong><small>It needs other firmware first.</small></button>
        <button type="button" class="choice" onclick={() => move("plug", { flashing: false })}><strong>No, it's already flashed</strong><small>Just plug it in.</small></button>
      {:else if flow.step === "firmware"}
        {@render title("Download the firmware")}
        <div class="file" id="setup-text">
          <strong>8.9.2-thinglabs.zip</strong>
          <span>307 MB. Leave it zipped.</span>
        </div>
        <OpenPage page="firmware" name="thingify.tools" />
      {:else if flow.step === "flash"}
        <div class="named">
          {@render title("Flash it with Terbium")}
          <Help label="About flashing">
            The browser asks for the device twice: first as GX-CHIP, then under another name. If it isn't listed, open “Don't see your device?” in Terbium. “Factory Reset to Spotify” there brings back the original software.
          </Help>
        </div>
        <p id="setup-text">Terbium is a community project, not part of TuxThing. Flashing wipes the Car Thing.</p>
        <p>In Chrome or Edge, choose the zip from your computer. Terbium's own list doesn't have it.</p>
        <OpenPage page="terbium" name="terbium.app" />
        <HoldButtons />
        <p>Unplug the Car Thing, then hold 1 and 4 while you plug it in. A black screen means it worked. If Spotify starts, try again.</p>
      {:else if flow.step === "plug"}
        {@render title(flow.flashing ? "Plug it in again" : "Plug it in")}
        <p id="setup-text">{flow.flashing ? "Unplug the Car Thing, then plug it in without holding any buttons." : "Connect the Car Thing to this PC over USB, without holding any buttons."}</p>
        {#if devices && !devices.ok}
          <p class="warn" role="alert">{plain(devices.message)}</p>
        {:else if refusedHere}
          <div class="file">
            <span>Car Thing {masked(flow.refused!)} is connected.</span>
            <button type="button" onclick={() => move("install", { serial: flow.refused, prior: null, refused: null })}>Try it again</button>
          </div>
        {:else}
          <p class="file" role="status">Looking for the Car Thing…</p>
          {#if already}
            <div class="file">
              <span>Car Thing {masked(already.serial)} was set up before.</span>
              <span class="pair">
                <button type="button" class="quiet" onclick={() => move("done", { serial: already.serial })}>Done</button>
                <button type="button" class="quiet" onclick={() => move("install", { serial: already.serial, prior: "asked" })}>Set it up again</button>
              </span>
            </div>
          {:else if denied}
            <p>This PC can't open one of its USB devices yet. If that is the Car Thing, unplug it and plug it in again.</p>
          {:else if slow}
            <div class="slow" role="status">
              <p>Nothing yet? Try another cable or USB port. If Spotify starts, it still needs the firmware.</p>
              <button type="button" class="quiet" onclick={() => move("firmware", { flashing: true })}>Get the firmware</button>
            </div>
          {/if}
        {/if}
      {:else if flow.step === "install"}
        {#if job}
          {@render title("Setting it up…")}
          <p class="file running"><span>Car Thing {name}</span><strong>{elapsed(job.started, now)}</strong></p>
          <p id="setup-text">Takes up to 2 minutes and keeps going if this window closes.</p>
        {:else if failure}
          {@render title("Setup didn't work")}
          <p id="setup-text">{failure.text}</p>
          <div class="pair">
            {#if failure.firmware}
              <button type="button" onclick={() => move("firmware", { flashing: true, refused: flow.serial })}>Get the firmware</button>
            {:else}
              <button type="button" onclick={install}>Try again</button>
            {/if}
          </div>
        {:else}
          {@render title("Found your Car Thing")}
          {#if repairing}
            <p id="setup-text">TuxThing is already setting up {name} by itself.</p>
          {:else if unsure}
            <p id="setup-text">Car Thing {name} is connected and was set up before.</p>
            <div class="pair">
              <button type="button" onclick={() => move("done")}>Done</button>
              <button type="button" class="quiet" onclick={install}>Set it up again</button>
            </div>
          {:else}
            <p id="setup-text">Car Thing {name} is connected.</p>
            <div class="pair"><button type="button" onclick={install}>Set up</button></div>
          {/if}
        {/if}
      {:else}
        <span class="badge on"><Icon path={mdiCheck} /></span>
        {@render title(several ? `Car Thing ${name} is ready` : "Your Car Thing is ready")}
        <p id="setup-text">Play something on this PC and it shows up on the screen.</p>
        {#each warnings as warning (warning)}<p class="hint">{warning}</p>{/each}
        <div class="pair"><button type="button" onclick={onleave}>Done</button></div>
      {/if}
    </div>
  {/key}

  {#if flow.step === "firmware" || flow.step === "flash"}
    <nav class="bar" aria-label="Setup">
      <button type="button" class="quiet next" onclick={() => move(flow.step === "firmware" ? "flash" : "plug")}>Next</button>
    </nav>
  {/if}
</main>
