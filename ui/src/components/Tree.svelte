<script lang="ts">
  import { can } from '../lib/auth.svelte';
  import { sensorIcon } from '../lib/catalog.svelte';
  import Icon from './Icon.svelte';
  // Virtualisierter Objektbaum: Gruppen → Geräte → Sensoren. Aufgeklappte Knoten werden gespeichert.
  import { live, model, M } from '../lib/store.svelte';
  import { DEVICE_DRAG, dragging, endDrag, GROUP_DRAG, moveDevices, moveGroups, moveSensors, resume, SENSOR_DRAG, startDrag } from '../lib/actions';
  import Modal from './Modal.svelte';
  import { go } from '../lib/router.svelte';
  import ContextMenu, { type MenuItem } from './ContextMenu.svelte';
  import ObjectEditor from './ObjectEditor.svelte';
  import DeleteDialog from './DeleteDialog.svelte';
  import PauseDialog from './PauseDialog.svelte';
  import { route, link } from '../lib/router.svelte';
  import { NUM_STATUS, worst } from '../lib/status';
  import VirtualList from './VirtualList.svelte';
  import StatusDot from './StatusDot.svelte';
  import Counts from './Counts.svelte';

  type Row = { k: 0 | 1 | 2; i: number; depth: number };

  // ---- Kontextmenü (Rechtsklick) ----
  let menu = $state<{ x: number; y: number; title: string; items: MenuItem[] } | null>(null);
  // id = 0: neu anlegen unter parent; sonst bestehendes Objekt bearbeiten
  let editor = $state<{ kind: 'group' | 'device' | 'sensor'; id?: number; parent?: number } | null>(null);
  let del = $state<{ kind: 'group' | 'device' | 'sensor'; id: number; parentPath: string } | null>(null);
  let pausing = $state<{ kind: 'group' | 'device' | 'sensor'; id: number } | null>(null);

  /** Pausieren (mit Dialog für Dauer und Grund) bzw. Fortsetzen, je nach eigenem Pausenzustand des Objekts */
  function pauseItem(kind: 'group' | 'device' | 'sensor', id: number, paused: boolean): MenuItem {
    return paused
      ? { label: 'Fortsetzen', icon: 'play', action: () => resume(kind, [id]) }
      : { label: 'Pausieren …', icon: 'pause', action: () => (pausing = { kind, id }) };
  }

  function openMenu(e: MouseEvent, r: Row) {
    // Alle Einträge des Menüs ändern etwas: mit Lese-Rechten das normale Browsermenü lassen
    if (!can('write')) return;
    e.preventDefault();
    const m = model;
    const items: MenuItem[] = [];
    let title = '';
    if (r.k === 0) {
      title = m.gName[r.i];
      items.push({ label: 'Bearbeiten …', icon: 'edit', action: () => (editor = { kind: 'group', id: m.gId[r.i] }) });
      items.push({ label: 'Gerät erstellen', icon: 'plus', action: () => (editor = { kind: 'device', parent: m.gId[r.i] }) });
      items.push(pauseItem('group', m.gId[r.i], m.gPaused[r.i]));
      if (m.gParent[r.i] >= 0)
        items.push({
          label: 'Gruppe löschen …',
          icon: 'trash',
          danger: true,
          action: () => (del = { kind: 'group', id: m.gId[r.i], parentPath: 'group/' + m.gId[m.gParent[r.i]] }),
        });
    } else if (r.k === 1) {
      title = `${m.dName[r.i]} · ${m.dHost[r.i]}`;
      items.push({ label: 'Bearbeiten …', icon: 'edit', action: () => (editor = { kind: 'device', id: m.dId[r.i] }) });
      items.push({ label: 'Sensor erstellen', icon: 'plus', action: () => (editor = { kind: 'sensor', parent: m.dId[r.i] }) });
      items.push(pauseItem('device', m.dId[r.i], m.dPaused[r.i]));
      items.push({
        label: 'Gerät löschen …',
        icon: 'trash',
        danger: true,
        action: () => (del = { kind: 'device', id: m.dId[r.i], parentPath: 'group/' + m.gId[m.dGroup[r.i]] }),
      });
    } else {
      const di = m.sDev[r.i];
      title = `${m.sName[r.i]} · ${m.dName[di]}`;
      items.push({ label: 'Bearbeiten …', icon: 'edit', action: () => (editor = { kind: 'sensor', id: m.sId[r.i] }) });
      items.push({ label: 'Sensor erstellen', icon: 'plus', action: () => (editor = { kind: 'sensor', parent: m.dId[di] }) });
      items.push(pauseItem('sensor', m.sId[r.i], m.sPaused[r.i]));
      items.push({
        label: 'Sensor löschen …',
        icon: 'trash',
        danger: true,
        action: () => (del = { kind: 'sensor', id: m.sId[r.i], parentPath: 'device/' + m.dId[di] }),
      });
    }
    menu = { x: e.clientX, y: e.clientY, title, items };
  }

  /** Liegt das gerade geöffnete Objekt im gelöschten Objekt (oder ist es selbst)? */
  function openInside(kind: 'group' | 'device' | 'sensor', id: number): boolean {
    const r = route.r;
    const m = model;
    if (r.name === kind && r.id === id) return true;
    let gi = -1,
      di = -1;
    if (r.name === 'sensor') {
      const si = m.sIdx.get(r.id);
      if (si === undefined) return false;
      di = m.sDev[si];
      gi = m.dGroup[di];
    } else if (r.name === 'device') {
      di = m.dIdx.get(r.id) ?? -1;
      gi = di >= 0 ? m.dGroup[di] : -1;
    } else if (r.name === 'group') gi = m.gIdx.get(r.id) ?? -1;
    if (kind === 'device') return di >= 0 && m.dId[di] === id;
    if (kind === 'group') return gi >= 0 && m.groupPath(gi).some((g) => m.gId[g] === id);
    return false;
  }

  // ---- Drag & Drop: Sensoren auf Geräte, Geräte und Gruppen auf Gruppen ziehen ----
  let dropDev = $state(-1); // Geräte-Index, über dem gerade ein Sensor gezogen wird
  let dropGroup = $state(-1); // Gruppen-Index, über dem gerade ein Gerät oder eine Gruppe gezogen wird
  // Gruppen verschieben nehmen ganze Teilbäume mit: erst nach Bestätigung
  let moving = $state<{ ids: number[]; target: number } | null>(null);
  let movingBusy = $state(false);

  function dragSensor(e: DragEvent, si: number) {
    startDrag(e, SENSOR_DRAG, [model.sId[si]], model.sName[si]);
  }
  function dragDevice(e: DragEvent, di: number) {
    startDrag(e, DEVICE_DRAG, [model.dId[di]], model.dName[di]);
  }
  function dragGroup(e: DragEvent, gi: number) {
    startDrag(e, GROUP_DRAG, [model.gId[gi]], model.gName[gi]);
  }
  function dragEnd() {
    dropDev = -1;
    dropGroup = -1;
    endDrag();
  }

  function over(e: DragEvent, di: number) {
    if (!can('write') || !e.dataTransfer?.types.includes(SENSOR_DRAG)) return;
    e.preventDefault();
    e.dataTransfer.dropEffect = 'move';
    dropDev = di;
  }
  function leave(di: number) {
    if (dropDev === di) dropDev = -1;
  }
  async function drop(e: DragEvent, di: number) {
    const raw = e.dataTransfer?.getData(SENSOR_DRAG);
    dropDev = -1;
    if (!raw) return;
    e.preventDefault();
    const m = model;
    // Sensoren, die schon auf dem Zielgerät sind, auslassen
    const ids = raw
      .split(',')
      .map(Number)
      .filter((id) => {
        const si = m.sIdx.get(id);
        return si !== undefined && m.sDev[si] !== di;
      });
    if (!ids.length) return;
    expand('d' + m.dId[di]);
    await moveSensors(ids, m.dId[di], `„${m.dName[di]}“ (${m.dHost[di]})`);
  }

  /** Darf die gezogene Gruppe hierhin? Nicht in sich selbst, einen Nachfahren oder den bisherigen Parent. */
  function groupTargetOk(gi: number): boolean {
    const m = model;
    const path = m.groupPath(gi).map((g) => m.gId[g]);
    return dragging.groups.every((id) => {
      const src = m.gIdx.get(id);
      return src !== undefined && !path.includes(id) && m.gParent[src] !== gi;
    });
  }
  function overGroup(e: DragEvent, gi: number) {
    const t = e.dataTransfer?.types;
    if (!can('write') || !t) return;
    if (!t.includes(DEVICE_DRAG) && !(t.includes(GROUP_DRAG) && groupTargetOk(gi))) return;
    e.preventDefault();
    e.dataTransfer!.dropEffect = 'move';
    dropGroup = gi;
  }
  function leaveGroup(gi: number) {
    if (dropGroup === gi) dropGroup = -1;
  }
  async function dropOnGroup(e: DragEvent, gi: number) {
    const devRaw = e.dataTransfer?.getData(DEVICE_DRAG);
    const grpRaw = e.dataTransfer?.getData(GROUP_DRAG);
    dropGroup = -1;
    if (!devRaw && !grpRaw) return;
    e.preventDefault();
    const m = model;
    if (devRaw) {
      // Geräte, die schon in der Zielgruppe sind, auslassen
      const ids = devRaw
        .split(',')
        .map(Number)
        .filter((id) => {
          const di = m.dIdx.get(id);
          return di !== undefined && m.dGroup[di] !== gi;
        });
      if (!ids.length) return;
      expand('g' + m.gId[gi]);
      await moveDevices(ids, m.gId[gi], `„${m.gName[gi]}“`);
    } else if (grpRaw) {
      const path = m.groupPath(gi).map((g) => m.gId[g]);
      const ids = grpRaw
        .split(',')
        .map(Number)
        .filter((id) => {
          const src = m.gIdx.get(id);
          return src !== undefined && !path.includes(id) && m.gParent[src] !== gi;
        });
      endDrag();
      if (ids.length) moving = { ids, target: gi };
    }
  }
  async function confirmMove() {
    if (!moving) return;
    const { ids, target } = moving;
    movingBusy = true;
    expand('g' + model.gId[target]);
    await moveGroups(ids, model.gId[target], `„${model.gName[target]}“`);
    movingBusy = false;
    moving = null;
  }
  /** Inhalt der zu verschiebenden Gruppen (für die Bestätigung) */
  const movingInfo = $derived.by(() => {
    if (!moving) return null;
    const m = model;
    let devices = 0,
      sensors = 0;
    const names: string[] = [];
    for (const id of moving.ids) {
      const gi = m.gIdx.get(id);
      if (gi === undefined) continue;
      names.push(m.gName[gi]);
      sensors += m.sensorsOfGroup(gi).length;
      const walk = (g: number) => {
        devices += m.gDevices[g].length;
        m.gChildren[g].forEach(walk);
      };
      walk(gi);
    }
    return { names, devices, sensors, target: m.gName[moving.target] };
  });

  function expand(key: string) {
    if (expanded.has(key)) return;
    expanded = new Set([...expanded, key]);
    save();
  }

  const KEY = 'ausfallnix.tree.expanded';
  let expanded = $state(load());
  function load(): Set<string> {
    try {
      return new Set(JSON.parse(localStorage.getItem(KEY) ?? '[]'));
    } catch {
      return new Set();
    }
  }
  function save() {
    try {
      localStorage.setItem(KEY, JSON.stringify([...expanded]));
    } catch {
      /* egal */
    }
  }
  function toggle(key: string) {
    const n = new Set(expanded);
    if (n.has(key)) n.delete(key);
    else n.add(key);
    expanded = n;
    save();
  }

  const rows = $derived.by(() => {
    live.topoRev;
    const m = model;
    const out: Row[] = [];
    if (!m.gId.length) return out;
    const walk = (g: number, depth: number) => {
      out.push({ k: 0, i: g, depth });
      // Root ist immer offen
      if (g !== m.root && !expanded.has('g' + m.gId[g])) return;
      for (const c of m.gChildren[g]) walk(c, depth + 1);
      for (const d of m.gDevices[g]) {
        out.push({ k: 1, i: d, depth: depth + 1 });
        if (expanded.has('d' + m.dId[d])) for (const s of m.dSensors[d]) out.push({ k: 2, i: s, depth: depth + 2 });
      }
    };
    walk(m.root, 0);
    return out;
  });

  // Ausgewähltes Objekt: Elternknoten aufklappen und hinscrollen
  const selKey = $derived.by(() => {
    const r = route.r;
    return r.name === 'group' ? 'g' + r.id : r.name === 'device' ? 'd' + r.id : r.name === 'sensor' ? 's' + r.id : '';
  });
  $effect(() => {
    live.topoRev;
    const r = route.r;
    const m = model;
    let gi = -1;
    if (r.name === 'device') gi = m.dGroup[m.dIdx.get(r.id) ?? -1] ?? -1;
    else if (r.name === 'sensor') {
      const si = m.sIdx.get(r.id);
      if (si !== undefined) {
        const di = m.sDev[si];
        gi = m.dGroup[di];
        if (!expanded.has('d' + m.dId[di])) {
          expanded = new Set([...expanded, 'd' + m.dId[di]]);
        }
      }
    } else if (r.name === 'group') gi = m.gParent[m.gIdx.get(r.id) ?? -1] ?? -1;
    if (gi === undefined || gi < 0) return;
    const add = m.groupPath(gi).map((g) => 'g' + m.gId[g]).filter((k) => !expanded.has(k));
    if (add.length) expanded = new Set([...expanded, ...add]);
  });
  const selIndex = $derived(
    rows.findIndex((r) => {
      const m = model;
      return (
        (r.k === 0 ? 'g' + m.gId[r.i] : r.k === 1 ? 'd' + m.dId[r.i] : 's' + m.sId[r.i]) === selKey
      );
    }),
  );
