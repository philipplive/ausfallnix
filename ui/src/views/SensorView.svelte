<script lang="ts">
  import { can } from '../lib/auth.svelte';
  import { sensorIcon, typeLabel } from '../lib/catalog.svelte';
  import Icon from '../components/Icon.svelte';
  import { live, model, M } from '../lib/store.svelte';
  import { api } from '../lib/api';
  import { link } from '../lib/router.svelte';
  import { S_DOWN, STATUS_LABEL, statusCode, statusVar } from '../lib/status';
  import { ago, dateTime, dur, fmtValue } from '../lib/format';
  import { acknowledge, checkNow, resume } from '../lib/actions';
  import { run, toast } from '../lib/toast.svelte';
  import Breadcrumb from '../components/Breadcrumb.svelte';
  import StatusPill from '../components/StatusPill.svelte';
  import StatusDot from '../components/StatusDot.svelte';
  import Chart from '../components/Chart.svelte';
  import PauseDialog from '../components/PauseDialog.svelte';
  import Modal from '../components/Modal.svelte';
  import ObjectEditor from '../components/ObjectEditor.svelte';
  import StatusTimeline from '../components/StatusTimeline.svelte';
  import DeleteDialog from '../components/DeleteDialog.svelte';
  import { go } from '../lib/router.svelte';

  let { id }: { id: number } = $props();
  const si = $derived((live.topoRev, model.sIdx.get(id) ?? -1));

  interface Sensor {
    sensor_type: string;
    config: Record<string, unknown>;
    settings: Record<string, unknown>;
    priority: number;
    paused: boolean;
    paused_until: string | null;
    pause_reason: string | null;
    created_at: string;
  }
  interface Channel {
    id: number;
    key: string;
    name: string;
    unit: string | null;
    is_primary: boolean;
    hidden: boolean;
    limits_enabled: boolean;
    limit_max_error: number | null;
    limit_max_warning: number | null;
    limit_min_warning: number | null;
    limit_min_error: number | null;
    limit_message: string | null;
  }
  interface Series {
    channel: { id: number; key: string; name: string; unit: string | null };
    /** Spaltenweise (format=columns): Zeit in Unix-Sekunden; min/max fehlen bei Rohdaten */
    columns: { t: number[]; avg: number[]; min?: number[]; max?: number[] };
  }
  /** Mehr Punkte pro Kanal lädt die Ansicht nicht: der Server fasst darüber zu gröberen Buckets zusammen */
  const MAX_POINTS = 1500;
  interface ChangeRow {
    time: string;
    old_status: string;
    new_status: string;
    message: string | null;
  }
  interface ResultRow {
    time: string;
    status: string;
    duration_ms: number | null;
    message: string | null;
  }

  const RANGES: [string, string][] = [
    ['-1h', '1 h'],
    ['-6h', '6 h'],
    ['-24h', '24 h'],
    ['-7d', '7 d'],
    ['-30d', '30 d'],
    ['-365d', '1 J'],
  ];
  let range = $state('-24h');
  let zoom = $state<[number, number] | null>(null);

  let sensor = $state<Sensor | null>(null);
  // Heartbeat-Sensor: Adresse, die der überwachte Job aufruft (über denselben Host wie diese Oberfläche)
  const heartbeatUrl = $derived(
    sensor?.sensor_type === 'heartbeat' && typeof sensor.config.token === 'string'
      ? `${location.origin}/heartbeat/${sensor.config.token}`
      : '',
  );
  async function copy(text: string) {
    try {
      await navigator.clipboard.writeText(text);
      toast('In die Zwischenablage kopiert');
    } catch {
      toast('Kopieren nicht möglich – bitte manuell markieren', 'error');
    }
  }
  let channels = $state<Channel[]>([]);
  // raw: die Arrays gehen unverändert an uPlot, Svelte soll sie nicht in Proxies verpacken
  let series = $state.raw<Series[]>([]);
  let resolution = $state('');
  /** Bucket-Breite der Mittelwerte in Sekunden */
  let step = $state<number | null>(null);
  let span = $state<[number, number] | null>(null);
  /** Statuswechsel im angezeigten Zeitraum (für das Statusband) */
  let rangeChanges = $state<ChangeRow[]>([]);
  let history = $state<ChangeRow[]>([]);
  let results = $state<ResultRow[]>([]);
  let uptime = $state<number | null>(null);
  let deps = $state<number[]>([]);
  let loading = $state(false);
  let pausing = $state(false);
  let editCh = $state<Channel | null>(null);
  let editing = $state(false);
  let deleting = $state(false);

  async function loadMeta(sid: number) {
    const [s, ch, h, u, d] = await Promise.all([
      api.get<Sensor>(`/sensors/${sid}`),
      api.get<Channel[]>(`/sensors/${sid}/channels`),
      api.get<{ changes: ChangeRow[] }>(`/sensors/${sid}/history?from=-30d&limit=100`),
      api.get<{ uptime_percent: number | null }>(`/sensors/${sid}/uptime?from=-30d`),
      api
        .get<{ effective_sensor_ids: number[] | null }>(`/sensors/${sid}/dependencies`)
        .catch(() => ({ effective_sensor_ids: [] })),
    ]);
    if (sid !== id) return;
    sensor = s;
    channels = ch;
    history = h.changes;
    uptime = u.uptime_percent;
    deps = d.effective_sensor_ids ?? [];
  }

  async function loadData(sid: number) {
    loading = true;
    try {
      const q = zoom
        ? `from=${new Date(zoom[0] * 1000).toISOString()}&to=${new Date(zoom[1] * 1000).toISOString()}`
        : `from=${range}`;
      const [d, r, h] = await Promise.all([
        api.get<{ channels: Series[]; resolution: string; step: number | null; from: string; to: string }>(
          `/sensors/${sid}/data?${q}&format=columns&max_points=${MAX_POINTS}`,
        ),
        api.get<{ results: ResultRow[] }>(`/sensors/${sid}/results?from=-24h&limit=30`),
        api.get<{ changes: ChangeRow[] }>(`/sensors/${sid}/history?${q}&limit=10000`),
      ]);
      if (sid !== id) return;
      series = d.channels;
      resolution = d.resolution;
      step = d.step;
      span = [Date.parse(d.from) / 1000, Date.parse(d.to) / 1000];
      results = r.results;
      rangeChanges = h.changes;
    } finally {
      loading = false;
    }
  }

  /** Bucket-Breite lesbar: 300 → "5 min", 21600 → "6 h", 172800 → "2 d" */
  function stepLabel(s: number): string {
    if (s % 86400 === 0) return `${s / 86400} d`;
    if (s % 3600 === 0) return `${s / 3600} h`;
    return `${Math.round(s / 60)} min`;
  }

  // Sensorwechsel
  $effect(() => {
    id;
    sensor = null;
    series = [];
    zoom = null;
    history = [];
    rangeChanges = [];
    results = [];
    uptime = null;
    deps = [];
  });
  // Zeitraum/Zoom
  $effect(() => {
    range;
    zoom;
    loadData(id).catch(() => {});
  });
  // Live: nach jedem neuen Check Daten nachladen (max. alle 10 s, nur kurze Zeiträume)
  let lastLive = 0;
  const checked = $derived(si >= 0 ? (live.rev, model.sChecked[si]) : 0);
  const statusNow = $derived(si >= 0 ? (live.rev, model.sStatus[si]) : 0);
  $effect(() => {
    checked;
    if (!checked || zoom || !['-1h', '-6h', '-24h'].includes(range)) return;
    if (Date.now() - lastLive < 10_000) return;
    lastLive = Date.now();
    loadData(id).catch(() => {});
  });
  // Statuswechsel: Verlauf und Uptime aktualisieren
  // (auch Pausieren/Fortsetzen: ändert die Struktur → topoRev)
  $effect(() => {
    statusNow;
    live.topoRev;
    loadMeta(id).catch(() => {});
  });

  const chById = $derived(new Map(channels.map((c) => [c.id, c])));
  const charts = $derived(
    series
      .filter((s) => s.columns.t.length > 0 || chById.get(s.channel.id)?.is_primary)
      .map((s) => {
        const c = chById.get(s.channel.id);
        const { t, avg, min, max } = s.columns;
        // Diskrete Werte (HTTP-Status): höchster Code je Intervall, kein Mittelwert/Band
        const discrete = s.channel.unit === 'code';
        const band = !discrete && !!min && !!max;
        return {
          ch: s.channel,
          stepped: discrete,
          times: t,
          avg: discrete ? (max ?? avg) : avg,
          min: band ? min! : null,
          max: band ? max! : null,
          limits: c?.limits_enabled
            ? {
                max_error: c.limit_max_error,
                max_warning: c.limit_max_warning,
                min_warning: c.limit_min_warning,
                min_error: c.limit_min_error,
              }
            : null,
          last: avg.length ? avg[avg.length - 1] : null,
        };
      }),
  );

  // Limits bearbeiten
  let lim = $state({ enabled: false, max_error: '', max_warning: '', min_warning: '', min_error: '', message: '' });
  function openLimits(c: Channel) {
    editCh = c;
    const s = (v: number | null) => (v === null ? '' : String(v));
    lim = {
      enabled: c.limits_enabled,
      max_error: s(c.limit_max_error),
      max_warning: s(c.limit_max_warning),
      min_warning: s(c.limit_min_warning),
      min_error: s(c.limit_min_error),
      message: c.limit_message ?? '',
    };
  }
  // Kurzfassung der aktiven Limits für die Kanalliste
  function limitText(c: Channel) {
    if (!c.limits_enabled) return '';
    const u = c.unit && c.unit !== '#' ? ` ${c.unit}` : '';
    const parts: string[] = [];
    if (c.limit_min_error !== null) parts.push(`Fehler < ${c.limit_min_error}${u}`);
    if (c.limit_min_warning !== null) parts.push(`Warnung < ${c.limit_min_warning}${u}`);
    if (c.limit_max_warning !== null) parts.push(`Warnung > ${c.limit_max_warning}${u}`);
    if (c.limit_max_error !== null) parts.push(`Fehler > ${c.limit_max_error}${u}`);
    return parts.join(' · ') || 'aktiv, ohne Grenzwerte';
  }
  const listedChannels = $derived(channels.filter((c) => !c.hidden));

  async function saveLimits() {
    if (!editCh) return;
    // Leer = kein Limit. Alles andere muss eine Zahl sein: sonst würde aus "1'000" oder "10 ms" stillschweigend "kein Limit".
    let invalid = '';
    const n = (v: string) => {
      const t = v.trim();
      if (t === '') return null;
      const x = Number(t.replace(',', '.'));
      if (!Number.isFinite(x)) invalid = t;
      return x;
    };
    const body = {
      limits: {
        enabled: lim.enabled,
        max_error: n(lim.max_error),
        max_warning: n(lim.max_warning),
        min_warning: n(lim.min_warning),
        min_error: n(lim.min_error),
        message: lim.message.trim() || null,
      },
    };
    if (invalid) {
      toast(`„${invalid}“ ist keine gültige Zahl (nur Ziffern, z.B. 1000 oder 0.5)`, 'error');
      return;
    }
    const ok = await run(() => api.patch(`/channels/${editCh!.id}`, body), 'Limits gespeichert');
    if (ok !== undefined) {
      editCh = null;
      loadMeta(id);
    }
  }
