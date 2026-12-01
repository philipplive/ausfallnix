<script lang="ts">
  import Icon from '../components/Icon.svelte';
  // Globale Sensorliste mit Filtern (Status, Typ, Text). Filter stehen in der URL.
  import { live, model, M } from '../lib/store.svelte';
  import { go } from '../lib/router.svelte';
  import { DISPLAY_ORDER, STATUS_LABEL, STATUS_NAMES, statusCode, statusVar } from '../lib/status';
  import { num } from '../lib/format';
  import SensorTable from '../components/SensorTable.svelte';

  let { params }: { params: URLSearchParams } = $props();

  const statuses = $derived(new Set((params.get('status') ?? '').split(',').filter(Boolean).map(statusCode)));
  const type = $derived(params.get('type') ?? '');
  let q = $state('');
  $effect(() => {
    q = params.get('q') ?? '';
  });

  function update(changes: Record<string, string>) {
    const p = new URLSearchParams(params);
    for (const [k, v] of Object.entries(changes)) {
      if (v) p.set(k, v);
      else p.delete(k);
    }
    go('sensors?' + p.toString());
  }
  function toggleStatus(s: number) {
    const n = new Set(statuses);
    if (n.has(s)) n.delete(s);
    else n.add(s);
    update({ status: [...n].map((x) => STATUS_NAMES[x]).join(',') });
  }
  let qTimer: ReturnType<typeof setTimeout>;
  function onQ() {
    clearTimeout(qTimer);
    qTimer = setTimeout(() => update({ q }), 200);
  }

  // Bei Statusfilter bewusst live.rev beachten: neue Probleme erscheinen sofort
  const indices = $derived.by(() => {
    live.topoRev;
    if (statuses.size) live.rev;
    const m = model;
    const parts = (params.get('q') ?? '').toLowerCase().split(/\s+/).filter(Boolean);
    const out: number[] = [];
    for (let i = 0; i < m.sId.length; i++) {
      if (statuses.size && !statuses.has(m.sStatus[i])) continue;
      if (type && m.sType[i] !== type) continue;
      if (parts.length && !parts.every((p) => m.sSearch[i].includes(p))) continue;
      out.push(i);
    }
    return out;
  });
</script>

<div class="view">
  <div class="filters">
    <h1>Sensoren</h1>
    <span class="muted num">{num(indices.length)} von {num(M().nSensors)}</span>
    <span style:flex="1"></span>
    <input class="q" placeholder="Filtern: Sensor, Gerät, Hostname …" bind:value={q} oninput={onQ} />
    <select value={type} onchange={(e) => update({ type: e.currentTarget.value })}>
      <option value="">Alle Typen</option>
      {#each M().types as t}<option value={t}>{t}</option>{/each}
    </select>
  </div>
  <div class="chips">
    {#each DISPLAY_ORDER as s (s)}
      <button class="chip" class:on={statuses.has(s)} style:--c={statusVar(s)} onclick={() => toggleStatus(s)}>
        <span class="dot" style:background={statusVar(s)}></span>
        {STATUS_LABEL[s]} <span class="num muted">{num(M().total[s])}</span>
      </button>
    {/each}
    {#if statuses.size || type || params.get('q')}
      <button class="ghost" onclick={() => go('sensors')}>Filter zurücksetzen</button>
    {/if}
  </div>
  <div class="panel content">
    <SensorTable {indices} />
  </div>
</div>

<style>
  .view {
    display: flex;
    flex-direction: column;
    height: 100%;
    padding: 12px 24px 24px;
    gap: 10px;
  }
  .filters {
    display: flex;
    align-items: center;
    gap: 10px;
  }
  .q {
    width: 280px;
  }
  .chips {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
  }
  .chip {
    border-radius: 14px;
    padding: 3px 10px;
  }
  .chip.on {
    border-color: var(--c);
    background: var(--accent-soft);
    font-weight: 600;
  }
  .content {
    flex: 1;
    min-height: 0;
    overflow: hidden;
  }
</style>
