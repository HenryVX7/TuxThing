<script lang="ts">
  import { onMount, tick } from "svelte";
  import { mdiArrowLeft } from "@mdi/js";
  import Icon from "./Icon.svelte";
  import { admin, redact, type Logs, type Reply } from "./status";

  let { onback, serials }: { onback: () => void; serials: string[] } = $props();

  const LINES = 500;
  const LINE = /^\d{4}-\d{2}-\d{2} (\d{2}:\d{2}:\d{2}),\d{3} ([A-Z]+) (\S+): ([\s\S]*)$/;

  let reply = $state<Reply<Logs>>();
  let loading = $state(false);
  let note = $state("");
  let noteWarn = $state(false);
  let back = $state<HTMLButtonElement>();
  let copyButton = $state<HTMLButtonElement>();
  let scroller = $state<HTMLElement>();

  let lines = $derived(reply?.ok ? reply.value.lines.map((line) => redact(line, serials)) : []);
  let entries = $derived(lines.map(parse));

  function parse(line: string) {
    const match = LINE.exec(line);
    if (!match) return { time: "", level: "", source: "", message: line };
    return { time: match[1], level: match[2], source: match[3], message: match[4] };
  }

  function say(text: string, warn = false) {
    note = text;
    noteWarn = warn;
  }

  async function load() {
    if (loading) return;
    loading = true;
    reply = await admin.logs(LINES);
    loading = false;
    say(reply.ok ? `Read at ${new Date().toLocaleTimeString()}` : "");
    await tick();
    scroller?.scrollTo({ top: scroller.scrollHeight });
  }

  function copyFallback(text: string) {
    const area = document.createElement("textarea");
    area.value = text;
    area.readOnly = true;
    area.className = "visually-hidden";
    document.body.append(area);
    area.select();
    const copied = document.execCommand("copy");
    area.remove();
    copyButton?.focus();
    return copied;
  }

  async function copyAll() {
    const text = lines.join("\n") + "\n";
    let copied: boolean;
    try {
      await navigator.clipboard.writeText(text);
      copied = true;
    } catch {
      copied = copyFallback(text);
    }
    say(copied ? `Copied ${lines.length} lines` : "Could not copy", !copied);
  }

  onMount(() => {
    void load();
    void tick().then(() => back?.focus());
    const escape = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      event.preventDefault();
      onback();
    };
    const shown = () => {
      if (!document.hidden) void load();
    };
    window.addEventListener("keydown", escape, { capture: true });
    document.addEventListener("visibilitychange", shown);
    return () => {
      window.removeEventListener("keydown", escape, { capture: true });
      document.removeEventListener("visibilitychange", shown);
    };
  });
</script>

<main class="logs forward">
  <header class="top">
    <button type="button" class="quiet icon" aria-label="Back" bind:this={back} onclick={onback}><Icon path={mdiArrowLeft} /></button>
    <h1>Logs</h1>
  </header>

  {#if !reply}
    <p class="hint" role="status">Loading…</p>
  {:else if !reply.ok}
    <p class="hint" role="alert">{reply.unsupported ? "Logs need a newer service." : reply.message}</p>
  {:else if !entries.length}
    <p class="hint">No logs yet</p>
  {:else}
    <div class="log" bind:this={scroller} role="region" aria-label="Service log, newest last" tabindex="-1" aria-busy={loading}>
      {#if reply.value.truncated}<p class="hint">Older lines hidden</p>{/if}
      <ol>
        {#each entries as entry, index (index)}
          <li>
            {#if entry.time}
              <span class="meta"><span class={{ warn: entry.level === "WARNING" || entry.level === "ERROR" }}>{entry.level === "INFO" ? entry.time : `${entry.time} ${entry.level.toLowerCase()}`}</span> {entry.source}</span>
            {/if}
            <span>{entry.message}</span>
          </li>
        {/each}
      </ol>
    </div>
  {/if}

  <nav class="bar" aria-label="Logs">
    <button type="button" class="quiet" disabled={loading} aria-busy={loading} onclick={load}>{loading ? "Reading…" : "Refresh"}</button>
    <p class={["note", { warn: noteWarn }]} role="status">{note}</p>
    <button type="button" class="quiet" bind:this={copyButton} disabled={!lines.length} onclick={copyAll}>Copy all</button>
  </nav>
</main>