</script>

{#if si < 0}
  <div class="empty">Sensor #{id} nicht gefunden</div>
{:else}
  {@const di = M().sDev[si]}
  <div class="view">
    <header class="head">
      <Breadcrumb device={di} />
      <div class="title">
        <span class="hic"><Icon name={sensorIcon(M().sType[si])} size={20} /></span>
        <h1>{M().sName[si]}</h1>
        <StatusPill s={M().sStatus[si]} />
        <span class="muted" title={M().sType[si]}>{typeLabel(M().sType[si])}</span>
        <span style:flex="1"></span>
        {#if can('write')}
        <button onclick={() => (editing = true)}><Icon name="edit" size={15} />Bearbeiten</button>
        <button onclick={() => checkNow([id])}><Icon name="refresh" size={15} />Jetzt prüfen</button>
        {#if M().sStatus[si] === S_DOWN}
          <button onclick={() => acknowledge([id], '')}><Icon name="check" size={15} />Bestätigen</button>
        {/if}
        {#if sensor?.paused}
          <button onclick={() => resume('sensor', [id])}><Icon name="play" size={15} />Fortsetzen</button>
        {:else}
          <button onclick={() => (pausing = true)}><Icon name="pause" size={15} />Pausieren</button>
        {/if}
        <button class="danger" onclick={() => (deleting = true)}><Icon name="trash" size={15} />Löschen</button>
        {/if}
      </div>
      <div class="msg" style:border-color={statusVar(M().sStatus[si])}>
        <span class="big num">{fmtValue(M().sValue[si], M().sUnit[si])}</span>
        <span class="ellipsis">{M().sMsg[si] ?? '–'}</span>
        <span class="muted nowrap">seit {ago(M().sSince[si], live.now)} · letzter Check vor {ago(M().sChecked[si], live.now)}</span>
      </div>
    </header>

    <div class="grid">
      <div class="main">
        <div class="toolbar">
          <div class="seg">
            {#each RANGES as [v, l]}
              <button class:on={!zoom && range === v} onclick={() => { zoom = null; range = v; }}>{l}</button>
            {/each}
          </div>
          {#if zoom}
            <button class="small" onclick={() => (zoom = null)}>Zoom zurücksetzen</button>
            <span class="muted">{dateTime(zoom[0])} – {dateTime(zoom[1])}</span>
          {/if}
          <span style:flex="1"></span>
          <span class="faint">{loading ? 'lädt …' : resolution === 'raw' || !step ? 'Rohdaten' : `Mittelwerte ${stepLabel(step)}`} · Bereich ziehen zum Zoomen</span>
        </div>
        {#if span}
          <section class="panel chartbox statusbox">
            <div class="panel-head"><h2>Status</h2></div>
            <div class="panel-body">
              <StatusTimeline from={span[0]} to={span[1]} changes={rangeChanges} current={M().sStatus[si]}
                created={sensor ? Date.parse(sensor.created_at) / 1000 : 0} />
            </div>
          </section>
        {/if}
        {#each charts as c (c.ch.id)}
          {@const chan = chById.get(c.ch.id)}
          <section class="panel chartbox">
            <div class="panel-head">
              <h2>{c.ch.name}</h2>
              <span class="muted num">{fmtValue(c.last, c.ch.unit)}</span>
              {#if chan && can('write')}
                <button class="small" onclick={() => openLimits(chan)}>
                  Limits{chan.limits_enabled ? ' ✓' : ''}
                </button>
              {/if}
            </div>
            <div class="panel-body">
              {#if c.times.length === 0}
                <div class="empty">Keine Daten im Zeitraum</div>
              {:else}
                <Chart times={c.times} avg={c.avg} min={c.min} max={c.max} unit={c.ch.unit} limits={c.limits}
                  xmin={span?.[0]} xmax={span?.[1]} stepped={c.stepped}
                  onzoom={(a, b) => (zoom = [a, b])} />
              {/if}
            </div>
          </section>
        {:else}
          <div class="panel empty">{loading ? 'Lade Daten …' : 'Noch keine Messwerte'}</div>
        {/each}
      </div>

      <aside class="side">
        <section class="panel">
          <div class="panel-head"><h2>Übersicht</h2></div>
          <dl class="panel-body kv">
            <dt>Uptime 30 d</dt>
            <dd class="num"><b>{uptime === null ? '–' : `${uptime.toFixed(3)} %`}</b></dd>
            <dt>Gerät</dt>
            <dd><a href={link('device/' + M().dId[di])}>{M().dName[di]}</a> <span class="mono muted">{M().dHost[di]}</span></dd>
            <dt>Intervall</dt>
            <dd>{dur(M().sInterval[si])}</dd>
            <dt>Priorität</dt>
            <dd>{'★'.repeat(M().sPrio[si])}<span class="faint">{'★'.repeat(5 - M().sPrio[si])}</span></dd>
            {#if sensor?.paused}
              <dt>Pausiert</dt>
              <dd>{sensor.pause_reason ?? '–'}{sensor.paused_until ? ` (bis ${dateTime(sensor.paused_until)})` : ''}</dd>
            {/if}
            {#if deps.length}
              <dt>Abhängig von</dt>
              <dd>
                {#each deps as d}
                  {@const k = M().sIdx.get(d)}
                  <div>
                    {#if k !== undefined}
                      <StatusDot s={M().sStatus[k]} size={7} />
                      <a href={link('sensor/' + d)}>{M().dName[M().sDev[k]]} · {M().sName[k]}</a>
                    {:else}#{d}{/if}
                  </div>
                {/each}
              </dd>
            {/if}
            {#if heartbeatUrl}
              <dt>Heartbeat-URL</dt>
              <dd class="hb">
                <code class="mono">{heartbeatUrl}</code>
                <button class="small ghost" onclick={() => copy(heartbeatUrl)} aria-label="URL kopieren"><Icon name="copy" size={14} /></button>
                <div class="faint">
                  Am Ende des Jobs aufrufen (z.B. mit curl). <code>…/fail</code> meldet einen Fehler,
                  <code>?msg=…</code> eine kurze Meldung.
                </div>
              </dd>
            {/if}
            {#if sensor}
              <dt>Konfiguration</dt>
              <dd><pre class="mono">{JSON.stringify(sensor.config, null, 1)}</pre></dd>
              {#if Object.keys(sensor.settings).length}
                <dt>Einstellungen</dt>
                <dd><pre class="mono">{JSON.stringify(sensor.settings, null, 1)}</pre></dd>
              {/if}
            {/if}
          </dl>
        </section>

        <section class="panel">
          <div class="panel-head"><h2>Kanäle &amp; Limits</h2></div>
          <div class="list">
            {#each listedChannels as c (c.id)}
              <div class="li chan">
                <div class="ellipsis">
                  <b>{c.name}</b>{#if c.unit}<span class="faint"> ({c.unit})</span>{/if}
                  <div class="ellipsis" class:faint={!c.limits_enabled} title={limitText(c)}>
                    {c.limits_enabled ? limitText(c) : 'Kein Limit'}
                  </div>
                </div>
                {#if can('write')}
                  <button class="small" onclick={() => openLimits(c)}>Limits{c.limits_enabled ? ' ✓' : ''}</button>
                {/if}
              </div>
            {:else}
              <div class="empty">Kanäle entstehen mit dem ersten Messwert</div>
            {/each}
          </div>
        </section>

        <section class="panel">
          <div class="panel-head"><h2>Statuswechsel (30 d)</h2></div>
          <div class="list">
            {#each history as h}
              <div class="li">
                <StatusDot s={statusCode(h.new_status)} size={8} />
                <div class="ellipsis">
                  <b style:color={statusVar(statusCode(h.new_status))}>{STATUS_LABEL[statusCode(h.new_status)]}</b>
                  <span class="muted">{dateTime(h.time)}</span>
                  <div class="faint ellipsis" title={h.message ?? ''}>{h.message ?? ''}</div>
                </div>
              </div>
            {:else}
              <div class="empty">Keine Wechsel</div>
            {/each}
          </div>
        </section>

        <section class="panel">
          <div class="panel-head"><h2>Letzte Ergebnisse</h2></div>
          <div class="list">
            {#each results as r}
              <div class="li">
                <StatusDot s={statusCode(r.status)} size={8} />
                <span class="muted num nowrap">{dateTime(r.time)}</span>
                <span class="num nowrap">{r.duration_ms ?? '–'} ms</span>
                <span class="ellipsis faint" title={r.message ?? ''}>{r.message ?? ''}</span>
              </div>
            {:else}
              <div class="empty">Keine Ergebnisse</div>
            {/each}
          </div>
        </section>
      </aside>
    </div>
  </div>

  {#if pausing}<PauseDialog kind="sensor" ids={[id]} onclose={() => { pausing = false; loadMeta(id); }} />{/if}
  {#if editing}<ObjectEditor kind="sensor" {id} onclose={() => { editing = false; loadMeta(id); }} />{/if}
  {#if deleting}
    {@const devId = M().dId[M().sDev[si]]}
    <DeleteDialog kind="sensor" ids={[id]} onclose={() => (deleting = false)} ondone={() => go('device/' + devId)} />
  {/if}
  {#if editCh}
    <Modal title="Limits: {editCh.name}" onclose={() => (editCh = null)}>
      <div class="limits">
        <label class="check"><input type="checkbox" bind:checked={lim.enabled} /> Limits aktiv</label>
        <label>Oberes Fehlerlimit <input bind:value={lim.max_error} inputmode="decimal" /></label>
        <label>Oberes Warnlimit <input bind:value={lim.max_warning} inputmode="decimal" /></label>
        <label>Unteres Warnlimit <input bind:value={lim.min_warning} inputmode="decimal" /></label>
        <label>Unteres Fehlerlimit <input bind:value={lim.min_error} inputmode="decimal" /></label>
        <label class="wide">Meldung (optional) <input bind:value={lim.message} /></label>
        <p class="faint wide">Einheit: {editCh.unit ?? '–'}. Leere Felder = kein Limit.</p>
      </div>
      {#snippet footer()}
        <button onclick={() => (editCh = null)}>Abbrechen</button>
        <button class="primary" onclick={saveLimits}>Speichern</button>
      {/snippet}
    </Modal>
  {/if}
{/if}

<style>
  .view {
    display: flex;
    flex-direction: column;
    height: 100%;
    overflow-y: auto;
    padding: 12px 24px 24px;
    gap: 12px;
  }
  .head {
    display: flex;
    flex-direction: column;
    gap: 8px;
  }
  .title {
    display: flex;
    align-items: center;
    gap: 10px;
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
  .msg {
    display: flex;
    align-items: baseline;
    gap: 14px;
    padding: 8px 12px;
    background: var(--panel);
    border: 1px solid var(--border);
    border-left: 4px solid;
    border-radius: var(--radius);
  }
  .msg .ellipsis {
    flex: 1;
    min-width: 0;
  }
  .big {
    font-size: 20px;
    font-weight: 650;
    white-space: nowrap;
  }
  .nowrap {
    white-space: nowrap;
  }
  .grid {
    display: grid;
    grid-template-columns: minmax(0, 1fr) 360px;
    gap: 14px;
    align-items: start;
  }
  @media (max-width: 1100px) {
    .grid {
      grid-template-columns: 1fr;
    }
  }
  .main,
  .side {
    display: flex;
    flex-direction: column;
    gap: 12px;
    min-width: 0;
  }
  .toolbar {
    display: flex;
    align-items: center;
    gap: 10px;
    flex-wrap: wrap;
  }
  .chartbox .panel-body {
    padding: 8px 8px 4px;
  }
  /* Der Statusbalken hat keine Achsenbeschriftung: bündig mit dem Titel wie die übrigen Panels */
  .statusbox .panel-body {
    padding: 8px 18px 4px;
  }
  .list {
    max-height: 300px;
    overflow-y: auto;
    padding: 4px 0;
  }
  .li {
    display: flex;
    align-items: baseline;
    gap: 8px;
    /* gleicher seitlicher Abstand wie .panel-head/.panel-body, damit die Zeilen bündig mit dem Titel sind */
    padding: 4px 18px;
    font-size: 12px;
    min-width: 0;
  }
  .li.chan {
    align-items: center;
    justify-content: space-between;
  }
  .li.chan button {
    flex: none;
  }
  pre {
    margin: 0;
    white-space: pre-wrap;
    font-size: 11px;
  }
  .hb code {
    font-size: 11px;
    word-break: break-all;
  }
  .hb button {
    display: inline-flex;
    vertical-align: middle;
    margin-left: 4px;
  }
  .hb .faint {
    margin-top: 4px;
    font-size: 11px;
  }
  .limits {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: 10px;
  }
  .limits label {
    display: grid;
    gap: 3px;
    color: var(--muted);
  }
  .limits .check {
    display: flex;
    align-items: center;
    gap: 6px;
    grid-column: 1 / -1;
    color: var(--text);
  }
  .wide {
    grid-column: 1 / -1;
    margin: 0;
  }
</style>
