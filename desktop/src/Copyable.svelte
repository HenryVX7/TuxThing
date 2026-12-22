<script lang="ts">
  import { copyText } from "./status";

  let { label, text }: { label: string; text: string } = $props();
  let copied = $state<"" | "Copied" | "Could not copy">("");

  async function copy() {
    copied = (await copyText(text)) ? "Copied" : "Could not copy";
    window.setTimeout(() => (copied = ""), 2000);
  }
</script>

<div class="copyable">
  <p><span>{label}</span><button type="button" class="quiet" aria-label="Copy {label}" onclick={copy}>{copied || "Copy"}</button></p>
  <code>{text}</code>
  <span class="visually-hidden" role="status">{copied}</span>
</div>
