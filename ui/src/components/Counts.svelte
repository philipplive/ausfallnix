<script lang="ts">
  // Kompakte Statuszähler (z.B. für Gruppen/Geräte). Zeigt nur Werte > 0.
  import { DISPLAY_ORDER, NUM_STATUS, STATUS_LABEL, S_UP, statusVar } from '../lib/status';
  import { num } from '../lib/format';

  let {
    counts,
    off = 0,
    showUp = false,
    bar = false,
    rev = 0,
  }: { counts: Uint32Array; off?: number; showUp?: boolean; bar?: boolean; rev?: number } = $props();

  const items = $derived.by(() => {
    rev;
    return DISPLAY_ORDER.filter((s) => counts[off + s] > 0 && (showUp || s !== S_UP)).map((s) => ({ s, n: counts[off + s] }));
  });
  const total = $derived.by(() => {
    rev;
    let t = 0;
    for (let s = 0; s < NUM_STATUS; s++) t += counts[off + s];
    return t;
  });
</script>

{#if bar}
  <span class="bar" title={items.map((i) => `${STATUS_LABEL[i.s]}: ${i.n}`).join(', ')}>
    {#each DISPLAY_ORDER as s (s)}
      {#if counts[off + s] > 0}
        <span style:flex-grow={counts[off + s]} style:background={statusVar(s)}></span>
      {/if}
    {/each}
    {#if total === 0}<span style:flex-grow="1" style:background="var(--border)"></span>{/if}
  </span>
{:else}
  <span class="counts">
    {#each items as it}
      <span class="c" style:--c={statusVar(it.s)} title={STATUS_LABEL[it.s]}>{num(it.n)}</span>
    {/each}
  </span>
{/if}

<style>
  .counts {
    display: inline-flex;
    gap: 3px;
  }
  .c {
    font-size: 11px;
    font-weight: 700;
    line-height: 17px;
    min-width: 20px;
    text-align: center;
    padding: 0 6px;
    border-radius: 999px;
    color: var(--c);
    background: color-mix(in srgb, var(--c) 14%, transparent);
    font-variant-numeric: tabular-nums;
  }
  .bar {
    display: flex;
    height: 7px;
    border-radius: 999px;
    overflow: hidden;
    width: 100%;
    min-width: 60px;
    gap: 1px;
  }
</style>
