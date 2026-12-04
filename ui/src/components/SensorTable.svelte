<script lang="ts">
  import { can } from '../lib/auth.svelte';
  import { sensorIcon } from '../lib/catalog.svelte';
  import Icon from './Icon.svelte';
  // Virtualisierte Sensortabelle mit Sortierung, Sparklines (nur sichtbare Zeilen) und Massenaktionen.
  import { live, model, M } from '../lib/store.svelte';
  import { link } from '../lib/router.svelte';
  import { SEVERITY, S_DOWN, statusVar, STATUS_LABEL } from '../lib/status';
  import { ago, fmtValue, num } from '../lib/format';
  import { spark, want, getSpark } from '../lib/spark.svelte';
  import { acknowledge, checkNow, resume, SENSOR_DRAG } from '../lib/actions';
  import VirtualList from './VirtualList.svelte';
  import StatusPill from './StatusPill.svelte';
  import Sparkline from './Sparkline.svelte';
  import PauseDialog from './PauseDialog.svelte';
  import DeleteDialog from './DeleteDialog.svelte';

  let {
    indices,
    showDevice = true,
    masterId = null,
  }: {
    indices: number[];
    showDevice?: boolean;
    /** ID des Master-Sensors des Geräts: wird mit einem Stern markiert */
    masterId?: number | null;
  } = $props();

  type Col = 'status' | 'name' | 'device' | 'type' | 'value' | 'since';
  let sortBy = $state<Col>('status');
  let asc = $state(true);
  let selected = $state(new Set<number>());
  let pauseFor = $state<number[] | null>(null);
  let deleteFor = $state<number[] | null>(null);

  function setSort(c: Col) {
    if (sortBy === c) asc = !asc;
    else {
      sortBy = c;
      asc = true;
    }
  }

  // Sortierung: Status nur bei Strukturänderung oder Klick neu sortieren, nicht bei jedem Live-Update
  // (sonst springen die Zeilen). Ein Klick auf "Status" sortiert neu.
  let sortTick = $state(0);
  const sorted = $derived.by(() => {
    sortTick;
    live.topoRev;
    const m = model;
    const a = indices.slice();
    const dir = asc ? 1 : -1;
    const cmpName = (x: number, y: number) => m.sName[x].localeCompare(m.sName[y]);
    let cmp: (x: number, y: number) => number;
    switch (sortBy) {
      case 'status':
        cmp = (x, y) => SEVERITY[m.sStatus[y]] - SEVERITY[m.sStatus[x]] || m.sPrio[y] - m.sPrio[x] || cmpName(x, y);
        break;
      case 'name':
        cmp = cmpName;
        break;
      case 'device':
        cmp = (x, y) => m.dName[m.sDev[x]].localeCompare(m.dName[m.sDev[y]]) || cmpName(x, y);
        break;
      case 'type':
        cmp = (x, y) => m.sType[x].localeCompare(m.sType[y]) || cmpName(x, y);
        break;
      case 'value':
        cmp = (x, y) => (m.sValue[x] || 0) - (m.sValue[y] || 0);
        break;
      case 'since':
        cmp = (x, y) => m.sSince[y] - m.sSince[x];
        break;
    }
    return a.sort((x, y) => dir * cmp(x, y));
  });

  function onrange(start: number, end: number) {
    const ids: number[] = [];
    for (let k = start; k < end && k < sorted.length; k++) ids.push(model.sId[sorted[k]]);
    want(ids);
  }

  const allSelected = $derived(sorted.length > 0 && selected.size === sorted.length);
  function toggleAll() {
    selected = allSelected ? new Set() : new Set(sorted.map((i) => model.sId[i]));
  }
  function toggle(id: number) {
    const n = new Set(selected);
    if (n.has(id)) n.delete(id);
    else n.add(id);
    selected = n;
  }
  // Auswahl auf vorhandene Sensoren beschränken
  $effect(() => {
    live.topoRev;
    indices;
    const valid = new Set(indices.map((i) => model.sId[i]));
    if ([...selected].some((id) => !valid.has(id))) selected = new Set([...selected].filter((id) => valid.has(id)));
  });

  const sparkOf = (id: number, _rev: number) => getSpark(id);

  // Zeile(n) in den Objektbaum ziehen: ist die Zeile ausgewählt, werden alle ausgewählten verschoben
  function dragRow(e: DragEvent, id: number) {
    if (!e.dataTransfer) return;
    const list = selected.has(id) ? [...selected] : [id];
    e.dataTransfer.setData(SENSOR_DRAG, list.join(','));
    e.dataTransfer.setData('text/plain', list.length > 1 ? `${list.length} Sensoren` : model.sName[model.sIdx.get(id) ?? 0]);
    e.dataTransfer.effectAllowed = 'move';
  }

  const ids = $derived([...selected]);
  const downSelected = $derived.by(() => {
    live.rev;
    return ids.filter((id) => model.sStatus[model.sIdx.get(id) ?? 0] === S_DOWN);
  });
</script>

