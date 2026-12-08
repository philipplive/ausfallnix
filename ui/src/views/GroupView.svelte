<script lang="ts">
  import { can } from '../lib/auth.svelte';
  import Icon from '../components/Icon.svelte';
  import { live, model, M } from '../lib/store.svelte';
  import { link } from '../lib/router.svelte';
  import { NUM_STATUS, S_PAUSED, worst } from '../lib/status';
  import { num } from '../lib/format';
  import { DEVICE_DRAG, endDrag, GROUP_DRAG, resume, startDrag } from '../lib/actions';
  import Breadcrumb from '../components/Breadcrumb.svelte';
  import Counts from '../components/Counts.svelte';
  import StatusDot from '../components/StatusDot.svelte';
  import StatusPill from '../components/StatusPill.svelte';
  import SensorTable from '../components/SensorTable.svelte';
  import TileMap from '../components/TileMap.svelte';
  import VirtualList from '../components/VirtualList.svelte';
  import PauseDialog from '../components/PauseDialog.svelte';
  import ObjectEditor from '../components/ObjectEditor.svelte';
  import DeleteDialog from '../components/DeleteDialog.svelte';
  import { go } from '../lib/router.svelte';

  let { id }: { id: number } = $props();
  const gi = $derived((live.topoRev, model.gIdx.get(id) ?? -1));

  let tab = $state<'devices' | 'sensors'>('devices');
  let pausing = $state(false);
  let editor = $state<{ kind: 'group' | 'device'; id: number; parent: number } | null>(null);
  let deleting = $state(false);

  // Untergruppen und Geräte als eine Liste
  type Item = { k: 0 | 1; i: number };
  const items = $derived.by((): Item[] => {
    live.topoRev;
    if (gi < 0) return [];
    return [
      ...model.gChildren[gi].map((i) => ({ k: 0 as const, i })),
      ...model.gDevices[gi].map((i) => ({ k: 1 as const, i })),
    ];
  });
  const sensors = $derived.by(() => {
    live.topoRev;
    return gi < 0 ? [] : model.sensorsOfGroup(gi);
  });
  const deviceCount = $derived.by(() => {
    live.topoRev;
    let n = 0;
    const walk = (g: number) => {
      n += model.gDevices[g].length;
      model.gChildren[g].forEach(walk);
    };
    if (gi >= 0) walk(gi);
    return n;
  });
</script>

