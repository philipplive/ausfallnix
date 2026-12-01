<script lang="ts">
  // Rendert nur die sichtbaren Zeilen (+ Überhang). Feste Zeilenhöhe.
  import type { Snippet } from 'svelte';

  let {
    count,
    rowHeight = 28,
    overscan = 8,
    row,
    onrange,
    scrollToIndex = -1,
  }: {
    count: number;
    rowHeight?: number;
    overscan?: number;
    row: Snippet<[number]>;
    onrange?: (start: number, end: number) => void;
    scrollToIndex?: number;
  } = $props();

  let el: HTMLDivElement;
  let scrollTop = $state(0);
  let height = $state(400);

  const start = $derived(Math.max(0, Math.floor(scrollTop / rowHeight) - overscan));
  const end = $derived(Math.min(count, Math.ceil((scrollTop + height) / rowHeight) + overscan));
  const indices = $derived.by(() => {
    const a = new Array(Math.max(0, end - start));
    for (let k = 0; k < a.length; k++) a[k] = start + k;
    return a as number[];
  });

  $effect(() => {
    onrange?.(start, end);
  });

  // Ausgewählte Zeile in den sichtbaren Bereich bringen
  $effect(() => {
    if (scrollToIndex < 0 || !el) return;
    const top = scrollToIndex * rowHeight;
    if (top < el.scrollTop || top + rowHeight > el.scrollTop + el.clientHeight) {
      el.scrollTop = Math.max(0, top - el.clientHeight / 3);
    }
  });
</script>

<div class="vl" bind:this={el} bind:clientHeight={height} onscroll={() => (scrollTop = el.scrollTop)}>
  <div style:height="{count * rowHeight}px" style:position="relative">
    <div style:transform="translateY({start * rowHeight}px)">
      {#each indices as i (i)}
        {@render row(i)}
      {/each}
    </div>
  </div>
</div>

<style>
  .vl {
    overflow-y: auto;
    height: 100%;
    contain: strict;
  }
</style>
