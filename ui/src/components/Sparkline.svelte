<script lang="ts">
  // Kleine Verlaufsgrafik auf Canvas (schnell, auch für viele Zeilen).
  let { data, color = 'var(--accent)', width = 120, height = 22 }: {
    data: (number | null)[] | undefined;
    color?: string;
    width?: number;
    height?: number;
  } = $props();

  let canvas: HTMLCanvasElement;

  $effect(() => {
    const c = canvas;
    if (!c) return;
    const dpr = window.devicePixelRatio || 1;
    c.width = width * dpr;
    c.height = height * dpr;
    const ctx = c.getContext('2d')!;
    ctx.scale(dpr, dpr);
    ctx.clearRect(0, 0, width, height);
    if (!data || data.length < 2) return;
    let min = Infinity,
      max = -Infinity;
    for (const v of data) {
      if (v === null) continue;
      if (v < min) min = v;
      if (v > max) max = v;
    }
    if (min === Infinity) return;
    if (max === min) {
      max += 1;
      min -= 1;
    }
    const col = getComputedStyle(c).getPropertyValue('--col').trim() || '#2563eb';
    const x = (i: number) => (i / (data.length - 1)) * (width - 2) + 1;
    const y = (v: number) => height - 2 - ((v - min) / (max - min)) * (height - 4);
    ctx.beginPath();
    let pen = false;
    data.forEach((v, i) => {
      if (v === null) {
        pen = false;
        return;
      }
      if (pen) ctx.lineTo(x(i), y(v));
      else ctx.moveTo(x(i), y(v));
      pen = true;
    });
    ctx.strokeStyle = col;
    ctx.lineWidth = 1.25;
    ctx.stroke();
  });
</script>

<canvas bind:this={canvas} style:width="{width}px" style:height="{height}px" style:--col={color}></canvas>

<style>
  canvas {
    display: block;
  }
</style>
