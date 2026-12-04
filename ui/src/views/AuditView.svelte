<script lang="ts">
  // Audit-Log (nur Rolle admin): wer hat wann was geändert. Gefiltert wird im Browser über die geladenen Einträge.
  import { api } from '../lib/api';
  import { live, model } from '../lib/store.svelte';
  import { link } from '../lib/router.svelte';
  import { dateTime, num } from '../lib/format';
  import Icon from '../components/Icon.svelte';

  interface Entry {
    time: string;
    api_key_id: number | null;
    api_key_name: string | null;
    action: string;
    object_kind: string;
    object_id: number | null;
    data: unknown;
  }

  const ACTION_LABEL: Record<string, string> = {
    create: 'Erstellt',
    update: 'Geändert',
    delete: 'Gelöscht',
    pause: 'Pausiert',
    resume: 'Fortgesetzt',
    acknowledge: 'Bestätigt',
    tags: 'Tags gesetzt',
    dependencies: 'Abhängigkeiten gesetzt',
    import: 'Import',
    snmp_auto_sensors: 'SNMP-Discovery',
    login: 'Login',
    logout: 'Logout',
  };
  const KIND_LABEL: Record<string, string> = {
    group: 'Gruppe',
    device: 'Gerät',
    sensor: 'Sensor',
    channel: 'Kanal',
    api_key: 'API-Key',
    ui_session: 'Weboberfläche',
    notification_target: 'Benachrichtigungsziel',
    notification_trigger: 'Benachrichtigungsregel',
  };
  const LIMITS = [100, 500, 1000, 5000, 10000];

  let entries = $state<Entry[]>([]);
  let error = $state<string | null>(null);
  let loading = $state(false);
  let limit = $state(500);
  let fKey = $state('');
  let fAction = $state('');
  let fKind = $state('');
  let fText = $state('');
  let open = $state(new Set<number>());

  async function load() {
    loading = true;
    try {
      entries = await api.get<Entry[]>(`/audit-log?limit=${limit}`);
      error = null;
      open = new Set();
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    }
    loading = false;
  }
  $effect(() => {
    limit;
    load();
  });

  const keyName = (e: Entry) => e.api_key_name ?? (e.api_key_id === null ? 'System' : `Key #${e.api_key_id}`);
  const uniq = (xs: string[]) => [...new Set(xs)].sort((a, b) => a.localeCompare(b));
  const keys = $derived(uniq(entries.map(keyName)));
  const actions = $derived(uniq(entries.map((e) => e.action)));
  const kinds = $derived(uniq(entries.map((e) => e.object_kind)));

  const details = (d: unknown) => (d === null || d === undefined ? '' : JSON.stringify(d));

  /** Name und Link des Objekts, solange es noch existiert */
  function target(e: Entry, _rev: number): { label: string; href?: string; gone?: boolean } {
    const kind = KIND_LABEL[e.object_kind] ?? e.object_kind;
    const id = e.object_id;
    if (id === null) return { label: kind };
    const m = model;
    const known: Record<string, [Map<number, number>, string[]] | undefined> = {
      group: [m.gIdx, m.gName],
      device: [m.dIdx, m.dName],
      sensor: [m.sIdx, m.sName],
    };
    const k = known[e.object_kind];
    if (!k) return { label: `${kind} #${id}` };
    const i = k[0].get(id);
    if (i === undefined) return { label: `${kind} #${id}`, gone: true };
    return { label: `${kind}: ${k[1][i]}`, href: link(`${e.object_kind}/${id}`) };
  }

  const filtered = $derived.by(() => {
    const t = fText.trim().toLowerCase();
    return entries
      .map((e, i) => ({ e, i }))
      .filter(
        ({ e }) =>
          (!fKey || keyName(e) === fKey) &&
          (!fAction || e.action === fAction) &&
          (!fKind || e.object_kind === fKind) &&
          (!t || `${keyName(e)} ${e.object_id ?? ''} ${details(e.data)}`.toLowerCase().includes(t)),
      );
  });

  function toggle(i: number) {
    const n = new Set(open);
    if (n.has(i)) n.delete(i);
    else n.add(i);
    open = n;
  }
</script>