<div class="st">
  {#if selected.size > 0 && can('write')}
    <div class="bulk">
      <b>{num(selected.size)} ausgewählt</b>
      <button class="small" onclick={() => checkNow(ids)}>Jetzt prüfen</button>
      <button class="small" onclick={() => (pauseFor = ids)}>Pausieren</button>
      <button class="small" onclick={() => resume('sensor', ids)}>Fortsetzen</button>
      <button class="small" disabled={!downSelected.length} onclick={() => acknowledge(downSelected, '')}>
        Bestätigen ({downSelected.length})
      </button>
      <button class="small danger" onclick={() => (deleteFor = ids)}>Löschen</button>
      <span style:flex="1"></span>
      <button class="small ghost" onclick={() => (selected = new Set())}>Auswahl aufheben</button>
    </div>
  {/if}
  <div class="head row" class:nodev={!showDevice}>
    <span><input type="checkbox" checked={allSelected} onchange={toggleAll} aria-label="alle auswählen" /></span>
    <button class="ghost h" onclick={() => { setSort('status'); sortTick++; }}>Status {sortBy === 'status' ? (asc ? '↓' : '↑') : ''}</button>
    <button class="ghost h" onclick={() => setSort('name')}>Sensor {sortBy === 'name' ? (asc ? '↓' : '↑') : ''}</button>
    {#if showDevice}<button class="ghost h" onclick={() => setSort('device')}>Gerät {sortBy === 'device' ? (asc ? '↓' : '↑') : ''}</button>{/if}
    <button class="ghost h" onclick={() => setSort('type')}>Typ {sortBy === 'type' ? (asc ? '↓' : '↑') : ''}</button>
    <button class="ghost h r" onclick={() => setSort('value')}>Wert {sortBy === 'value' ? (asc ? '↓' : '↑') : ''}</button>
    <span class="h">Verlauf 24 h</span>
    <span class="h">Meldung</span>
    <button class="ghost h" onclick={() => setSort('since')}>Seit {sortBy === 'since' ? (asc ? '↓' : '↑') : ''}</button>
  </div>
  <div class="body">
    {#if sorted.length === 0}
      <div class="empty">Keine Sensoren</div>
    {:else}
      <VirtualList count={sorted.length} rowHeight={44} {onrange}>
        {#snippet row(k)}
          {@const i = sorted[k]}
          {@const id = M().sId[i]}
          <!-- svelte-ignore a11y_no_static_element_interactions -->
          <div class="row" class:nodev={!showDevice} class:sel={selected.has(id)} draggable={can('write')}
            ondragstart={(e) => dragRow(e, id)} title={can('write') ? 'In den Objektbaum auf ein Gerät ziehen, um zu verschieben' : undefined}>
            <span><input type="checkbox" checked={selected.has(id)} onchange={() => toggle(id)} aria-label="auswählen" /></span>
            <span class="status"><StatusPill s={M().sStatus[i]} small /></span>
            <a class="ellipsis name" href={link('sensor/' + id)}>
              <span class="ic"><Icon name={sensorIcon(M().sType[i])} size={15} /></span>{M().sName[i]}
              {#if id === masterId}
                <span class="master" title="Master-Sensor: Ist er down, werden alle anderen Sensoren des Geräts pausiert">
                  <Icon name="star" size={13} fill="currentColor" />
                </span>
              {/if}
            </a>
            {#if showDevice}
              <a class="ellipsis muted dev" href={link('device/' + M().dId[M().sDev[i]])} title={M().dHost[M().sDev[i]]}>
                {M().dName[M().sDev[i]]} <span class="mono host">{M().dHost[M().sDev[i]]}</span>
              </a>
            {/if}
            <span class="ellipsis muted">{M().sType[i]}</span>
            <span class="r num">{fmtValue(M().sValue[i], M().sUnit[i])}</span>
            <span><Sparkline data={sparkOf(id, spark.rev)} color={statusVar(M().sStatus[i])} /></span>
            <span class="ellipsis muted" title={M().sMsg[i] ?? ''}>{M().sMsg[i] ?? ''}</span>
            <span class="muted num">{ago(M().sSince[i], live.now)}</span>
          </div>
        {/snippet}
      </VirtualList>
    {/if}
  </div>
</div>

{#if pauseFor}
  <PauseDialog kind="sensor" ids={pauseFor} onclose={() => (pauseFor = null)} />
{/if}
{#if deleteFor}
  <DeleteDialog kind="sensor" ids={deleteFor} onclose={() => (deleteFor = null)} ondone={() => (selected = new Set())} />
{/if}

<style>
  .st {
    display: flex;
    flex-direction: column;
    height: 100%;
    min-height: 0;
  }
  .body {
    flex: 1;
    min-height: 0;
  }
  .row {
    display: grid;
    grid-template-columns: 28px 112px minmax(180px, 1.5fr) minmax(150px, 1.3fr) 76px 96px 130px minmax(120px, 1.5fr) 76px;
    align-items: center;
    gap: 10px;
    height: 44px;
    padding: 0 16px;
    border-bottom: 1px solid var(--border);
  }
  .row.nodev {
    grid-template-columns: 28px 112px minmax(200px, 1.6fr) 76px 96px 130px minmax(140px, 2fr) 76px;
  }
  .row:not(.head):hover {
    background: var(--panel-2);
  }
  .row.sel {
    background: var(--accent-soft);
  }
  .head {
    height: 40px;
    position: sticky;
    top: 0;
  }
  .h {
    font-size: 12.5px;
    color: var(--muted);
    font-weight: 600;
    padding: 0;
    justify-content: flex-start;
    border-radius: 6px;
  }
  .h:hover:not(:disabled) {
    background: transparent;
    color: var(--text);
  }
  .r {
    text-align: right;
    justify-content: flex-end;
  }
  .status {
    display: flex;
    align-items: center;
    gap: 6px;
    font-weight: 500;
    min-width: 0;
  }
  .name {
    font-weight: 700;
  }
  .name .ic {
    display: inline-flex;
    vertical-align: -3px;
    margin-right: 7px;
    color: var(--muted);
  }
  .name .master {
    display: inline-flex;
    vertical-align: -2px;
    margin-left: 6px;
    color: var(--star);
  }
  .dev .host {
    color: var(--faint);
    margin-left: 4px;
  }
  .bulk {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 10px 16px;
    background: var(--accent-soft);
    border-bottom: 1px solid var(--border);
    border-radius: var(--radius) var(--radius) 0 0;
  }
</style>
