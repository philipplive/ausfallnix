<script lang="ts">
  // Löschen mit Bestätigung; zeigt, wie viele Geräte/Sensoren mit gelöscht werden.
  import { model } from '../lib/store.svelte';
  import { remove } from '../lib/actions';
  import type { Kind } from '../lib/api';
  import { num } from '../lib/format';
  import Modal from './Modal.svelte';

  let { kind, ids, onclose, ondone }: { kind: Kind; ids: number[]; onclose: () => void; ondone?: () => void } = $props();
  let busy = $state(false);

  const info = $derived.by(() => {
    const m = model;
    let devices = 0,
      sensors = 0;
    const names: string[] = [];
    for (const id of ids) {
      if (kind === 'group') {
        const gi = m.gIdx.get(id);
        if (gi === undefined) continue;
        names.push(m.gName[gi]);
        const walk = (g: number) => {
          devices += m.gDevices[g].length;
          for (const d of m.gDevices[g]) sensors += m.dSensors[d].length;
          m.gChildren[g].forEach(walk);
        };
        walk(gi);
      } else if (kind === 'device') {
        const di = m.dIdx.get(id);
        if (di === undefined) continue;
        names.push(m.dName[di]);
        sensors += m.dSensors[di].length;
      } else {
        const si = m.sIdx.get(id);
        if (si !== undefined) names.push(m.sName[si]);
        sensors++;
      }
    }
    return { devices, sensors, names };
  });
  const LABEL = { group: ['Gruppe', 'Gruppen'], device: ['Gerät', 'Geräte'], sensor: ['Sensor', 'Sensoren'] };

  async function go() {
    busy = true;
    await remove(kind, ids);
    onclose();
    ondone?.();
  }
</script>

<Modal title="{ids.length === 1 ? LABEL[kind][0] : `${ids.length} ${LABEL[kind][1]}`} löschen" {onclose}>
  <p>
    {#if ids.length === 1}<b>{info.names[0]}</b>{:else}{info.names.slice(0, 5).join(', ')}{ids.length > 5 ? ' …' : ''}{/if}
    wird endgültig gelöscht.
  </p>
  {#if kind !== 'sensor'}
    <p class="warn">
      Dabei werden auch
      {#if kind === 'group'}{num(info.devices)} Geräte und{/if}
      {num(info.sensors)} Sensoren mitsamt allen Messdaten gelöscht.
    </p>
  {:else}
    <p class="muted">Alle Messdaten und der Verlauf gehen verloren. Zum vorübergehenden Abschalten besser pausieren.</p>
  {/if}
  {#snippet footer()}
    <button onclick={onclose}>Abbrechen</button>
    <button class="primary danger-bg" disabled={busy} onclick={go}>Endgültig löschen</button>
  {/snippet}
</Modal>

<style>
  p {
    margin: 0 0 8px;
  }
  .warn {
    color: var(--st-down);
  }
  .danger-bg,
  .danger-bg:hover:not(:disabled) {
    background: var(--st-down) !important;
    border-color: var(--st-down) !important;
  }
</style>
