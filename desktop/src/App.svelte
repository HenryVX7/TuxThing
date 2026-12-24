<script lang="ts">
  import { onMount, tick } from "svelte";
  import { mdiChevronUp, mdiLink, mdiLinkOff, mdiMicrophone, mdiMicrophoneOff, mdiVolumeHigh, mdiVolumeOff } from "@mdi/js";
  import { admin, desktopChecks, keepSetup, neverOffer, readSetup, readStatus, serviceHelp, takeDevicePrompt, withoutSid, type Check, type Flow, type Help, type Power, type Reply } from "./status";
  import Copyable from "./Copyable.svelte";
  import Icon from "./Icon.svelte";
  import Settings from "./Settings.svelte";
  import Logs from "./Logs.svelte";
  import Setup from "./Setup.svelte";

  let result = $state<Awaited<ReturnType<typeof readStatus>>>();
  let status = $derived(result && "status" in result ? result.status : null);
  let title = $derived(status?.player?.title || status?.player?.name || "Untitled");
  let source = $derived([
    status?.player?.status !== "Playing" && status?.player?.status,
    status?.player?.artist,
    status?.player?.title && status.player.name,
  ].filter(Boolean).join(", "));
  let output = $derived(status?.volume.target === "player" ? status.volume.name : "System");
  let failure = $derived(result && "message" in result ? result : null);
  let help = $state<Help | null>(null);
  let busy = $state(false);
  let checked = $state("");
  let view = $state<"glance" | "settings" | "logs" | "setup">("glance");
  let detailsOpen = $state(false);
  let arrival = $state<"" | "back" | "down">("");
  let lyricsUnchosen = $state(false);
  let checks = $state<Reply<Check[]>>();
  let localChecks = $state<Check[]>([]);
  let checking = $state(false);
  let allChecks = $derived([...localChecks, ...(checks?.ok ? checks.value : [])]);
  let failing = $derived(allChecks.filter((check) => !check.ok || !!check.fix));
  let passing = $derived(allChecks.filter((check) => check.ok && !check.fix));
  let settingsButton = $state<HTMLButtonElement>();
  let logsButton = $state<HTMLButtonElement>();
  let serials = $derived([...new Set([...(status?.enrolled ?? []), ...(status?.forwarding ?? [])])]);
  let newcomer = $derived(!!status && !status.device && !serials.length && status.mode !== "demo");
  let flow = $state<Flow | null>(null);
  let opened = $state(false);
  let offered = true;
  let remembered = true;
  let fromSettings = false;
  let carThing = $state(false);
  let setupButton = $state<HTMLButtonElement>();
  let prompt = $state<{ action: Power; at: number } | null>(null);

  async function readPrompt() {
    const action = await takeDevicePrompt();
    if (!action) return;
    prompt = { action, at: Date.now() };
    view = "settings";
  }

  async function refresh() {
    if (busy) return;
    busy = true;
    const reply = await readStatus();
    if ("message" in reply) help = await serviceHelp();
    result = reply;
    checked = new Date().toLocaleTimeString();
    busy = false;
    if (!remembered && status?.enrolled.length) {
      remembered = true;
      void neverOffer();
    }
    if (offered || !status) return;
    offered = true;
    if (newcomer && view === "glance" && !detailsOpen) startSetup();
  }

  async function readConsent() {
    const config = await admin.config();
    lyricsUnchosen = config.ok && config.value.features.lyrics === null;
  }

  async function runChecks() {
    if (checking) return;
    checking = true;
    [checks, localChecks] = await Promise.all([admin.doctor(), desktopChecks()]);
    checking = false;
  }

  function toggleDetails() {
    detailsOpen = !detailsOpen;
    arrival = "down";
    if (detailsOpen) void runChecks();
  }

  function moveSetup(next: Flow | null) {
    flow = next;
    void keepSetup(next);
  }

  function startSetup(serial?: string) {
    fromSettings = view === "settings";
    moveSetup({ step: serial ? "install" : "start", flashing: false, serial: serial ?? null, refused: null, known: null, used: [], prior: null });
    view = "setup";
  }

  async function leaveSetup() {
    remembered = true;
    const back = fromSettings && flow?.step !== "done";
    fromSettings = false;
    moveSetup(null);
    arrival = "back";
    carThing = back;
    view = back ? "settings" : "glance";
    if (back) return;
    await refresh();
    await tick();
    (setupButton ?? settingsButton)?.focus();
  }

  async function closeSettings() {
    prompt = null;
    carThing = false;
    if (flow) {
      view = "setup";
      return;
    }
    arrival = "back";
    view = "glance";
    void refresh();
    void readConsent();
    await tick();
    settingsButton?.focus();
  }

  async function closeLogs() {
    arrival = "back";
    view = "glance";
    void refresh();
    await tick();
    logsButton?.focus();
  }

  async function open() {
    const kept = await readSetup();
    offered = kept.dismissed || !!kept.flow;
    remembered = kept.dismissed;
    flow = kept.flow;
    if (flow && view === "glance") view = "setup";
    opened = true;
    void refresh();
  }

  onMount(() => {
    void open();
    void readConsent();
    void readPrompt();
    window.addEventListener("focus", readPrompt);
    window.addEventListener("device-prompt", readPrompt);
    return () => {
      window.removeEventListener("focus", readPrompt);
      window.removeEventListener("device-prompt", readPrompt);
    };
  });

  $effect(() => {
    if (busy || view !== "glance") return;
    const timer = window.setTimeout(refresh, 5000);
    return () => window.clearTimeout(timer);
  });
