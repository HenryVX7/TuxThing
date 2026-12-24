<script lang="ts">
  import { PAGES, copyText, openPage } from "./status";

  let { page, name }: { page: keyof typeof PAGES; name: string } = $props();

  let copied = $state<"" | "Copied" | "Could not copy">("");
  let problem = $state("");

  async function open() {
    problem = (await openPage(page)) ?? "";
  }

  async function copy() {
    copied = (await copyText(PAGES[page])) ? "Copied" : "Could not copy";
    window.setTimeout(() => (copied = ""), 2000);
  }
</script>

<div class="pair">
  <button type="button" onclick={open}>Open {name}</button>
  <button type="button" class="quiet" aria-label="Copy the link to {name}" onclick={copy}>{copied || "Copy link"}</button>
  <span class="visually-hidden" role="status">{copied}</span>
</div>
{#if problem}<p class="warn" role="alert">{problem}</p>{/if}