{#if gi < 0}
  <div class="empty">Gruppe #{id} nicht gefunden</div>
{:else}
  <div class="view">
    <header class="head">
      <Breadcrumb group={M().gParent[gi]} />
      <div class="title">
        <span class="hic"><Icon name="folder" size={20} /></span>
        <h1>{M().gName[gi]}</h1>
        <StatusPill s={M().gPaused[gi] ? S_PAUSED : worst(M().gCounts, gi * NUM_STATUS)} />
        <span style:flex="1"></span>
        {#if can('write')}
        <button onclick={() => (editor = { kind: 'device', id: 0, parent: id })}><Icon name="plus" size={15} />Gerät</button>
        <button onclick={() => (editor = { kind: 'group', id: 0, parent: id })}><Icon name="plus" size={15} />Gruppe</button>
        <button onclick={() => (editor = { kind: 'group', id, parent: 0 })}><Icon name="edit" size={15} />Bearbeiten</button>
        {#if M().gPaused[gi]}
          <button onclick={() => resume('group', [id])}><Icon name="play" size={15} />Fortsetzen</button>
        {:else}
          <button onclick={() => (pausing = true)}><Icon name="pause" size={15} />Pausieren</button>
        {/if}
        {#if M().gParent[gi] >= 0}
          <button class="danger" onclick={() => (deleting = true)}><Icon name="trash" size={15} />Löschen</button>
        {/if}
        {/if}
      </div>
      <div class="sub muted">
        {num(deviceCount)} Geräte · {num(sensors.length)} Sensoren
        <Counts counts={M().gCounts} off={gi * NUM_STATUS} showUp rev={live.rev} />
      </div>
      {#if sensors.length > 0}
        <div class="map"><TileMap indices={sensors} maxTile={14} /></div>
      {/if}
      <div class="seg tabs">
        <button class:on={tab === 'devices'} onclick={() => (tab = 'devices')}>Geräte & Gruppen ({items.length})</button>
        <button class:on={tab === 'sensors'} onclick={() => (tab = 'sensors')}>Alle Sensoren ({num(sensors.length)})</button>
      </div>
    </header>

    <div class="panel content">
      {#if tab === 'sensors'}
        <SensorTable indices={sensors} />
      {:else if items.length === 0}
        <div class="empty">
          Diese Gruppe ist leer.
          <button onclick={() => (editor = { kind: 'device', id: 0, parent: id })}><Icon name="plus" size={15} />Gerät anlegen</button>
        </div>
      {:else}
        <div class="drow dhead">
          <span>Status</span><span>Name</span><span>Host</span><span>Sensoren</span><span>Verteilung</span><span>Probleme</span>
        </div>
        <div class="dbody">
          <VirtualList count={items.length} rowHeight={34}>
            {#snippet row(n)}
              {@const it = items[n]}
              {#if it.k === 0}
                {@const off = it.i * NUM_STATUS}
                <a class="drow" href={link('group/' + M().gId[it.i])} draggable={can('write')}
                  ondragstart={(e) => startDrag(e, GROUP_DRAG, [M().gId[it.i]], M().gName[it.i])} ondragend={endDrag}
                  title={can('write') ? 'In den Objektbaum auf eine Gruppe ziehen, um zu verschieben' : undefined}>
                  <StatusDot s={worst(M().gCounts, off)} />
                  <b class="ellipsis gname"><Icon name="folder" size={15} />{M().gName[it.i]}</b>
                  <span class="muted">Gruppe</span>
                  <span class="num">{num(M().gCounts.subarray(off, off + NUM_STATUS).reduce((a, b) => a + b, 0))}</span>
                  <Counts counts={M().gCounts} {off} bar rev={live.rev} />
                  <Counts counts={M().gCounts} {off} rev={live.rev} />
                </a>
              {:else}
                {@const off = it.i * NUM_STATUS}
                <a class="drow" href={link('device/' + M().dId[it.i])} draggable={can('write')}
                  ondragstart={(e) => startDrag(e, DEVICE_DRAG, [M().dId[it.i]], M().dName[it.i])} ondragend={endDrag}
                  title={can('write') ? 'In den Objektbaum auf eine Gruppe ziehen, um zu verschieben' : undefined}>
                  <StatusDot s={worst(M().dCounts, off)} />
                  <span class="ellipsis gname" class:muted={M().dPaused[it.i]}><Icon name="server" size={15} />{M().dName[it.i]}</span>
                  <span class="ellipsis muted mono">{M().dHost[it.i]}</span>
                  <span class="num">{M().dSensors[it.i].length}</span>
                  <Counts counts={M().dCounts} {off} bar rev={live.rev} />
                  <Counts counts={M().dCounts} {off} rev={live.rev} />
                </a>
              {/if}
            {/snippet}
          </VirtualList>
        </div>
      {/if}
    </div>
  </div>
  {#if pausing}<PauseDialog kind="group" ids={[id]} onclose={() => (pausing = false)} />{/if}
  {#if editor}<ObjectEditor kind={editor.kind} id={editor.id} parent={editor.parent} onclose={() => (editor = null)} />{/if}
  {#if deleting}
    {@const parentId = M().gId[M().gParent[gi]]}
    <DeleteDialog kind="group" ids={[id]} onclose={() => (deleting = false)} ondone={() => go('group/' + parentId)} />
  {/if}
{/if}

<style>
  .view {
    display: flex;
    flex-direction: column;
    height: 100%;
    padding: 12px 24px 24px;
    gap: 12px;
  }
  .head {
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
  .title {
    display: flex;
    align-items: center;
    gap: 10px;
    flex-wrap: wrap;
  }
  .sub {
    display: flex;
    align-items: center;
    gap: 10px;
  }
  .hic {
    width: 38px;
    height: 38px;
    border-radius: 11px;
    background: var(--panel);
    border: 1px solid var(--border);
    box-shadow: var(--shadow-pill);
    display: grid;
    place-items: center;
    color: var(--accent);
  }
  .map {
    margin: 6px 0;
  }
  .tabs {
    margin-top: 4px;
    align-self: flex-start;
  }
  .gname {
    display: flex;
    align-items: center;
    gap: 7px;
    color: var(--text);
  }
  .content {
    flex: 1;
    min-height: 0;
    display: flex;
    flex-direction: column;
    overflow: hidden;
  }
  .dbody {
    flex: 1;
    min-height: 0;
  }
  .drow {
    display: grid;
    grid-template-columns: 44px minmax(160px, 1.5fr) minmax(140px, 1.5fr) 70px minmax(100px, 1fr) minmax(120px, 1fr);
    gap: 10px;
    align-items: center;
    height: 34px;
    padding: 0 12px;
    border-bottom: 1px solid var(--border);
  }
  a.drow:hover {
    background: var(--hover);
    color: inherit;
  }
  .dhead {
    height: 30px;
    background: var(--panel-2);
    font-size: 12px;
    color: var(--muted);
  }
</style>
