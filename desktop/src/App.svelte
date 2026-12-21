<script lang="ts">
  import { onMount, tick } from "svelte";
  import { admin, desktopChecks, readStatus, withoutSid, type Check, type Reply } from "./status";
  import Settings from "./Settings.svelte";
  import Logs from "./Logs.svelte";

  let result = $state<Awaited<ReturnType<typeof readStatus>>>();
  let status = $derived(result && "status" in result ? result.status : null);
  let title = $derived(status?.player?.title || status?.player?.name || "Untitled");
  let source = $derived([
    status?.player?.status !== "Playing" && status?.player?.status,
    status?.player?.artist,
    status?.player?.title && status.player.name,
  ].filter(Boolean).join(", "));
  let output = $derived(status?.volume.target === "player" ? status.volume.name : "System");
  let busy = $state(false);
  let checked = $state("");
  let view = $state<"glance" | "settings" | "logs">("glance");
  let detailsOpen = $state(false);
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

  async function refresh() {
    if (busy) return;
    busy = true;
    result = await readStatus();
    checked = new Date().toLocaleTimeString();
    busy = false;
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
    if (detailsOpen) void runChecks();
  }

  async function closeSettings() {
    view = "glance";
    void refresh();
    void readConsent();
    await tick();
    settingsButton?.focus();
  }

  async function closeLogs() {
    view = "glance";
    void refresh();
    await tick();
    logsButton?.focus();
  }

  onMount(() => {
    void refresh();
    void readConsent();
  });

  $effect(() => {
    if (busy || view !== "glance") return;
    const timer = window.setTimeout(refresh, 5000);
    return () => window.clearTimeout(timer);
  });
</script>

{#if view === "settings"}
  <Settings onback={closeSettings} />
{:else if view === "logs"}
  <Logs onback={closeLogs} {serials} />
{:else}
<main>
  {#if status}
    <header role="status">
      <h1>{status.device ? "Connected" : "Car Thing not connected"}</h1>
    </header>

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
                    {#if check.fix}<span class="fix">{check.fix}</span>{/if}
                  </li>
                {/each}
              </ul>
            {/if}
            {#if passing.length}
              <p class="passing"><span>{failing.length ? `${passing.length} passing` : "All passing"}</span></p>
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
        <span>Volume <small class="line" title={output}>{output}</small></span>
        <strong class={{ warn: status.volume.muted }}>{status.volume.muted ? `Muted, ${status.volume.level}%` : `${status.volume.level}%`}</strong>
        <progress aria-label="Volume" value={status.volume.level} max="100"></progress>
      </div>
      <div class="row">
        <span>Mic {#if status.mic.present}<small class="line" title={status.mic.name}>{status.mic.name}</small>{/if}</span>
        <strong class={{ warn: status.mic.present && status.mic.muted }}>
          {!status.mic.present ? "None" : status.mic.muted ? "Muted" : "Live"}
        </strong>
      </div>
    {/if}

    <nav class="bar" aria-label="Window">
      <button type="button" class="quiet disclose" aria-expanded={detailsOpen} aria-controls="details" onclick={toggleDetails}>Details</button>
      {#if detailsOpen}
        <button type="button" class="quiet" bind:this={logsButton} onclick={() => (view = "logs")}>Logs</button>
      {:else if lyricsUnchosen}<span class="ask">Lyrics not chosen</span>{/if}
      <button type="button" class="quiet" bind:this={settingsButton} onclick={() => (view = "settings")}>Settings</button>
    </nav>
  {:else if result && "message" in result}
    <header role="alert">
      <h1>Service offline</h1>
      <p>{result.message}</p>
    </header>
    <button type="button" disabled={busy} aria-busy={busy} onclick={refresh}>{busy ? "Checking…" : "Retry"}</button>
  {:else}
    <header role="status"><h1>Checking…</h1></header>
  {/if}
</main>
{/if}
