<script lang="ts">
  import { sensorIcon } from '../lib/catalog.svelte';
  import Icon from './Icon.svelte';
  // Schnellsuche (Ctrl+K oder /) über Gruppen, Geräte (Name/Host) und Sensoren.
  import { model, M } from '../lib/store.svelte';
  import { go } from '../lib/router.svelte';
  import { NUM_STATUS, worst } from '../lib/status';
  import StatusDot from './StatusDot.svelte';

  let { open = $bindable(false) }: { open?: boolean } = $props();

  let q = $state('');
  let sel = $state(0);
  let input = $state<HTMLInputElement>();

  type Hit = { k: 'group' | 'device' | 'sensor'; i: number; score: number };

  const hits = $derived.by((): Hit[] => {
    const t = q.trim().toLowerCase();
    if (!t) return [];
    const m = model;
    const out: Hit[] = [];
    const LIMIT = 60;
    // Mehrere Wörter: alle müssen vorkommen (z.B. "web43 http" oder "php85 web43")
    const parts = t.split(/\s+/);
    const all = (h: string) => parts.every((p) => h.includes(p));
    const starts = (h: string) => parts.some((p) => h.startsWith(p));
    for (let g = 0; g < m.gId.length && out.length < LIMIT; g++) {
      const n = m.gName[g].toLowerCase();
      if (all(n)) out.push({ k: 'group', i: g, score: n === t ? 0 : starts(n) ? 1 : 2 });
    }
    // Geräte: Name und Host
    for (let d = 0, found = 0; d < m.dId.length && found < LIMIT; d++) {
      const n = m.dName[d].toLowerCase();
      const h = m.dHost[d].toLowerCase();
      if (all(n + ' ' + h)) {
        out.push({ k: 'device', i: d, score: h === t || n === t ? 2 : starts(h) || starts(n) ? 3 : 4 });
        found++;
      }
    }
    // Sensoren: Suchtext enthält Sensorname, Gerätename und Host ("http php84.web43")
    for (let s = 0, found = 0; s < m.sSearch.length && found < LIMIT; s++) {
      if (all(m.sSearch[s])) {
        const di = m.sDev[s];
        const h = di >= 0 ? m.dHost[di].toLowerCase() : '';
        out.push({ k: 'sensor', i: s, score: h === t ? 5 : starts(h) ? 6 : 7 });
        found++;
      }
    }
    return out.sort((a, b) => a.score - b.score).slice(0, 80);
  });

  $effect(() => {
    q;
    sel = 0;
  });
  $effect(() => {
    if (open) {
      q = '';
      queueMicrotask(() => input?.focus());
    }
  });

  function pick(h: Hit | undefined) {
    if (!h) return;
    const m = model;
    const id = h.k === 'group' ? m.gId[h.i] : h.k === 'device' ? m.dId[h.i] : m.sId[h.i];
    go(`${h.k}/${id}`);
    open = false;
  }
  function key(e: KeyboardEvent) {
    if (e.key === 'ArrowDown') {
      sel = Math.min(hits.length - 1, sel + 1);
      e.preventDefault();
    } else if (e.key === 'ArrowUp') {
      sel = Math.max(0, sel - 1);
      e.preventDefault();
    } else if (e.key === 'Enter') pick(hits[sel]);
    else if (e.key === 'Escape') open = false;
  }
  const status = (h: Hit) => {
    const m = M();
    return h.k === 'group'
      ? worst(m.gCounts, h.i * NUM_STATUS)
      : h.k === 'device'
        ? worst(m.dCounts, h.i * NUM_STATUS)
        : m.sStatus[h.i];
  };
  const KIND = { group: 'Gruppe', device: 'Gerät', sensor: 'Sensor' };
</script>

{#if open}
  <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
  <div class="backdrop" onclick={() => (open = false)}>
    <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
    <div class="box panel" onclick={(e) => e.stopPropagation()}>
      <input bind:this={input} bind:value={q} onkeydown={key} placeholder="Gruppe, Gerät, Hostname oder Sensor suchen …" />
      <div class="list">
        {#each hits as h, n (h.k + h.i)}
          <button class="hit ghost" class:sel={n === sel} onclick={() => pick(h)} onmouseenter={() => (sel = n)}>
            <StatusDot s={status(h)} />
            <span class="kic"><Icon name={h.k === 'group' ? 'folder' : h.k === 'device' ? 'server' : sensorIcon(M().sType[h.i])} size={15} /></span>
            <span class="kind">{KIND[h.k]}</span>
            {#if h.k === 'group'}
              <span class="ellipsis">{M().gName[h.i]}</span>
            {:else if h.k === 'device'}
              <span class="ellipsis">{M().dName[h.i]} <span class="host mono">{M().dHost[h.i]}</span></span>
            {:else}
              <span class="ellipsis">{M().sName[h.i]} <span class="muted">· {M().dName[M().sDev[h.i]]}</span>
                <span class="host mono">{M().dHost[M().sDev[h.i]]}</span></span>
            {/if}
          </button>
        {:else}
          <div class="empty">{q ? 'Nichts gefunden' : 'Tippen zum Suchen · ↑↓ wählen · Enter öffnen'}</div>
        {/each}
      </div>
    </div>
  </div>
{/if}

<style>
  .backdrop {
    position: fixed;
    inset: 0;
    background: rgb(0 0 0 / 0.3);
    z-index: 100;
    display: flex;
    justify-content: center;
    align-items: flex-start;
    padding-top: 12vh;
  }
  .box {
    width: min(720px, 94vw);
    overflow: hidden;
  }
  input {
    width: 100%;
    border: none;
    border-bottom: 1px solid var(--border);
    border-radius: 0;
    padding: 12px 14px;
    font-size: 15px;
    outline: none;
  }
  .list {
    max-height: 55vh;
    overflow-y: auto;
    padding: 4px;
  }
  .hit {
    display: flex;
    width: 100%;
    gap: 8px;
    text-align: left;
    padding: 6px 8px;
    border-radius: 4px;
  }
  .hit.sel {
    background: var(--sel);
  }
.host {
    color: var(--faint);
    margin-left: 4px;
  }
  .kic {
    color: var(--muted);
    display: flex;
  }
  .kind {
    width: 52px;
    flex: none;
    color: var(--muted);
    font-size: 11px;
  }
</style>
