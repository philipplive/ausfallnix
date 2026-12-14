<script lang="ts">
  // Seite «Health»: Zustand des Servers, auf dem Ausfallnix läuft (CPU, Prozess, Datenbank,
  // Schreiben in die Datenbank, Webhooks, Datenbank-Wartung).
  import { onDestroy } from 'svelte';
  import Icon from '../components/Icon.svelte';
  import { api } from '../lib/api';
  import { dateTime, dur, fmtValue, num } from '../lib/format';
  import StatusDot from '../components/StatusDot.svelte';
  import { statusCode } from '../lib/status';

  type Level = 'unknown' | 'up' | 'warning' | 'down';
  interface Job {
    id: number;
    kind: 'compression' | 'retention' | 'refresh';
    table: string;
    interval_seconds: number;
    scheduled: boolean;
    last_success_at: string | null;
    next_start: string | null;
    total_runs: number;
    total_failures: number;
    status: Level;
    message: string;
  }
  interface Maintenance {
    error?: string;
    status: Level;
    jobs: Job[];
    compression: {
      table: string;
      compress_after_seconds: number | null;
      chunks: number;
      compressed: number;
      before_bytes: number | null;
      after_bytes: number | null;
      status: Level;
      message: string;
    }[];
    retention: {
      table: string;
      drop_after_seconds: number | null;
      chunks: number;
      oldest: string | null;
      status: Level;
      message: string;
    }[];
    aggregates: {
      view: string;
      source: string;
      watermark: string | null;
      source_newest: string | null;
      lag_seconds: number | null;
      status: Level;
      message: string;
    }[];
  }

  interface HealthInfo {
    cpu: {
      sampled_at: string | null;
      usage_percent: number | null;
      cores: number;
      process_percent: number | null;
      load_average: [number, number, number] | null;
    };
    process: {
      memory_bytes: number | null;
      open_files: number | null;
      open_files_limit: number | null;
      open_files_needed: number;
      max_concurrent: number;
      status: Level;
      message: string;
    };
    network: {
      sampled_at: string;
      rx_bits_per_sec: number;
      tx_bits_per_sec: number;
      rx_packets_per_sec: number;
      tx_packets_per_sec: number;
      rx_errors: number;
      tx_errors: number;
      interfaces: string[];
    } | null;
    disk: {
      path: string;
      usage?: { total_bytes: number; free_bytes: number; used_bytes: number; free_percent: number };
      status?: Level;
      message?: string;
      error?: string;
    };
    database: { name: string; size_bytes: number };
    writer: {
      buffered: number;
      buffer_max: number;
      queue: number;
      queue_max: number;
      failed_flushes: number;
      dropped_rows: number;
      last_ok: string | null;
      last_fail: string | null;
      status: Level;
      message: string;
    };
    webhooks: Webhooks;
    maintenance: Maintenance;
  }
  interface Webhooks {
    error?: string;
    status: Level;
    details: boolean;
    targets_total: number;
    targets_failing: number;
    sent_24h: number;
    failed_24h: number;
    outbox: { pending: number; overdue: number; retrying: number; oldest_due: string | null; last_error?: string | null; status: Level; message: string };
    targets?: {
      id: number;
      name: string;
      enabled: boolean;
      sent_24h: number;
      failed_24h: number;
      last_success: string | null;
      last_failure: string | null;
      status: Level;
      message: string;
    }[];
  }

  let data = $state<HealthInfo | null>(null);
  let error = $state('');

  async function load() {
    try {
      data = await api.get<HealthInfo>('/health');
      error = '';
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    }
  }
  load();
  // Im Hintergrund-Tab nicht abfragen; beim Zurückkehren sofort aktualisieren
  const loadIfVisible = () => {
    if (document.visibilityState === 'visible') load();
  };
  const timer = setInterval(loadIfVisible, 2000);
  document.addEventListener('visibilitychange', loadIfVisible);
  onDestroy(() => {
    clearInterval(timer);
    document.removeEventListener('visibilitychange', loadIfVisible);
  });

  const pct = (v: number | null | undefined) => (v === null || v === undefined ? '–' : `${v.toFixed(v < 10 ? 1 : 0)} %`);
  const LEVEL_LABEL: Record<Level, string> = { up: 'OK', warning: 'Warnung', down: 'Fehler', unknown: 'Unbekannt' };
  const KIND_LABEL = { compression: 'Kompression', retention: 'Löschfrist', refresh: 'Aggregat aktualisieren' } as const;
  // Zeitpunkt relativ zu jetzt: "vor 3 h" bzw. "in 20 min"
  const rel = (iso: string | null) => {
    if (!iso) return '–';
    const s = (Date.parse(iso) - Date.now()) / 1000;
    return s >= 0 ? `in ${dur(s)}` : `vor ${dur(-s)}`;
  };
  const span = (s: number | null) => (s === null ? '–' : dur(s));
  const saved = (b: number | null, a: number | null) => (b && a !== null ? Math.round((1 - a / b) * 100) : null);

  const lvlVar = (l: Level) => `var(--st-${l})`;

  // Farbe nach Auslastung: ab 70 % Warnung, ab 90 % kritisch
  const level = (v: number | null | undefined) =>
    v === null || v === undefined ? 'var(--border-strong)' : v >= 90 ? 'var(--st-down)' : v >= 70 ? 'var(--st-warning)' : 'var(--st-up)';
