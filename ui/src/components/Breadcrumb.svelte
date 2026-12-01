<script lang="ts">
  // Pfad Root › Gruppe › … › Gerät
  import { M } from '../lib/store.svelte';
  import { link } from '../lib/router.svelte';

  let { group = -1, device = -1 }: { group?: number; device?: number } = $props();
  const path = $derived.by(() => {
    const m = M();
    const gi = device >= 0 ? m.dGroup[device] : group;
    return gi >= 0 ? m.groupPath(gi) : [];
  });
</script>

<nav class="bc">
  {#each path as g, n (g)}
    {#if n > 0}<span class="sep">›</span>{/if}
    <a href={link('group/' + M().gId[g])}>{M().gName[g]}</a>
  {/each}
  {#if device >= 0}
    <span class="sep">›</span><a href={link('device/' + M().dId[device])}>{M().dName[device]}</a>
  {/if}
</nav>

<style>
  .bc {
    display: flex;
    flex-wrap: wrap;
    gap: 4px;
    color: var(--muted);
    font-size: 12px;
  }
  .sep {
    color: var(--faint);
  }
</style>
