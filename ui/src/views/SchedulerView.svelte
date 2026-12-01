<script lang="ts">
  import Icon from '../components/Icon.svelte';
  // Live-Übersicht des Schedulers: was läuft, was wartet auf einen Slot, was ist überfällig, was kommt als Nächstes.
  import { onDestroy } from 'svelte';
  import { api } from '../lib/api';
  import { link } from '../lib/router.svelte';
  import { M } from '../lib/store.svelte';
  import { num } from '../lib/format';
  import { typeLabel } from '../lib/catalog.svelte';
  import StatusDot from '../components/StatusDot.svelte';

  interface Item {
    id: number;
    name: string | null;
    device_id: number | null;
    device: string | null;
    type: string | null;
    interval: number | null;
    timeout: number | null;
    since: string;
    elapsed_ms: number;
    next_due: string | null;
    last_duration_ms: number | null;
  }
  interface Overview {
    now: string;
    summary: {
      sensors: number;
      running: number;
      queued: number;
      waiting: number;
      overdue: number;
      due_next_minute: number;
      max_concurrent: number;
      slots_free: number;
      checks_last_minute: number;
      expected_per_minute: number;
      avg_duration_ms: number | null;
      p95_duration_ms: number | null;
    };
    running: Item[];
    queued: Item[];
    overdue: Item[];
    upcoming: Item[];
  }

  let data = $state<Overview | null>(null);
  let error = $state('');
  let paused = $state(false);
  let fetchedAt = 0;
  let nowMs = $state(Date.now());

  async function load() {
    if (paused) return;
    try {
      data = await api.get<Overview>('/scheduler');
      fetchedAt = Date.now();
      error = '';
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    }
  }
  load();
  const t1 = setInterval(load, 1000);
  // Zähler zwischen den Abfragen flüssig weiterlaufen lassen
  const t2 = setInterval(() => (nowMs = Date.now()), 200);
  onDestroy(() => {
    clearInterval(t1);
    clearInterval(t2);
  });

  const drift = $derived(nowMs - fetchedAt);
  const secs = (ms: number) => (ms < 10_000 ? (ms / 1000).toFixed(1) : Math.round(ms / 1000).toString()) + ' s';
  const ms = (v: number | null | undefined) => (v === null || v === undefined ? '–' : v < 1000 ? `${v} ms` : secs(v));
  const dueIn = (it: Item) => (it.next_due ? Math.max(0, Date.parse(it.next_due) - (Date.parse(data!.now) + drift)) : 0);
  const late = (it: Item) => (it.next_due ? Math.max(0, Date.parse(data!.now) + drift - Date.parse(it.next_due)) : 0);
  const statusOf = (id: number) => {
    const i = M().sIdx.get(id);
    return i === undefined ? 0 : M().sStatus[i];
  };
  // Anteil des Timeouts, der schon verbraucht ist
  const progress = (it: Item) => Math.min(1, (it.elapsed_ms + drift) / (((it.timeout ?? 10) + 5) * 1000));

  const load_pct = $derived(data ? (data.summary.max_concurrent - data.summary.slots_free) / data.summary.max_concurrent : 0);
</script>