</script>

{#snippet badge(l: Level)}
  <span class="lvl" style:--c={lvlVar(l)}><StatusDot s={statusCode(l)} />{LEVEL_LABEL[l]}</span>
{/snippet}

<div class="view">
  <div class="head">
    <h1>Health</h1>
    <span class="muted">Zustand des Servers, auf dem Ausfallnix läuft · aktualisiert alle 2 Sekunden, Datenbank und Webhooks alle 30 Sekunden</span>
  </div>

  {#if error}<div class="panel empty">Fehler: {error}</div>{/if}

  {#if data}
    {@const c = data.cpu}
    {@const p = data.process}
    {@const w = data.writer}
    {@const n = data.network}
    {@const d = data.disk}
    <div class="grid">
      <section class="panel">
        <div class="panel-head"><h2><Icon name="cpu" size={16} />CPU</h2></div>
        <div class="panel-body stack">
          {#if c.usage_percent === null}
            <div class="empty">Erste Messung läuft …</div>
          {:else}
            <div class="big num" style:color={level(c.usage_percent)}>{pct(c.usage_percent)}</div>
            <span class="bar"><span style:width="{c.usage_percent}%" style:background={level(c.usage_percent)}></span></span>
            <dl>
              <dt>Kerne</dt><dd class="num">{num(c.cores)}</dd>
              <dt>Davon Ausfallnix</dt><dd class="num">{pct(c.process_percent)}</dd>
              {#if c.load_average}
                <dt>Load (1 / 5 / 15 min)</dt>
                <dd class="num">{c.load_average.map((l) => l.toFixed(2)).join(' / ')}</dd>
              {/if}
            </dl>
          {/if}
        </div>
      </section>

      <section class="panel">
        <div class="panel-head"><h2><Icon name="server" size={16} />Ausfallnix-Prozess</h2>{@render badge(p.status)}</div>
        <div class="panel-body stack">
          <div class="big num">{p.memory_bytes === null ? '–' : fmtValue(p.memory_bytes, 'bytes')}</div>
          <span class="faint small">Speicherverbrauch (RSS)</span>
          <dl>
            <dt>Offene Dateien / Sockets</dt>
            <dd class="num">
              {#if p.open_files !== null && p.open_files_limit !== null}
                {num(p.open_files)} von {num(p.open_files_limit)}
              {:else}–{/if}
            </dd>
            <dt>Bedarf bei {num(p.max_concurrent)} parallelen Prüfungen</dt><dd class="num">bis ca. {num(p.open_files_needed)}</dd>
          </dl>
          {#if p.status !== 'up'}<span class:bad={p.status === 'down'} class:muted={p.status === 'unknown'}>{p.message}</span>{/if}
        </div>
      </section>

      <section class="panel">
        <div class="panel-head"><h2><Icon name="network" size={16} />Netzwerk</h2></div>
        <div class="panel-body stack">
          {#if !n}
            <div class="empty">Keine Messung vorhanden</div>
          {:else}
            <div class="rates">
              <span class="faint">Empfangen</span><span class="big num">{fmtValue(n.rx_bits_per_sec, 'bit/s')}</span>
              <span class="faint">Gesendet</span><span class="big num">{fmtValue(n.tx_bits_per_sec, 'bit/s')}</span>
            </div>
            <dl>
              <dt>Pakete/s empfangen / gesendet</dt>
              <dd class="num">{num(Math.round(n.rx_packets_per_sec))} / {num(Math.round(n.tx_packets_per_sec))}</dd>
              <dt>Fehler empfangen / gesendet</dt>
              <dd class="num" class:bad={n.rx_errors + n.tx_errors > 0}>{num(n.rx_errors)} / {num(n.tx_errors)}</dd>
              <dt>Interfaces</dt><dd class="mono">{n.interfaces.join(', ') || '–'}</dd>
            </dl>
            <span class="faint small">
              Alle Interfaces mit Verkehr ausser Loopback. Im Docker-Container ist es der Verkehr des Containers: Prüfungen, Webhooks, GUI/API und die
              Verbindung zur Datenbank.
            </span>
          {/if}
        </div>
      </section>

      <section class="panel">
        <div class="panel-head"><h2><Icon name="disk" size={16} />Festplatte</h2>{#if d.usage && d.status}{@render badge(d.status)}{/if}</div>
        <div class="panel-body stack">
          {#if !d.usage || !d.status}
            <div class="empty">{d.error ?? 'Keine Messung vorhanden'}</div>
          {:else}
            {@const u = d.usage}
            <div class="big num" style:color={lvlVar(d.status)}>{pct(u.free_percent)} frei</div>
            <span class="bar"><span style:width="{100 - u.free_percent}%" style:background={lvlVar(d.status)}></span></span>
            <dl>
              <dt>Frei</dt><dd class="num">{fmtValue(u.free_bytes, 'bytes')} von {fmtValue(u.total_bytes, 'bytes')}</dd>
              <dt>Belegt</dt><dd class="num">{fmtValue(u.used_bytes, 'bytes')}</dd>
              <dt>Dateisystem von</dt><dd class="mono">{d.path}</dd>
            </dl>
            {#if d.status !== 'up'}<span class:bad={d.status === 'down'}>{d.message}</span>{/if}
            <span class="faint small">
              Dateisystem des Ausfallnix-Prozesses, im Docker-Container das des Containers. Bei docker-compose auf einem Rechner liegt die Datenbank
              auf derselben Platte.
            </span>
          {/if}
        </div>
      </section>

      <section class="panel">
        <div class="panel-head"><h2><Icon name="database" size={16} />Schreiben in die Datenbank</h2>{@render badge(w.status)}</div>
        <div class="panel-body stack">
          <dl>
            <dt>Im Puffer</dt><dd class="num">{num(w.buffered)} von max. {num(w.buffer_max)}</dd>
            <dt>In der Warteschlange</dt><dd class="num">{num(w.queue)} von {num(w.queue_max)}</dd>
            <dt>Letzter Schreibvorgang</dt>
            <dd title={w.last_ok ? dateTime(w.last_ok) : undefined}>{rel(w.last_ok)}</dd>
            <dt>Fehlgeschlagene Versuche seit Start</dt><dd class="num">{num(w.failed_flushes)}</dd>
            {#if w.last_fail}
              <dt>Letzter Fehler</dt><dd title={dateTime(w.last_fail)}>{rel(w.last_fail)}</dd>
            {/if}
            <dt>Verworfene Zeilen seit Start</dt><dd class="num" class:bad={w.dropped_rows > 0}>{num(w.dropped_rows)}</dd>
          </dl>
          {#if w.status !== 'up'}<span class:bad={w.status === 'down'}>{w.message}</span>{/if}
        </div>
      </section>
    </div>

    {@const wh = data.webhooks}
    <section class="panel">
      <div class="panel-head">
        <h2><Icon name="bell" size={16} />Webhooks</h2>
        {#if !wh.error}{@render badge(wh.status)}{/if}
      </div>
      {#if wh.error}
        <div class="empty">{wh.error}</div>
      {:else if wh.targets_total === 0}
        <div class="empty">Keine Webhooks eingerichtet</div>
      {:else}
        <div class="panel-body stack">
          <span>
            <b class="num">{num(wh.sent_24h)}</b> Meldungen in den letzten 24 h, davon
            <b class="num" class:bad={wh.failed_24h > 0}>{num(wh.failed_24h)}</b> fehlgeschlagen ·
            <b class="num">{num(wh.outbox.pending)}</b> ausstehend
            {#if wh.outbox.status !== 'up'}· <span class:bad={wh.outbox.status === 'down'}>{wh.outbox.message}</span>{/if}
          </span>
          {#if wh.outbox.last_error && wh.outbox.status !== 'up'}<span class="faint small">Letzter Fehler: {wh.outbox.last_error}</span>{/if}
          {#if wh.details && wh.targets}
            <div class="tbl hooks">
              <span class="th"></span><span class="th">Webhook</span><span class="th num">Versendet / fehlgeschlagen (24 h)</span>
              <span class="th">Letzter Erfolg</span><span class="th">Letzter Fehler</span><span class="th">Ergebnis</span>
              {#each wh.targets as t (t.id)}
                <StatusDot s={statusCode(t.status)} />
                <span>{t.name}</span>
                <span class="num">{num(t.sent_24h)} / {num(t.failed_24h)}</span>
                <span title={t.last_success ? dateTime(t.last_success) : undefined}>{rel(t.last_success)}</span>
                <span title={t.last_failure ? dateTime(t.last_failure) : undefined}>{rel(t.last_failure)}</span>
                <span class:bad={t.status === 'down'}>{t.message}</span>
              {/each}
            </div>
          {:else}
            <p class="faint note">
              {wh.targets_failing ? `${wh.targets_failing} von ${wh.targets_total} Webhooks melden Fehler. ` : ''}Einzelheiten pro Webhook nur mit einem Admin-Key.
            </p>
          {/if}
        </div>
      {/if}
    </section>
    {@const m = data.maintenance}
    <section class="panel">
      <div class="panel-head">
        <h2><Icon name="database" size={16} />Datenbank</h2>
        {#if !m.error}{@render badge(m.status)}{/if}
      </div>
      <div class="panel-body stack">
        <div class="dbsum">
          <span class="big num">{fmtValue(data.database.size_bytes, 'bytes')}</span>
          <span class="muted">Grösse der Datenbank <span class="mono">{data.database.name}</span></span>
        </div>
        {#if m.error}
          <span class="bad">{m.error}</span>
        {:else}
          <h3>Wartung durch TimescaleDB: Hintergrundjobs</h3>
          <div class="tbl jobs">
            <span class="th"></span><span class="th">Job</span><span class="th">Tabelle</span><span class="th">Intervall</span>
            <span class="th">Letzter Erfolg</span><span class="th">Nächster Lauf</span><span class="th num">Fehler / Läufe</span><span class="th">Ergebnis</span>
            {#each m.jobs as j (j.id)}
              <StatusDot s={statusCode(j.status)} />
              <span>{KIND_LABEL[j.kind]}</span>
              <span class="mono">{j.table}</span>
              <span>{dur(j.interval_seconds)}</span>
              <span title={j.last_success_at ? dateTime(j.last_success_at) : undefined}>{rel(j.last_success_at)}</span>
              <span title={j.next_start ? dateTime(j.next_start) : undefined}>{j.scheduled ? rel(j.next_start) : 'deaktiviert'}</span>
              <span class="num">{num(j.total_failures)} / {num(j.total_runs)}</span>
              <span class:bad={j.status === 'down'}>{j.message}</span>
            {/each}
          </div>

          <h3>Kompression</h3>
          <div class="tbl eff">
            <span class="th"></span><span class="th">Tabelle</span><span class="th">Komprimiert nach</span><span class="th">Chunks komprimiert</span>
            <span class="th">Grösse vorher → nachher</span><span class="th">Ergebnis</span>
            {#each m.compression as c (c.table)}
              <StatusDot s={statusCode(c.status)} />
              <span class="mono">{c.table}</span>
              <span>{span(c.compress_after_seconds)}</span>
              <span class="num">{num(c.compressed)} von {num(c.chunks)}</span>
              <span class="num">
                {#if c.before_bytes && c.after_bytes !== null}
                  {fmtValue(c.before_bytes, 'bytes')} → {fmtValue(c.after_bytes, 'bytes')} (−{saved(c.before_bytes, c.after_bytes)} %)
                {:else}–{/if}
              </span>
              <span class:bad={c.status === 'down'}>{c.message}</span>
            {/each}
          </div>

          <h3>Löschfristen</h3>
          <div class="tbl eff">
            <span class="th"></span><span class="th">Tabelle</span><span class="th">Gelöscht nach</span><span class="th">Chunks</span>
            <span class="th">Ältester Chunk ab</span><span class="th">Ergebnis</span>
            {#each m.retention as r (r.table)}
              <StatusDot s={statusCode(r.status)} />
              <span class="mono">{r.table}</span>
              <span>{span(r.drop_after_seconds)}</span>
              <span class="num">{num(r.chunks)}</span>
              <span title={r.oldest ? dateTime(r.oldest) : undefined}>{rel(r.oldest)}</span>
              <span class:bad={r.status === 'down'}>{r.message}</span>
            {/each}
          </div>

          <h3>Aggregate</h3>
          <div class="tbl eff">
            <span class="th"></span><span class="th">Aggregat</span><span class="th">Aggregiert bis</span><span class="th">Neuester Messwert</span>
            <span class="th">Rückstand</span><span class="th">Ergebnis</span>
            {#each m.aggregates as a (a.view)}
              <StatusDot s={statusCode(a.status)} />
              <span class="mono">{a.view}</span>
              <span title={a.watermark ? dateTime(a.watermark) : undefined}>{rel(a.watermark)}</span>
              <span title={a.source_newest ? dateTime(a.source_newest) : undefined}>{rel(a.source_newest)} <span class="faint">({a.source})</span></span>
              <span>{span(a.lag_seconds)}</span>
              <span class:bad={a.status === 'down'}>{a.message}</span>
            {/each}
          </div>
          <p class="faint note">
            Der Rückstand der Aggregate wird am neuesten Messwert gemessen, nicht an der aktuellen Zeit: Sind alle Sensoren
            pausiert, kommen keine neuen Messwerte, und die Aggregate sind trotzdem aktuell.
          </p>
        {/if}
      </div>
    </section>

    <p class="faint note">
      Läuft Ausfallnix in Docker, ist die CPU-Auslastung die des ganzen Rechners (unter Docker Desktop die der Linux-VM).
    </p>
  {:else if !error}
    <div class="empty">Lade …</div>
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
  .head {
    display: flex;
    align-items: baseline;
    gap: 12px;
    flex-wrap: wrap;
  }
  .grid {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(280px, 1fr));
    gap: 12px;
  }
  h2 {
    display: flex;
    align-items: center;
    gap: 8px;
  }
  /* Standardabstände von .panel-body (bündig mit dem Titel), Inhalt untereinander */
  .stack {
    display: flex;
    flex-direction: column;
    gap: 12px;
  }
  .dbsum {
    display: flex;
    align-items: baseline;
    gap: 12px;
    flex-wrap: wrap;
  }
  .rates {
    display: grid;
    grid-template-columns: auto 1fr;
    align-items: baseline;
    gap: 10px 16px;
  }
  .rates .big {
    font-size: 24px;
  }
  .big {
    font-size: 32px;
    font-weight: 650;
    line-height: 1;
  }
  .bar {
    height: 8px;
    border-radius: 4px;
    background: var(--border);
    overflow: hidden;
  }
  .bar span {
    display: block;
    height: 100%;
    transition: width 0.3s;
  }
  dl {
    display: grid;
    grid-template-columns: auto 1fr;
    gap: 6px 16px;
    margin: 0;
  }
  dt {
    color: var(--muted);
  }
  dd {
    margin: 0;
    text-align: right;
  }
  .note {
    margin: 0;
    font-size: 12px;
  }
  .lvl {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    font-weight: 700;
    color: var(--c);
  }
  h3 {
    margin: 8px 0 -4px;
    font-size: 13px;
    color: var(--muted);
  }
  .tbl {
    display: grid;
    align-items: center;
    gap: 6px 14px;
    overflow-x: auto;
  }
  .tbl.jobs {
    grid-template-columns: 12px minmax(140px, auto) minmax(120px, auto) auto auto auto auto minmax(160px, 1fr);
  }
  .tbl.hooks {
    grid-template-columns: 12px minmax(140px, auto) auto auto auto minmax(160px, 1fr);
  }
  .small {
    font-size: 12px;
  }
  .tbl.eff {
    grid-template-columns: 12px minmax(140px, auto) auto auto auto minmax(160px, 1fr);
  }
  .th {
    font-size: 12px;
    color: var(--faint);
    border-bottom: 1px solid var(--border);
    padding-bottom: 4px;
  }
  .bad {
    color: var(--st-down);
    font-weight: 600;
  }
</style>
