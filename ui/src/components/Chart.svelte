<script lang="ts">
  // Zeitreihe eines Kanals mit uPlot: Mittelwert als Linie, Min/Max als Band, Limits gestrichelt.
  import uPlot from 'uplot';
  import { untrack } from 'svelte';
  import 'uplot/dist/uPlot.min.css';
  import { dateTime, fmtValue } from '../lib/format';

  export interface Limits {
    max_error?: number | null;
    max_warning?: number | null;
    min_warning?: number | null;
    min_error?: number | null;
  }

  let {
    times,
    avg,
    min = null,
    max = null,
    unit = null,
    limits = null,
    height = 180,
    xmin = null,
    xmax = null,
    stepped = false,
    onzoom,
  }: {
    times: number[];
    avg: (number | null)[];
    min?: (number | null)[] | null;
    max?: (number | null)[] | null;
    unit?: string | null;
    limits?: Limits | null;
    height?: number;
    /** fester Zeitraum der x-Achse (Unix-Sekunden) */
    xmin?: number | null;
    xmax?: number | null;
    /** Treppenlinie (für diskrete Werte wie HTTP-Statuscodes) */
    stepped?: boolean;
    onzoom?: (from: number, to: number) => void;
  } = $props();

  let el: HTMLDivElement;
  let width = $state(600);
  let plot: uPlot | null = null;

  // Zeitachse im 24-h-Format (de-CH); Datum nur bei Tageswechsel bzw. längeren Zeiträumen
  const fTime = new Intl.DateTimeFormat('de-CH', { hour: '2-digit', minute: '2-digit' });
  const fDay = new Intl.DateTimeFormat('de-CH', { day: '2-digit', month: '2-digit' });
  const fMonth = new Intl.DateTimeFormat('de-CH', { month: 'short', year: '2-digit' });
  function xValues(u: uPlot, splits: number[]): string[] {
    const min = u.scales.x.min ?? 0,
      max = u.scales.x.max ?? 0;
    const span = max - min;
    let lastDay = '';
    return splits.map((t) => {
      const d = new Date(t * 1000);
      if (span > 120 * 86400) return fMonth.format(d);
      if (span > 3 * 86400) return fDay.format(d);
      const day = fDay.format(d);
      const s = day !== lastDay && lastDay !== '' ? `${fTime.format(d)}\n${day}` : fTime.format(d);
      lastDay = day;
      return s;
    });
  }

  function cssVar(n: string) {
    return getComputedStyle(el).getPropertyValue(n).trim();
  }

  // Alles, was die Optionen des Plots bestimmt. Bleibt das gleich (der Normalfall beim Nachladen),
  // werden nur die Daten ersetzt, statt den Plot zu zerstören und neu aufzubauen.
  const structure = $derived(
    JSON.stringify([
      !!(min && max),
      unit,
      stepped,
      height,
      times.length < 120,
      xmin != null && xmax != null,
      limits?.max_error ?? null,
      limits?.min_error ?? null,
      limits?.max_warning ?? null,
      limits?.min_warning ?? null,
    ]),
  );
  const inputs = () => [times, avg, min, max, xmin, xmax];
  /** Daten und Zeitraum, mit denen der Plot zuletzt gezeichnet wurde */
  let drawn: unknown[] = [];
  const aligned = (): uPlot.AlignedData => (min && max ? [times, avg, min, max] : [times, avg]);

  function build() {
    plot?.destroy();
    plot = null;
    if (!el) return;
    const accent = cssVar('--accent') || '#2563eb';
    const muted = cssVar('--muted');
    const grid = cssVar('--border');
    const hasBand = !!(min && max);

    const limitLines: [number, string][] = [];
    if (limits) {
      const err = cssVar('--st-down'),
        warn = cssVar('--st-warning');
      if (limits.max_error != null) limitLines.push([limits.max_error, err]);
      if (limits.min_error != null) limitLines.push([limits.min_error, err]);
      if (limits.max_warning != null) limitLines.push([limits.max_warning, warn]);
      if (limits.min_warning != null) limitLines.push([limits.min_warning, warn]);
    }

    const series: uPlot.Series[] = [
      { label: 'Zeit', value: (_u, v) => (v == null ? '–' : dateTime(v)) },
      {
        label: 'Wert',
        stroke: accent,
        width: 1.5,
        value: (_u, v) => fmtValue(v, unit),
        spanGaps: false,
        points: { show: times.length < 120, size: 4, fill: accent },
        ...(stepped ? { paths: uPlot.paths.stepped!({ align: 1 }) } : {}),
      },
    ];
    if (hasBand) {
      series.push(
        { label: 'Min', stroke: 'transparent', value: (_u, v) => fmtValue(v, unit) },
        { label: 'Max', stroke: 'transparent', value: (_u, v) => fmtValue(v, unit) },
      );
    }

    const opts: uPlot.Options = {
      width: untrack(() => width),
      height,
      series,
      bands: hasBand ? [{ series: [3, 2], fill: accent + '26' }] : [],
      cursor: { drag: { x: true, y: false } },
      legend: { show: true, live: true },
      scales: {
        // Funktion statt fester Werte: gilt so auch für später gesetzte Daten (neuer Zeitraum)
        x: xmin != null && xmax != null ? { time: true, range: () => [xmin ?? null, xmax ?? null] } : { time: true },
      },
      axes: [
        { stroke: muted, grid: { stroke: grid, width: 1 }, ticks: { stroke: grid }, values: xValues },
        {
          stroke: muted,
          grid: { stroke: grid, width: 1 },
          ticks: { stroke: grid },
          size: 70,
          values: (_u, vals) => vals.map((v) => fmtValue(v, unit)),
        },
      ],
      hooks: {
        draw: [
          (u) => {
            const ctx = u.ctx;
            ctx.save();
            ctx.setLineDash([5, 4]);
            ctx.lineWidth = 1;
            for (const [v, col] of limitLines) {
              const y = u.valToPos(v, 'y', true);
              if (y < u.bbox.top || y > u.bbox.top + u.bbox.height) continue;
              ctx.strokeStyle = col;
              ctx.beginPath();
              ctx.moveTo(u.bbox.left, y);
              ctx.lineTo(u.bbox.left + u.bbox.width, y);
              ctx.stroke();
            }
            ctx.restore();
          },
        ],
        setSelect: [
          (u) => {
            if (u.select.width > 5 && onzoom) {
              const a = u.posToVal(u.select.left, 'x');
              const b = u.posToVal(u.select.left + u.select.width, 'x');
              u.setSelect({ left: 0, top: 0, width: 0, height: 0 }, false);
              onzoom(a, b);
            }
          },
        ],
      },
    };
    drawn = inputs();
    plot = new uPlot(opts, aligned(), el);
  }

  $effect(() => {
    structure;
    untrack(build);
    return () => {
      plot?.destroy();
      plot = null;
    };
  });

  // Neue Daten oder neuer Zeitraum bei gleichem Aufbau (läuft nach dem Effekt oben: nach einem Neuaufbau ist nichts zu tun)
  $effect(() => {
    const now = inputs();
    if (!plot || now.every((v, i) => v === drawn[i])) return;
    drawn = now;
    plot.setData(aligned());
  });

  $effect(() => {
    if (plot && width > 0) plot.setSize({ width, height });
  });
</script>

<div class="chart" bind:this={el} bind:clientWidth={width}></div>

<style>
  .chart {
    width: 100%;
    min-height: 40px;
  }
  .chart :global(.u-legend) {
    font-size: 12px;
    color: var(--muted);
    text-align: left;
    margin-top: 4px;
  }
  .chart :global(.u-legend .u-marker) {
    width: 10px;
    height: 10px;
  }
  .chart :global(.u-select) {
    background: var(--accent-soft);
    opacity: 0.6;
  }
</style>
