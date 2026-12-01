<script lang="ts">
  // Kachelkarte: ein Feld pro Sensor auf Canvas, in Baumreihenfolge. Skaliert auf 100k+ Sensoren.
  import { live, model, M, onDelta } from '../lib/store.svelte';
  import { go } from '../lib/router.svelte';
  import { NUM_STATUS, STATUS_LABEL, STATUS_NAMES } from '../lib/status';
  import { fmtValue } from '../lib/format';

  /** optional: nur diese Sensor-Indizes (sonst alle) */
  let { indices = null, maxTile = 16 }: { indices?: Int32Array | number[] | null; maxTile?: number } = $props();

  let wrap: HTMLDivElement;
  let canvas: HTMLCanvasElement;
  let width = $state(600);
  let dpr = $state(window.devicePixelRatio || 1);
  let tip = $state<{ x: number; y: number; i: number } | null>(null);

  const list = $derived.by(() => {
    live.topoRev;
    return indices ?? model.order;
  });
  const n = $derived(list.length);

  // Raster in Gerätepixeln: Kacheln liegen so auf ganzen Pixeln (auch bei 125 %/150 % Skalierung) und
  // lassen sich einzeln übermalen, ohne dass an den Rändern Reste der alten Farbe bleiben.
  // Kachelgrösse so wählen, dass alles in ca. 240 px Höhe passt (min. 3 px)
  const layout = $derived.by(() => {
    const W = Math.floor(Math.max(100, width) * dpr);
    let size = maxTile;
    let px = 1;
    let cols = 1;
    for (; ; size--) {
      px = Math.max(1, Math.round(size * dpr));
      cols = Math.max(1, Math.floor(W / px));
      if (size <= 3 || (Math.ceil(n / cols) * px) / dpr <= 240) break;
    }
    const rows = Math.ceil(n / cols);
    const gap = size >= 6 ? Math.max(1, Math.round(dpr)) : 0;
    return { px, cols, gap, W, H: Math.max(px, rows * px) };
  });

  // Stand des letzten vollständigen Zeichnens; damit werden bei Live-Updates einzelne Kacheln übermalt
  let ctx: CanvasRenderingContext2D | null = null;
  let colors: string[] = [];
  let grid = { px: 1, cols: 1, gap: 0 };
  /** Position jedes Sensors in der Karte (-1: nicht enthalten) */
  let pos = new Int32Array(0);

  function draw() {
    const c = canvas;
    if (!c) return;
    const { px, cols, gap, W, H } = layout;
    // Grösse nur bei Bedarf setzen: jede Zuweisung legt den Puffer neu an
    if (c.width !== W) c.width = W;
    if (c.height !== H) c.height = H;
    ctx = c.getContext('2d')!;
    ctx.clearRect(0, 0, W, H);
    const css = getComputedStyle(c);
    colors = STATUS_NAMES.map((s) => css.getPropertyValue('--st-' + s).trim());
    grid = { px, cols, gap };
    const st = model.sStatus;
    pos = new Int32Array(st.length).fill(-1);
    for (let k = 0; k < list.length; k++) pos[list[k]] = k;
    // Nach Farbe gebündelt zeichnen (weniger Zustandswechsel)
    for (let s = 0; s < NUM_STATUS; s++) {
      ctx.fillStyle = colors[s];
      for (let k = 0; k < list.length; k++) {
        if (st[list[k]] !== s) continue;
        ctx.fillRect((k % cols) * px, Math.floor(k / cols) * px, px - gap, px - gap);
      }
    }
  }

  /** Live-Update: nur die Kacheln der geänderten Sensoren neu zeichnen */
  function drawChanged(changed: number[]) {
    if (!ctx) return;
    const now = window.devicePixelRatio || 1;
    if (now !== dpr) {
      // Wechsel der Pixeldichte, den die Media Query unten nicht gemeldet hat: Raster neu berechnen (zeichnet alles neu)
      dpr = now;
      return;
    }
    const { px, cols, gap } = grid;
    const st = model.sStatus;
    for (const i of changed) {
      const k = i < pos.length ? pos[i] : -1;
      if (k < 0) continue;
      const x = (k % cols) * px;
      const y = Math.floor(k / cols) * px;
      ctx.clearRect(x, y, px - gap, px - gap);
      ctx.fillStyle = colors[st[i]];
      ctx.fillRect(x, y, px - gap, px - gap);
    }
  }

  // Alles zeichnen: neue Struktur, andere Auswahl, andere Grösse
  $effect(() => {
    live.topoRev;
    list;
    layout;
    draw();
  });

  $effect(() => onDelta(drawChanged));

  // Theme-Wechsel
  $effect(() => {
    const mq = matchMedia('(prefers-color-scheme: dark)');
    const h = () => draw();
    mq.addEventListener('change', h);
    return () => mq.removeEventListener('change', h);
  });

  // Andere Pixeldichte (Browser-Zoom, Fenster auf einem anderen Bildschirm): Raster neu berechnen
  $effect(() => {
    const mq = matchMedia(`(resolution: ${dpr}dppx)`);
    const h = () => (dpr = window.devicePixelRatio || 1);
    mq.addEventListener('change', h);
    return () => mq.removeEventListener('change', h);
  });

  function at(e: MouseEvent): number {
    const r = canvas.getBoundingClientRect();
    const { px, cols } = layout;
    const col = Math.floor(((e.clientX - r.left) * dpr) / px);
    const row = Math.floor(((e.clientY - r.top) * dpr) / px);
    if (col < 0 || row < 0 || col >= cols) return -1;
    const k = row * cols + col;
    return k < list.length ? list[k] : -1;
  }
  function move(e: MouseEvent) {
    const i = at(e);
    const r = wrap.getBoundingClientRect();
    tip = i < 0 ? null : { x: e.clientX - r.left, y: e.clientY - r.top, i };
  }
  function click(e: MouseEvent) {
    const i = at(e);
    if (i >= 0) go('sensor/' + model.sId[i]);
  }
</script>

<div class="wrap" bind:this={wrap} bind:clientWidth={width}>
  <canvas
    bind:this={canvas}
    style:width="{layout.W / dpr}px"
    style:height="{layout.H / dpr}px"
    onmousemove={move}
    onmouseleave={() => (tip = null)}
    onclick={click}
  ></canvas>
  {#if tip}
    {@const di = M().sDev[tip.i]}
    <div class="tip" style:left="{Math.min(tip.x + 12, width - 260)}px" style:top="{tip.y + 14}px">
      <div><b>{M().sName[tip.i]}</b> · {STATUS_LABEL[M().sStatus[tip.i]]}</div>
      <div class="muted">{di >= 0 ? M().dName[di] : ''} · {fmtValue(M().sValue[tip.i], M().sUnit[tip.i])}</div>
      {#if M().sMsg[tip.i]}<div class="faint ellipsis">{M().sMsg[tip.i]}</div>{/if}
    </div>
  {/if}
</div>

<style>
  .wrap {
    position: relative;
    width: 100%;
  }
  canvas {
    display: block;
    cursor: pointer;
  }
  .tip {
    position: absolute;
    z-index: 10;
    pointer-events: none;
    background: var(--panel);
    border: 1px solid var(--border-strong);
    border-radius: 5px;
    padding: 6px 8px;
    box-shadow: var(--shadow);
    width: 250px;
    font-size: 12px;
  }
</style>