{#snippet sensor(it: Item)}
  <StatusDot s={statusOf(it.id)} size={8} />
  <a class="ellipsis" href={link('sensor/' + it.id)}><b>{it.name ?? '#' + it.id}</b></a>
  <a class="ellipsis muted" href={link('device/' + it.device_id)}>{it.device ?? ''}</a>
  <span class="muted ellipsis">{it.type ? typeLabel(it.type) : ''}</span>
{/snippet}

<div class="view">
  <div class="head">
    <h1>Prüfungen</h1>
    <span class="muted">Live aus dem Scheduler, aktualisiert jede Sekunde</span>
    <span style:flex="1"></span>
    <button onclick={() => (paused = !paused)}><Icon name={paused ? 'play' : 'pause'} size={15} />{paused ? 'Anzeigeaktualisierung fortsetzen' : 'Anzeigeaktualisierung anhalten'}</button>
  </div>

  {#if error}<div class="panel empty">Fehler: {error}</div>{/if}

  {#if data}
    {@const s = data.summary}
    <div class="tiles">
      <div class="tile panel" style:--c="var(--accent)">
        <span class="n num">{num(s.running)}</span><span class="l">laufen gerade</span>
      </div>
      <div class="tile panel" style:--c={s.queued ? 'var(--st-warning)' : 'var(--border-strong)'}>
        <span class="n num">{num(s.queued)}</span><span class="l">warten auf freien Slot</span>
      </div>
      <div class="tile panel" style:--c={s.overdue ? 'var(--st-down)' : 'var(--border-strong)'}>
        <span class="n num">{num(s.overdue)}</span><span class="l">überfällig (&gt; 5 s)</span>
      </div>
      <div class="tile panel" style:--c="var(--border-strong)">
        <span class="n num">{num(s.due_next_minute)}</span><span class="l">fällig in 60 s</span>
      </div>
      <div class="tile panel" style:--c="var(--st-up)">
        <span class="n num">{num(s.checks_last_minute)}</span>
        <span class="l">Checks letzte Minute (erwartet {num(s.expected_per_minute)})</span>
      </div>
      <div class="tile panel" style:--c="var(--border-strong)">
        <span class="n num">{ms(s.avg_duration_ms)}</span><span class="l">Ø Dauer · p95 {ms(s.p95_duration_ms)}</span>
      </div>
    </div>

    <div class="panel slots">
      <span>Check-Slots belegt: <b class="num">{num(s.max_concurrent - s.slots_free)}</b> von {num(s.max_concurrent)}</span>
      <span class="bar"><span style:width="{load_pct * 100}%" class:full={load_pct > 0.9}></span></span>
      <span class="faint">MAX_CONCURRENT_CHECKS</span>
    </div>

    <div class="grid">
      <section class="panel">
        <div class="panel-head"><h2>Läuft gerade</h2><span class="muted num">{num(s.running)}</span></div>
        <div class="list">
          {#each data.running as it (it.id)}
            <div class="row">
              {@render sensor(it)}
              <span class="time num">
                <span class="prog"><span style:width="{progress(it) * 100}%" class:slow={progress(it) > 0.5}></span></span>
                {secs(it.elapsed_ms + drift)}
              </span>
            </div>
          {:else}
            <div class="empty">Gerade läuft kein Check</div>
          {/each}
        </div>
      </section>

      <section class="panel">
        <div class="panel-head"><h2>Wartet auf freien Slot</h2><span class="muted num">{num(s.queued)}</span></div>
        <div class="list">
          {#each data.queued as it (it.id)}
            <div class="row">{@render sensor(it)}<span class="time num">{secs(it.elapsed_ms + drift)}</span></div>
          {:else}
            <div class="empty">Keine Warteschlange – genug Slots frei</div>
          {/each}
        </div>
      </section>

      <section class="panel">
        <div class="panel-head"><h2>Überfällig</h2><span class="muted num">{num(s.overdue)}</span></div>
        <div class="list">
          {#each data.overdue as it (it.id)}
            <div class="row">{@render sensor(it)}<span class="time num late">+{secs(late(it))}</span></div>
          {:else}
            <div class="empty">Alles im Takt</div>
          {/each}
        </div>
      </section>

      <section class="panel">
        <div class="panel-head"><h2>Als Nächstes fällig</h2></div>
        <div class="list">
          {#each data.upcoming as it (it.id)}
            <div class="row">
              {@render sensor(it)}
              <span class="time num" title="letzte Dauer {ms(it.last_duration_ms)}">{dueIn(it) < 100 ? 'jetzt' : `in ${secs(dueIn(it))}`}</span>
            </div>
          {:else}
            <div class="empty">–</div>
          {/each}
        </div>
      </section>
    </div>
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
  }
  .tiles {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(150px, 1fr));
    gap: 10px;
  }
  .tile {
    padding: 10px 14px;
    border-left: 4px solid var(--c);
    display: flex;
    flex-direction: column;
  }
  .n {
    font-size: 22px;
    font-weight: 650;
  }
  .l {
    color: var(--muted);
    font-size: 12px;
  }
  .slots {
    display: flex;
    align-items: center;
    gap: 12px;
    padding: 10px 14px;
  }
  .bar {
    flex: 1;
    height: 8px;
    border-radius: 4px;
    background: var(--border);
    overflow: hidden;
  }
  .bar span {
    display: block;
    height: 100%;
    background: var(--accent);
    transition: width 0.3s;
  }
  .bar span.full {
    background: var(--st-down);
  }
  .grid {
    display: grid;
    grid-template-columns: repeat(2, minmax(0, 1fr));
    gap: 14px;
  }
  @media (max-width: 1100px) {
    .grid {
      grid-template-columns: 1fr;
    }
  }
  .list {
    max-height: 340px;
    overflow-y: auto;
  }
  .row {
    display: grid;
    grid-template-columns: 12px minmax(80px, 1fr) minmax(70px, 1fr) 110px 120px;
    gap: 8px;
    align-items: center;
    padding: 5px 12px;
    border-bottom: 1px solid var(--border);
  }
  .time {
    display: flex;
    align-items: center;
    justify-content: flex-end;
    gap: 6px;
    white-space: nowrap;
  }
  .late {
    color: var(--st-down);
    font-weight: 600;
  }
  .prog {
    width: 50px;
    height: 4px;
    background: var(--border);
    border-radius: 2px;
    overflow: hidden;
  }
  .prog span {
    display: block;
    height: 100%;
    background: var(--accent);
  }
  .prog span.slow {
    background: var(--st-warning);
  }
</style>
