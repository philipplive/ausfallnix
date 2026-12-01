<script lang="ts">
  // SNMP-Discovery: fragt das Gerät ab und legt passende Sensoren automatisch an.
  import { api } from '../lib/api';
  import { refreshSoon } from '../lib/store.svelte';
  import { toast } from '../lib/toast.svelte';
  import Modal from './Modal.svelte';

  let { deviceId, onclose }: { deviceId: number; onclose: () => void } = $props();
  let opts = $state({ uptime: true, cpu: true, traffic: true, only_up: true, storage: true });
  let busy = $state(false);
  let error = $state('');
  let system = $state<Record<string, unknown> | null>(null);

  // Verbindung testen und Systeminfo anzeigen
  $effect(() => {
    api
      .get<Record<string, unknown>>(`/devices/${deviceId}/snmp/system`)
      .then((s) => (system = s))
      .catch((e) => (error = `SNMP-Abfrage fehlgeschlagen: ${e.message} – Zugangsdaten in den Einstellungen prüfen.`));
  });

  async function run() {
    busy = true;
    error = '';
    try {
      const r = await api.post<{ created: { name: string }[] }>(`/devices/${deviceId}/snmp/auto-sensors`, opts);
      toast(r.created.length ? `${r.created.length} Sensoren angelegt` : 'Keine neuen Sensoren (alle schon vorhanden)');
      refreshSoon();
      onclose();
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      busy = false;
    }
  }
</script>

<Modal title="SNMP-Sensoren automatisch anlegen" {onclose}>
  {#if system}
    <dl class="kv sys">
      {#each Object.entries(system).filter(([, v]) => v !== null && v !== '') as [k, v]}
        <dt>{k}</dt><dd>{String(v)}</dd>
      {/each}
    </dl>
  {:else if !error}
    <p class="muted">Frage Gerät per SNMP ab …</p>
  {/if}
  <div class="opts">
    <label><input type="checkbox" bind:checked={opts.uptime} /> Uptime</label>
    <label><input type="checkbox" bind:checked={opts.cpu} /> CPU-Last</label>
    <label><input type="checkbox" bind:checked={opts.storage} /> Speicher (RAM und Festplatten)</label>
    <label><input type="checkbox" bind:checked={opts.traffic} /> Traffic pro Interface</label>
    <label class="sub"><input type="checkbox" bind:checked={opts.only_up} disabled={!opts.traffic} /> nur Interfaces, die up sind</label>
  </div>
  <p class="faint">Bereits vorhandene Sensoren mit gleichem Namen werden übersprungen.</p>
  {#if error}<div class="error">{error}</div>{/if}
  {#snippet footer()}
    <button onclick={onclose}>Abbrechen</button>
    <button class="primary" disabled={busy || !system} onclick={run}>{busy ? 'Lege an …' : 'Sensoren anlegen'}</button>
  {/snippet}
</Modal>

<style>
  .sys {
    font-size: 12px;
    margin: 0 0 12px;
    padding: 8px 10px;
    background: var(--panel-2);
    border-radius: 5px;
  }
  .opts {
    display: grid;
    gap: 6px;
  }
  .opts label {
    display: flex;
    gap: 6px;
    align-items: center;
  }
  .sub {
    padding-left: 22px;
  }
  .error {
    color: var(--st-down);
    margin-top: 8px;
  }
</style>