</script>

{#if view === "settings"}
  <Settings onback={closeSettings} onsetup={startSetup} {prompt} {carThing} />
{:else if view === "logs"}
  <Logs onback={closeLogs} {serials} />
{:else if view === "setup" && flow}
  <Setup {flow} onmove={moveSetup} onleave={leaveSetup} />
{:else if opened}
<main class={arrival}>
  {#if status}
    <header class="connection" role="status">
      <span class={["badge", { on: status.device }]}><Icon path={status.device ? mdiLink : mdiLinkOff} /></span>
      <h1>{status.device ? "Connected" : "Car Thing not connected"}</h1>
    </header>
    {#if newcomer}<button type="button" bind:this={setupButton} onclick={() => startSetup()}>Set up a Car Thing</button>{/if}

    <section class="plate" aria-label="Now playing" hidden={detailsOpen}>
      {#if !status.mediaAvailable}
        <h2>Media unavailable</h2>
      {:else if status.player}
        <h2 class="title" title={title}>{title}</h2>
        <p class="line" title={source}>{source}</p>
      {:else}
        <h2>Nothing playing</h2>
      {/if}
    </section>

    {#if detailsOpen}
      <div id="details" class="details" role="region" aria-label="Details">
        <dl>
          <div><dt>Controls</dt><dd>{status.control ? "Enabled" : "Read-only"}</dd></div>
          <div><dt>Service</dt><dd><span class="mode">{status.mode}</span> {status.version}</dd></div>
          {#if result && "endpoint" in result && result.endpoint}<div><dt>Endpoint</dt><dd>{withoutSid(result.endpoint)}</dd></div>{/if}
          {#if checked}<div><dt>Checked</dt><dd>{checked}</dd></div>{/if}
        </dl>
        <section class="checks" aria-labelledby="checks-title" aria-busy={checking}>
          <div class="checks-head">
            <h2 id="checks-title">Checks</h2>
            {#if checks?.ok || (checks && !checks.unsupported)}
              <button type="button" class="quiet" disabled={checking} onclick={runChecks}>{checking ? "Checking…" : "Check again"}</button>
            {/if}
          </div>
          {#if !checks}
            <p>Checking…</p>
          {:else}
            {#if !checks.ok}
              <p>{checks.unsupported ? "Checks need a newer service." : checks.message}</p>
            {/if}
            {#if failing.length}
              <ul>
                {#each failing as check (check.name)}
                  <li>
                    <strong class="warn">{check.detail}</strong>
                    {#if check.fix}<span>{check.fix}</span>{/if}
                  </li>
                {/each}
              </ul>
            {/if}
            {#if passing.length}
              <p>{failing.length ? `${passing.length} passing` : "All passing"}</p>
            {:else if checks.ok && !failing.length}
              <p>No checks reported.</p>
            {/if}
          {/if}
        </section>
      </div>
    {:else if !status.audioAvailable}
      <p class="row">Audio unavailable</p>
    {:else}
      <div class="row">
        <Icon path={status.volume.muted ? mdiVolumeOff : mdiVolumeHigh} />
        <span>Volume <small class="line" title={output}>{output}</small></span>
        <strong class={{ warn: status.volume.muted }}>{status.volume.muted ? `Muted, ${status.volume.level}%` : `${status.volume.level}%`}</strong>
        <progress aria-label="Volume" value={status.volume.level} max="100"></progress>
      </div>
      <div class="row">
        <Icon path={status.mic.present && !status.mic.muted ? mdiMicrophone : mdiMicrophoneOff} />
        <span>Mic {#if status.mic.present}<small class="line" title={status.mic.name}>{status.mic.name}</small>{/if}</span>
        <strong class={{ warn: status.mic.present && status.mic.muted }}>
          {!status.mic.present ? "None" : status.mic.muted ? "Muted" : "Live"}
        </strong>
      </div>
    {/if}

    <nav class="bar" aria-label="Window">
      <button type="button" class="quiet disclose" aria-expanded={detailsOpen} aria-controls="details" onclick={toggleDetails}>Details<Icon path={mdiChevronUp} /></button>
      {#if detailsOpen}
        <button type="button" class="quiet" bind:this={logsButton} onclick={() => (view = "logs")}>Logs</button>
      {:else if lyricsUnchosen}<span class="ask">Lyrics not chosen</span>{/if}
      <button type="button" class="quiet" bind:this={settingsButton} onclick={() => (view = "settings")}>Settings</button>
    </nav>
  {:else if failure}
    <header role="alert">
      <h1>Service offline</h1>
      {#if !failure.offline}<p>{failure.message}</p>{/if}
      {#if failure.offline && help?.restarts}<p>Starts again within 30 seconds.</p>{/if}
    </header>
    {#if failure.offline && help?.start}<Copyable label="Start" text={help.start} />{/if}
    {#each help?.logs ?? [] as log, index (log)}
      <Copyable label={index ? "Log before restart" : "Log"} text={log} />
    {/each}
    <button type="button" aria-disabled={busy} aria-busy={busy} onclick={refresh}>{busy ? "Checking…" : "Retry"}</button>
  {:else}
    <header role="status"><h1>Checking…</h1></header>
  {/if}
</main>
{/if}
