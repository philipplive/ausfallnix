<script lang="ts">
  // Kennzahlen als Pastell-Kacheln; Klick öffnet die gefilterte Sensorliste.
  import { M } from '../lib/store.svelte';
  import { link } from '../lib/router.svelte';
  import { S_DOWN, S_DOWN_ACK, S_PAUSED, S_UNKNOWN, S_UNUSUAL, S_UP, S_WARNING } from '../lib/status';
  import { num } from '../lib/format';
  import Icon from './Icon.svelte';

  const tiles = $derived.by(() => {
    const t = M().total;
    const all = t.reduce((a, b) => a + b, 0);
    return [
      {
        label: 'Down',
        n: t[S_DOWN],
        sub: t[S_DOWN_ACK] ? `+ ${num(t[S_DOWN_ACK])} bestätigt` : 'unbestätigt',
        href: 'sensors?status=down,down_ack',
        tint: 'var(--tint-down)',
        c: 'var(--st-down)',
        icon: 'alert',
      },
      {
        label: 'Warnung',
        n: t[S_WARNING] + t[S_UNUSUAL],
        sub: t[S_UNUSUAL] ? `davon ${num(t[S_UNUSUAL])} ungewöhnlich` : 'inkl. Wiederholungen',
        href: 'sensors?status=warning,unusual',
        tint: 'var(--tint-warning)',
        c: 'var(--st-warning)',
        icon: 'warn',
      },
      {
        label: 'Up',
        n: t[S_UP],
        sub: `von ${num(all)} Sensoren`,
        href: 'sensors?status=up',
        tint: 'var(--tint-up)',
        c: 'var(--st-up)',
        icon: 'check',
      },
      {
        label: 'Pausiert',
        n: t[S_PAUSED],
        sub: t[S_UNKNOWN] ? `+ ${num(t[S_UNKNOWN])} unbekannt` : 'inkl. Abhängigkeiten',
        href: 'sensors?status=paused,unknown',
        tint: 'var(--tint-paused)',
        c: 'var(--st-paused)',
        icon: 'pause',
      },
    ];
  });
</script>

<div class="tiles">
  {#each tiles as t (t.label)}
    <a class="tile" href={link(t.href)} style:background={t.tint} style:--c={t.c} class:zero={t.n === 0}>
      <span class="ic"><Icon name={t.icon} size={18} stroke={2} /></span>
      <span class="txt">
        <span class="l">{t.label}</span>
        <span class="n num">{num(t.n)}<small>{t.sub}</small></span>
      </span>
    </a>
  {/each}
</div>

<style>
  .tiles {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(210px, 1fr));
    gap: 12px;
  }
  .tile {
    display: flex;
    align-items: center;
    gap: 14px;
    padding: 16px 18px;
    border-radius: var(--radius);
    transition: transform 0.12s;
  }
  .tile:hover {
    color: inherit;
    transform: translateY(-1px);
  }
  .ic {
    width: 40px;
    height: 40px;
    border-radius: 50%;
    background: var(--panel);
    color: var(--c);
    display: grid;
    place-items: center;
    flex: none;
    box-shadow: var(--shadow-pill);
  }
  .txt {
    display: flex;
    flex-direction: column;
    min-width: 0;
  }
  .l {
    color: var(--muted);
    font-size: 12.5px;
    font-weight: 600;
  }
  .n {
    font-size: 24px;
    font-weight: 800;
    line-height: 1.15;
    letter-spacing: -0.02em;
    display: flex;
    align-items: baseline;
    gap: 6px;
  }
  .n small {
    font-size: 12px;
    font-weight: 600;
    color: var(--muted);
    letter-spacing: 0;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .zero .n {
    color: var(--muted);
  }
</style>
