<script lang="ts">
  const PRESETS = [12.4, 35.4, 58.4, 81.4].map((x, index) => ({ number: index + 1, x }));
  const HELD = [1, 4];
</script>

<svg class="drawing" viewBox="-4 -16 130 80.5" role="img" aria-label="The Car Thing from the front. Four buttons sit along its top edge, 1 on the left. Hold 1 and 4.">
  {#each PRESETS as { number, x } (number)}
    <rect class={HELD.includes(number) ? "hold" : "key"} x={x - 5.5} y="-2.6" width="11" height="4" rx="1.3" />
  {/each}
  <rect class="key" x="-2.9" y="8.5" width="6" height="10.5" rx="1" />
  <rect class="body" x="0" y="0" width="116.8" height="63.5" rx="5" />
  <rect class="screen" x="6.4" y="5.9" width="86.4" height="51.8" rx="1" />
  <circle class="body" cx="106" cy="22.8" r="18" />
  <circle class="body" cx="104.4" cy="49.3" r="6" />
  {#each PRESETS.filter(({ number }) => HELD.includes(number)) as { number, x } (number)}
    <g class="mark"><circle cx={x} cy="-9.6" r="5.4" /><text x={x} y="-7.3">{number}</text></g>
  {/each}
</svg>
