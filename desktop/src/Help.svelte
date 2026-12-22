<script lang="ts" module>
  let hideOpen: (() => void) | null = null;

  export function hideHelp() {
    if (!hideOpen) return false;
    hideOpen();
    return true;
  }
</script>

<script lang="ts">
  import { onDestroy, type Snippet } from "svelte";
  import { mdiInformationOutline } from "@mdi/js";
  import Icon from "./Icon.svelte";

  let { label, children }: { label: string; children: Snippet } = $props();

  const id = $props.id();
  const LEAVE_MS = 200;
  const GAP = 4;
  const EDGE = 8;

  let open = $state(false);
  let help = $state<HTMLElement>();
  let button = $state<HTMLButtonElement>();
  let tip = $state<HTMLElement>();
  let leaving = 0;

  function show() {
    window.clearTimeout(leaving);
    if (open) return;
    hideHelp();
    hideOpen = hide;
    open = true;
  }

  function hide() {
    window.clearTimeout(leaving);
    if (hideOpen === hide) hideOpen = null;
    open = false;
  }

  function enter(event: PointerEvent) {
    if (event.pointerType !== "touch") show();
  }

  function leave(event: PointerEvent) {
    // A held button means text is being selected, and hiding the tooltip would drop the selection.
    if (event.pointerType === "touch" || event.buttons) return;
    window.clearTimeout(leaving);
    leaving = window.setTimeout(() => {
      if (!button?.matches(":focus-visible")) hide();
    }, LEAVE_MS);
  }

  function focus() {
    if (button?.matches(":focus-visible")) show();
  }

  function blur() {
    if (!help?.matches(":hover")) hide();
  }

  function pressed(event: PointerEvent) {
    if (open && !help?.contains(event.target as Node)) hide();
  }

  function place(anchor: HTMLElement, shown: HTMLElement) {
    const box = anchor.getBoundingClientRect();
    const { offsetWidth: width, offsetHeight: height } = shown;
    const below = box.bottom + GAP;
    const top = below + height <= window.innerHeight - EDGE ? below : Math.max(EDGE, box.top - GAP - height);
    const left = Math.max(EDGE, Math.min(box.left, window.innerWidth - EDGE - width));
    shown.style.top = `${top}px`;
    shown.style.left = `${left}px`;
  }

  $effect(() => {
    if (!open || !button || !tip) return;
    const anchor = button;
    const shown = tip;
    let frame = 0;
    const follow = () => {
      place(anchor, shown);
      frame = window.requestAnimationFrame(follow);
    };
    const visible = new IntersectionObserver((entries) => {
      if (!entries.at(-1)?.isIntersecting) hide();
    });
    shown.showPopover();
    follow();
    visible.observe(anchor);
    return () => {
      window.cancelAnimationFrame(frame);
      visible.disconnect();
      shown.hidePopover();
    };
  });

  onDestroy(hide);
</script>

<svelte:window onblur={hide} onpointerdown={pressed} />

<span class="help" role="presentation" bind:this={help} onpointerenter={enter} onpointerleave={leave}>
  <button type="button" class="quiet" aria-label={label} aria-describedby={id} bind:this={button} onclick={show} onfocus={focus} onblur={blur}><Icon path={mdiInformationOutline} /></button>
  <span class="tip" role="tooltip" popover="manual" {id} bind:this={tip}>{@render children()}</span>
</span>