</script>

{#snippet chevron()}
  <svg width="10" height="10" viewBox="0 0 10 10" aria-hidden="true"><path d="M3 1.5 6.5 5 3 8.5" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round" /></svg>
{/snippet}

<div class="tree">
  <VirtualList count={rows.length} rowHeight={31} scrollToIndex={selIndex}>
    {#snippet row(n)}
      {@const r = rows[n]}
      {#if r.k === 0}
        {@const key = 'g' + M().gId[r.i]}
        {@const movable = can('write') && r.i !== M().root}
        <a class="row" class:sel={selKey === key} class:drop={dropGroup === r.i} class:grab={movable} href={link('group/' + M().gId[r.i])} style:padding-left="{6 + r.depth * 14}px"
          draggable={movable} ondragstart={(e) => dragGroup(e, r.i)} ondragend={dragEnd}
          ondragover={(e) => overGroup(e, r.i)} ondragleave={() => leaveGroup(r.i)} ondrop={(e) => dropOnGroup(e, r.i)}
          oncontextmenu={(e) => openMenu(e, r)}
          title={movable ? 'Auf eine andere Gruppe ziehen, um die Gruppe zu verschieben' : undefined}>
          {#if r.i !== M().root}
            <button class="caret ghost" class:open={expanded.has(key)} aria-label="aufklappen"
              onclick={(e) => { e.preventDefault(); e.stopPropagation(); toggle(key); }}>{@render chevron()}</button>
          {:else}<span class="caret"></span>{/if}
          <StatusDot s={worst(M().gCounts, r.i * NUM_STATUS)} />
          <span class="ic"><Icon name="folder" size={15} /></span>
          <span class="name ellipsis group" class:paused={M().gPaused[r.i]}>{M().gName[r.i]}</span>
          <Counts counts={M().gCounts} off={r.i * NUM_STATUS} rev={live.rev} />
        </a>
      {:else if r.k === 1}
        {@const key = 'd' + M().dId[r.i]}
        <a class="row" class:sel={selKey === key} class:drop={dropDev === r.i} class:grab={can('write')} href={link('device/' + M().dId[r.i])} style:padding-left="{6 + r.depth * 14}px"
          draggable={can('write')} ondragstart={(e) => dragDevice(e, r.i)} ondragend={dragEnd}
          ondragover={(e) => over(e, r.i)} ondragleave={() => leave(r.i)} ondrop={(e) => drop(e, r.i)}
          oncontextmenu={(e) => openMenu(e, r)}
          title={can('write') ? 'Auf eine andere Gruppe ziehen, um das Gerät zu verschieben' : undefined}>
          <button class="caret ghost" class:open={expanded.has(key)} aria-label="aufklappen"
            onclick={(e) => { e.preventDefault(); e.stopPropagation(); toggle(key); }}>{@render chevron()}</button>
          <StatusDot s={worst(M().dCounts, r.i * NUM_STATUS)} />
          <span class="ic"><Icon name="server" size={15} /></span>
          <span class="name ellipsis" class:paused={M().dPaused[r.i]}>{M().dName[r.i]}</span>
          <Counts counts={M().dCounts} off={r.i * NUM_STATUS} rev={live.rev} />
        </a>
      {:else}
        {@const key = 's' + M().sId[r.i]}
        {@const dev = M().sDev[r.i]}
        <a class="row sensor" class:sel={selKey === key} class:drop={dropDev === dev} href={link('sensor/' + M().sId[r.i])} style:padding-left="{6 + r.depth * 14}px"
          draggable={can('write')} ondragstart={(e) => dragSensor(e, r.i)} ondragend={dragEnd}
          ondragover={(e) => over(e, dev)} ondragleave={() => leave(dev)} ondrop={(e) => drop(e, dev)}
          oncontextmenu={(e) => openMenu(e, r)}
          title={can('write') ? 'Auf ein anderes Gerät ziehen, um den Sensor zu verschieben' : undefined}>
          <span class="caret"></span>
          <StatusDot s={M().sStatus[r.i]} size={7} />
          <span class="ic"><Icon name={sensorIcon(M().sType[r.i])} size={14} /></span>
          <span class="name ellipsis">{M().sName[r.i]}</span>
        </a>
      {/if}
    {/snippet}
  </VirtualList>
</div>

{#if menu}
  {#key menu}
    <ContextMenu x={menu.x} y={menu.y} title={menu.title} items={menu.items} onclose={() => (menu = null)} />
  {/key}
{/if}
{#if pausing}
  <PauseDialog kind={pausing.kind} ids={[pausing.id]} onclose={() => (pausing = null)} />
{/if}
{#if editor}
  <ObjectEditor kind={editor.kind} id={editor.id} parent={editor.parent} onclose={() => (editor = null)} />
{/if}
{#if moving && movingInfo}
  <Modal title="Gruppe verschieben" onclose={() => (moving = null)}>
    <p>
      {movingInfo.names.length === 1 ? `Gruppe „${movingInfo.names[0]}“` : `${movingInfo.names.length} Gruppen`}
      mit {movingInfo.devices} {movingInfo.devices === 1 ? 'Gerät' : 'Geräten'} und {movingInfo.sensors}
      {movingInfo.sensors === 1 ? 'Sensor' : 'Sensoren'} nach „{movingInfo.target}“ verschieben?
    </p>
    <p class="muted">Geerbte Einstellungen und Abhängigkeiten kommen danach von der neuen übergeordneten Gruppe.</p>
    {#snippet footer()}
      <button onclick={() => (moving = null)}>Abbrechen</button>
      <button class="primary" disabled={movingBusy} onclick={confirmMove}>Verschieben</button>
    {/snippet}
  </Modal>
{/if}
{#if del}
  {@const d = del}
  <DeleteDialog
    kind={d.kind}
    ids={[d.id]}
    onclose={() => (del = null)}
    ondone={() => openInside(d.kind, d.id) && go(d.parentPath)}
  />
{/if}

<style>
  .tree {
    height: 100%;
  }
  .row {
    display: flex;
    align-items: center;
    gap: 7px;
    height: 29px;
    margin-bottom: 2px;
    padding-right: 8px;
    cursor: pointer;
    border-radius: 9px;
    color: var(--text);
  }
  .row:hover {
    background: var(--hover);
    color: var(--text);
  }
  .row.sel {
    background: var(--sel);
    box-shadow: var(--shadow-pill);
  }
  /* Ablageziel beim Ziehen */
  .row.drop {
    background: var(--accent-soft);
    box-shadow: inset 0 0 0 2px var(--accent);
  }
  .row.sensor[draggable='true'],
  .row.grab {
    cursor: grab;
  }
  .name {
    flex: 1;
    min-width: 0;
  }
  .name.group {
    font-weight: 700;
  }
  .name.paused {
    color: var(--muted);
    font-style: italic;
  }
  .sensor .name {
    color: var(--muted);
  }
  .ic {
    color: var(--faint);
    display: flex;
    margin-left: -1px;
  }
  .row.sel .ic {
    color: var(--accent);
  }
  .caret {
    width: 16px;
    height: 16px;
    padding: 0;
    flex: none;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    font-size: 10px;
    color: var(--muted);
    transition: transform 0.1s;
  }
  .caret.open {
    transform: rotate(90deg);
  }
</style>
