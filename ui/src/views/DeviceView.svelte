<script lang="ts">
  import { can } from '../lib/auth.svelte';
  import Icon from '../components/Icon.svelte';
  import { live, model, M } from '../lib/store.svelte';
  import { api } from '../lib/api';
  import { NUM_STATUS, S_PAUSED, worst } from '../lib/status';
  import { dateTime } from '../lib/format';
  import { checkNow, resume } from '../lib/actions';
  import Breadcrumb from '../components/Breadcrumb.svelte';
  import Counts from '../components/Counts.svelte';
  import StatusPill from '../components/StatusPill.svelte';
  import SensorTable from '../components/SensorTable.svelte';
  import PauseDialog from '../components/PauseDialog.svelte';
  import ObjectEditor from '../components/ObjectEditor.svelte';
  import DeleteDialog from '../components/DeleteDialog.svelte';
  import SnmpAutoDialog from '../components/SnmpAutoDialog.svelte';
  import { go } from '../lib/router.svelte';

  let { id }: { id: number } = $props();
  const di = $derived((live.topoRev, model.dIdx.get(id) ?? -1));
  const sensors = $derived((live.topoRev, di < 0 ? [] : model.dSensors[di]));

  interface Device {
    settings: Record<string, unknown>;
    master_sensor_id: number | null;
    paused: boolean;
    paused_until: string | null;
    pause_reason: string | null;
    created_at: string;
  }
  let detail = $state<Device | null>(null);
  let tags = $state<string[]>([]);
  let pausing = $state(false);
  let editor = $state<{ kind: 'device' | 'sensor'; id: number } | null>(null);
  let deleting = $state(false);
  let snmp = $state(false);

  $effect(() => {
    live.topoRev; // nach Änderungen (Pause etc.) neu laden
    const cur = id;
    detail = null;
    api.get<Device>(`/devices/${cur}`).then((d) => cur === id && (detail = d)).catch(() => {});
    api.get<string[]>(`/devices/${cur}/tags`).then((t) => cur === id && (tags = t)).catch(() => {});
  });

  const master = $derived.by(() => {
    const m = M();
    const si = detail?.master_sensor_id != null ? m.sIdx.get(detail.master_sensor_id) : undefined;
    return si === undefined ? null : m.sName[si];
  });
</script>

{#if di < 0}
  <div class="empty">Gerät #{id} nicht gefunden</div>
{:else}
  <div class="view">
    <header class="head">
      <Breadcrumb group={M().dGroup[di]} />
      <div class="title">
        <span class="hic"><Icon name="server" size={20} /></span>
        <h1>{M().dName[di]}</h1>
        <StatusPill s={M().dPaused[di] ? S_PAUSED : worst(M().dCounts, di * NUM_STATUS)} />
        <span class="mono muted">{M().dHost[di]}</span>
        {#each tags as t}<span class="tag">{t}</span>{/each}
        <span style:flex="1"></span>
        {#if can('write')}
        <button class="primary" onclick={() => (editor = { kind: 'sensor', id: 0 })}><Icon name="plus" size={15} />Sensor</button>
        <button onclick={() => (snmp = true)} title="Sensoren per SNMP-Abfrage automatisch anlegen">SNMP-Discovery</button>
        <button onclick={() => (editor = { kind: 'device', id })}><Icon name="edit" size={15} />Bearbeiten</button>
        <button onclick={() => checkNow(sensors.map((i) => model.sId[i]))}><Icon name="refresh" size={15} />Alle prüfen</button>
        {#if M().dPaused[di]}
          <button onclick={() => resume('device', [id])}><Icon name="play" size={15} />Fortsetzen</button>
        {:else}
          <button onclick={() => (pausing = true)}><Icon name="pause" size={15} />Pausieren</button>
        {/if}
        <button class="danger" onclick={() => (deleting = true)}><Icon name="trash" size={15} />Löschen</button>
        {/if}
      </div>
      <div class="sub muted">
        <Counts counts={M().dCounts} off={di * NUM_STATUS} showUp rev={live.rev} />
        {#if master}<span>Master-Sensor: <b>{master}</b> (alle anderen hängen davon ab)</span>{/if}
        {#if detail?.paused}
          <span>Pausiert{detail.pause_reason ? `: ${detail.pause_reason}` : ''}{detail.paused_until ? ` bis ${dateTime(detail.paused_until)}` : ''}</span>
        {/if}
      </div>
    </header>
    <div class="panel content">
      <SensorTable indices={sensors} showDevice={false} />
    </div>
    {#if detail && Object.keys(detail.settings).length}
      <details class="panel settings">
        <summary>Einstellungen dieses Geräts</summary>
        <pre class="mono">{JSON.stringify(detail.settings, null, 2)}</pre>
      </details>
    {/if}
  </div>
  {#if pausing}<PauseDialog kind="device" ids={[id]} onclose={() => (pausing = false)} />{/if}
  {#if editor}<ObjectEditor kind={editor.kind} id={editor.id} parent={id} onclose={() => (editor = null)} />{/if}
  {#if snmp}<SnmpAutoDialog deviceId={id} onclose={() => (snmp = false)} />{/if}
  {#if deleting}
    {@const groupId = M().gId[M().dGroup[di]]}
    <DeleteDialog kind="device" ids={[id]} onclose={() => (deleting = false)} ondone={() => go('group/' + groupId)} />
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
    gap: 14px;
    flex-wrap: wrap;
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
  .tag {
    font-size: 11px;
    padding: 1px 7px;
    border-radius: 9px;
    background: var(--accent-soft);
    color: var(--accent);
  }
  .content {
    flex: 1;
    min-height: 0;
    overflow: hidden;
  }
  .settings summary {
    padding: 8px 12px;
    cursor: pointer;
    color: var(--muted);
  }
  .settings pre {
    margin: 0;
    padding: 0 12px 12px;
  }
</style>
