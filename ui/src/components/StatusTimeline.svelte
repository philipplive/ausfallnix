<script lang="ts">
  // Status eines Sensors über die Zeit als farbiges Band (aus den Statuswechseln).
  import { STATUS_LABEL, statusCode, statusVar } from '../lib/status';
  import { dateTime, dur } from '../lib/format';

  interface Change {
    time: string;
    old_status: string;
    new_status: string;
    message: string | null;
  }

  let {
    from,
    to,
    changes,
    current,
    created = 0,
  }: {
    /** Zeitraum (Unix-Sekunden) */
    from: number;
    to: number;
    /** Statuswechsel im Zeitraum, beliebige Reihenfolge */
    changes: Change[];
    /** aktueller Status (falls keine Wechsel im Zeitraum) */
    current: number;
    /** Erstellungszeit des Sensors (Unix-Sekunden); davor bleibt das Band leer */
    created?: number;
  } = $props();

  interface Seg {
    s: number;
    a: number;
    b: number;
    msg: string | null;
  }

  const segs = $derived.by((): Seg[] => {
    const cs = changes
      .map((c) => ({ t: Date.parse(c.time) / 1000, old: statusCode(c.old_status), neu: statusCode(c.new_status), msg: c.message }))
      .filter((c) => c.t >= from && c.t <= to)
      .sort((x, y) => x.t - y.t);
    const out: Seg[] = [];
    // Zustand am Anfang: "alt" des ersten Wechsels, sonst der aktuelle Status
    let st = cs.length ? cs[0].old : current;
    let start = Math.max(from, created);
    let msg: string | null = null;
    for (const c of cs) {
      if (c.t > start) out.push({ s: st, a: start, b: c.t, msg });
      st = c.neu;
      start = c.t;
      msg = c.msg;
    }
    if (to > start) out.push({ s: st, a: start, b: to, msg });
    return out;
  });

  const span = $derived(Math.max(1, to - from));
  let hover = $state<Seg | null>(null);
  let hoverX = $state(0);
  let width = $state(600);

  // Anteil pro Status (für die Legende)
  const share = $derived.by(() => {
    const m = new Map<number, number>();
    for (const g of segs) m.set(g.s, (m.get(g.s) ?? 0) + (g.b - g.a));
    return [...m.entries()].sort((a, b) => b[1] - a[1]);
  });
  // Prozente beziehen sich auf die Zeit, in der es den Sensor gab
  const covered = $derived.by(() => {
    let t = 0;
    for (const g of segs) t += g.b - g.a;
    return Math.max(1, t);
  });
</script>

<div class="tl" bind:clientWidth={width}>
  <div class="band" role="img" aria-label="Statusverlauf" onmouseleave={() => (hover = null)}>
    {#each segs as g, i (i)}
      <!-- svelte-ignore a11y_no_static_element_interactions -->
      <span
        class="seg"
        style:left="{((g.a - from) / span) * 100}%"
        style:width="max(1px, {((g.b - g.a) / span) * 100}%)"
        style:background={statusVar(g.s)}
        onmousemove={(e) => {
          hover = g;
          hoverX = e.offsetX + (e.currentTarget as HTMLElement).offsetLeft;
        }}
      ></span>
    {/each}
  </div>
  <div class="legend">
    <span class="muted">{dateTime(from)}</span>
    <span class="shares">
      {#each share as [s, secs] (s)}
        <span><span class="dot" style:background={statusVar(s)}></span> {STATUS_LABEL[s]} {((secs / covered) * 100).toFixed(secs / covered > 0.999 ? 0 : 2)} %</span>
      {/each}
    </span>
    <span class="muted">{dateTime(to)}</span>
  </div>
  {#if hover}
    <div class="tip panel" style:left="{Math.min(Math.max(0, hoverX - 120), width - 260)}px">
      <b style:color={statusVar(hover.s)}>{STATUS_LABEL[hover.s]}</b> · {dur(hover.b - hover.a)}
      <div class="muted">{dateTime(hover.a)} – {dateTime(hover.b)}</div>
      {#if hover.msg}<div class="faint">{hover.msg}</div>{/if}
    </div>
  {/if}
</div>

<style>
  .tl {
    position: relative;
  }
  .band {
    position: relative;
    height: 18px;
    border-radius: 4px;
    overflow: hidden;
    background: var(--border);
  }
  .seg {
    position: absolute;
    top: 0;
    bottom: 0;
    cursor: default;
    /* die globale Klasse .seg (Umschalter) rundet sonst jedes Segment ab */
    border-radius: 0;
  }
  .seg:hover {
    filter: brightness(1.15);
  }
  .legend {
    display: flex;
    justify-content: space-between;
    gap: 12px;
    margin-top: 6px;
    font-size: 12px;
  }
  .shares {
    display: flex;
    gap: 14px;
    flex-wrap: wrap;
    justify-content: center;
  }
  .shares .dot {
    width: 8px;
    height: 8px;
  }
  .tip {
    position: absolute;
    top: 24px;
    z-index: 5;
    width: 260px;
    padding: 6px 8px;
    font-size: 12px;
  }
</style>
