<script lang="ts">
  import { can } from '../lib/auth.svelte';
  import { sensorIcon } from '../lib/catalog.svelte';
  import { live, model, M, recent } from '../lib/store.svelte';
  import { link } from '../lib/router.svelte';
  import { SEVERITY, S_DOWN, isProblem, statusVar } from '../lib/status';
  import { ago, num } from '../lib/format';
  import { acknowledge, checkNow } from '../lib/actions';
  import StatTiles from '../components/StatTiles.svelte';
  import TileMap from '../components/TileMap.svelte';
  import VirtualList from '../components/VirtualList.svelte';
  import StatusDot from '../components/StatusDot.svelte';
  import StatusPill from '../components/StatusPill.svelte';
  import Icon from '../components/Icon.svelte';
  import PauseDialog from '../components/PauseDialog.svelte';

  // Problemliste: alle Sensoren mit Problemstatus, schlimmste zuerst
  const problems = $derived.by(() => {
    live.rev;
    const m = model;
    const out: number[] = [];
    const st = m.sStatus;
    for (let i = 0; i < st.length; i++) if (isProblem(st[i])) out.push(i);
    return out.sort(
      (a, b) => SEVERITY[st[b]] - SEVERITY[st[a]] || m.sPrio[b] - m.sPrio[a] || m.sSince[b] - m.sSince[a],
    );
  });

  const changes = $derived.by(() => {
    live.rev;
    return recent.slice(0, 50);
  });

  let pauseFor = $state<number[] | null>(null);
</script>

<div class="dash">
  <div class="hello">
    <h1>Übersicht</h1>
    <span class="muted">{num(M().nSensors)} Sensoren · {num(M().dId.length)} Geräte · {num(M().gId.length)} Gruppen</span>
  </div>
  <StatTiles />

  <div class="cols">
    <section class="panel problems">
      <div class="panel-head">
        <h2>Probleme</h2>
        <span class="muted num">{num(problems.length)}</span>
        <a class="btn small" href={link('sensors?status=down,down_ack,warning,unusual')}>Als Liste</a>
      </div>
      <div class="plist">
        {#if problems.length === 0}
          <div class="empty">✓ Keine Probleme</div>
        {:else}
          <VirtualList count={problems.length} rowHeight={58}>
            {#snippet row(k)}
              {@const i = problems[k]}
              {@const di = M().sDev[i]}
              <div class="prow" style:--c={statusVar(M().sStatus[i])}>
                <span class="pst"><StatusPill s={M().sStatus[i]} small /></span>
                <div class="pmain">
                  <div class="ellipsis">
                    <a href={link('sensor/' + M().sId[i])} class="sname"><Icon name={sensorIcon(M().sType[i])} size={14} /><b>{M().sName[i]}</b></a>
                    <span class="muted"> · </span>
                    <a class="muted" href={link('device/' + M().dId[di])}>{M().dName[di]}</a>
                    <span class="host mono">{M().dHost[di]}</span>
                  </div>
                  <div class="ellipsis muted small" title={M().sMsg[i] ?? ''}>
                    seit {ago(M().sSince[i], live.now)} · {M().sMsg[i] ?? ''}
                  </div>
                </div>
                <div class="pact">
                  {#if can('write')}
                  {#if M().sStatus[i] === S_DOWN}
                    <button class="small" onclick={() => acknowledge([M().sId[i]], '')} title="Problem bestätigen">Bestätigen</button>
                  {/if}
                  <button class="small icon" onclick={() => checkNow([M().sId[i]])} title="Jetzt prüfen" aria-label="Jetzt prüfen"><Icon name="refresh" size={14} /></button>
                  <button class="small icon" onclick={() => (pauseFor = [M().sId[i]])} title="Pausieren" aria-label="Pausieren"><Icon name="pause" size={14} /></button>
                  {/if}
                </div>
              </div>
            {/snippet}
          </VirtualList>
        {/if}
      </div>
    </section>

    <section class="panel changes">
      <div class="panel-head"><h2>Letzte Statuswechsel</h2></div>
      <div class="clist">
        {#each changes as c, n (n)}
          {@const i = M().sIdx.get(c.id)}
          <div class="crow">
            <span class="muted num t">{ago(c.time, live.now)}</span>
            <StatusDot s={c.old} size={7} /><span class="faint">→</span><StatusDot s={c.new} size={7} />
            {#if i !== undefined}
              <a class="ellipsis" href={link('sensor/' + c.id)} title={M().dHost[M().sDev[i]]}>
                {M().dName[M().sDev[i]]} · {M().sName[i]} <span class="host mono">{M().dHost[M().sDev[i]]}</span>
              </a>
            {:else}
              <span class="ellipsis faint">Sensor #{c.id}</span>
            {/if}
          </div>
        {:else}
          <div class="empty">Keine Wechsel in den letzten 7 Tagen</div>
        {/each}
      </div>
    </section>
  </div>

  <section class="panel">
    <div class="panel-head">
      <h2>Alle Sensoren</h2>
      <span class="muted">ein Feld pro Sensor · Klick öffnet den Sensor</span>
    </div>
    <div class="panel-body"><TileMap /></div>
  </section>
</div>

{#if pauseFor}
  <PauseDialog kind="sensor" ids={pauseFor} onclose={() => (pauseFor = null)} />
{/if}

<style>
  .dash {
    display: flex;
    flex-direction: column;
    gap: 16px;
    padding: 12px 24px 24px;
    overflow-y: auto;
    height: 100%;
  }
  .cols {
    display: grid;
    grid-template-columns: minmax(0, 2fr) minmax(0, 1fr);
    gap: 14px;
  }
  @media (max-width: 1000px) {
    .cols {
      grid-template-columns: 1fr;
    }
  }
  .problems .plist,
  .changes .clist {
    height: 360px;
  }
  .clist {
    overflow-y: auto;
    padding: 4px 0;
  }
  .hello {
    display: flex;
    align-items: baseline;
    gap: 14px;
    flex-wrap: wrap;
  }
  .prow {
    display: flex;
    align-items: center;
    gap: 12px;
    height: 58px;
    padding: 0 18px;
    border-top: 1px solid var(--border);
  }
  .prow:hover {
    background: var(--panel-2);
  }
  .icon {
    padding: 5px 7px;
  }
  .pst {
    width: 96px;
    flex: none;
  }
  .pmain {
    flex: 1;
    min-width: 0;
  }
  .pact {
    display: flex;
    gap: 4px;
  }
  .small {
    font-size: 12px;
  }
  .crow {
    display: flex;
    align-items: center;
    gap: 7px;
    padding: 6px 18px;
  }
  .sname {
    display: inline-flex;
    align-items: center;
    gap: 6px;
  }
  .sname :global(svg) {
    color: var(--muted);
  }
  .host {
    color: var(--faint);
    margin-left: 4px;
  }
  .crow .t {
    width: 70px;
    flex: none;
    font-size: 12px;
  }
</style>