<div class="view">
  <div class="head">
    <h1>Audit-Log</h1>
    <span class="muted">Wer hat wann was geändert</span>
    <span style:flex="1"></span>
    <button onclick={load} disabled={loading}><Icon name="refresh" size={15} />Neu laden</button>
  </div>

  <div class="filters">
    <select bind:value={fKey} aria-label="Key">
      <option value="">Alle Keys</option>
      {#each keys as k (k)}<option value={k}>{k}</option>{/each}
    </select>
    <select bind:value={fAction} aria-label="Aktion">
      <option value="">Alle Aktionen</option>
      {#each actions as a (a)}<option value={a}>{ACTION_LABEL[a] ?? a}</option>{/each}
    </select>
    <select bind:value={fKind} aria-label="Objekttyp">
      <option value="">Alle Objekte</option>
      {#each kinds as k (k)}<option value={k}>{KIND_LABEL[k] ?? k}</option>{/each}
    </select>
    <input bind:value={fText} placeholder="Suchen in ID und Details …" />
    <label class="lim">Letzte
      <select bind:value={limit}>
        {#each LIMITS as l (l)}<option value={l}>{num(l)}</option>{/each}
      </select>
      Einträge
    </label>
  </div>

  {#if error}<div class="panel empty">Fehler: {error}</div>{/if}

  <div class="panel list">
    <div class="row hd"><span>Zeit</span><span>Key</span><span>Aktion</span><span>Objekt</span><span>Details</span></div>
    {#each filtered as { e, i } (i)}
      {@const t = target(e, live.topoRev)}
      {@const d = details(e.data)}
      <div class="row">
        <span class="muted num nowrap">{dateTime(e.time)}</span>
        <span class="ellipsis"><b>{keyName(e)}</b></span>
        <span class="ellipsis"><span class="act {e.action}">{ACTION_LABEL[e.action] ?? e.action}</span></span>
        <span class="ellipsis">
          {#if t.href}<a href={t.href}>{t.label}</a>
          {:else}<span class:faint={t.gone} title={t.gone ? 'Objekt existiert nicht mehr' : undefined}>{t.label}</span>{/if}
        </span>
        {#if d}
          <button class="ghost det" onclick={() => toggle(i)} aria-expanded={open.has(i)}>
            <span class="ellipsis mono">{d}</span><span class="faint">{open.has(i) ? '▾' : '▸'}</span>
          </button>
        {:else}
          <span></span>
        {/if}
        {#if open.has(i)}<pre class="mono full">{JSON.stringify(e.data, null, 2)}</pre>{/if}
      </div>
    {:else}
      <div class="empty">{loading ? 'Lade …' : entries.length ? 'Keine Einträge für diesen Filter' : 'Keine Einträge'}</div>
    {/each}
  </div>
  {#if entries.length}
    <p class="faint small">
      {num(filtered.length)} von {num(entries.length)} geladenen Einträgen. Passwörter und Communities werden im Log maskiert.
    </p>
  {/if}
</div>

<style>
  .view {
    display: flex;
    flex-direction: column;
    gap: 12px;
    padding: 12px 24px 24px;
    height: 100%;
    overflow-y: auto;
  }
  .head,
  .filters {
    display: flex;
    align-items: center;
    gap: 12px;
    flex-wrap: wrap;
  }
  .filters {
    gap: 8px;
  }
  .filters input {
    flex: 1;
    min-width: 180px;
  }
  .lim {
    display: flex;
    align-items: center;
    gap: 6px;
    color: var(--muted);
  }
  .list {
    padding: 4px 0;
  }
  .row {
    display: grid;
    grid-template-columns: 150px minmax(100px, 1fr) 150px minmax(140px, 1.5fr) minmax(160px, 2fr);
    gap: 12px;
    align-items: center;
    padding: 8px 16px;
    border-top: 1px solid var(--border);
  }
  .row.hd {
    border-top: none;
    font-size: 12px;
    font-weight: 700;
    color: var(--faint);
  }
  .act {
    font-size: 12px;
    font-weight: 700;
    padding: 2px 9px;
    border-radius: 999px;
    background: var(--hover);
  }
  .act.create {
    background: var(--tint-up);
    color: var(--st-up);
  }
  .act.delete {
    background: var(--tint-down);
    color: var(--st-down);
  }
  .act.update,
  .act.tags,
  .act.dependencies {
    background: var(--accent-soft);
    color: var(--accent);
  }
  .act.pause {
    background: var(--tint-paused);
    color: var(--st-paused);
  }
  .det {
    display: flex;
    align-items: center;
    gap: 6px;
    justify-content: space-between;
    min-width: 0;
    padding: 2px 6px;
    font-weight: 400;
    font-size: 12px;
    color: var(--muted);
  }
  .full {
    grid-column: 1 / -1;
    margin: 0;
    padding: 10px 12px;
    font-size: 12px;
    white-space: pre-wrap;
    word-break: break-all;
    background: var(--panel-2);
    border: 1px solid var(--border);
    border-radius: var(--radius-sm);
  }
  .small {
    font-size: 12px;
  }
  @media (max-width: 860px) {
    .view {
      padding: 12px 16px 16px;
    }
    .row {
      grid-template-columns: minmax(0, 1fr) auto;
    }
    .row > :nth-child(2),
    .row > :nth-child(4),
    .row > :nth-child(5) {
      display: none;
    }
  }
</style>
