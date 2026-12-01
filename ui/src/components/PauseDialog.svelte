<script lang="ts">
  import Modal from './Modal.svelte';
  import { pause } from '../lib/actions';
  import type { Kind } from '../lib/api';

  let { kind, ids, onclose }: { kind: Kind; ids: number[]; onclose: () => void } = $props();
  let reason = $state('');
  let duration = $state(3600);
  let busy = $state(false);
  const OPTIONS: [number, string][] = [
    [900, '15 Minuten'],
    [3600, '1 Stunde'],
    [4 * 3600, '4 Stunden'],
    [86400, '1 Tag'],
    [7 * 86400, '1 Woche'],
    [0, 'Unbegrenzt'],
  ];
  async function submit() {
    busy = true;
    await pause(kind, ids, reason, duration || undefined);
    onclose();
  }
</script>

<Modal title={ids.length > 1 ? `${ids.length} Objekte pausieren` : 'Pausieren'} {onclose}>
  <div class="form">
    <label>Dauer
      <select bind:value={duration}>
        {#each OPTIONS as [v, l]}<option value={v}>{l}</option>{/each}
      </select>
    </label>
    <label>Grund (optional)
      <input bind:value={reason} placeholder="z.B. Wartung" onkeydown={(e) => e.key === 'Enter' && submit()} />
    </label>
  </div>
  {#snippet footer()}
    <button onclick={onclose}>Abbrechen</button>
    <button class="primary" disabled={busy} onclick={submit}>Pausieren</button>
  {/snippet}
</Modal>

<style>
  .form {
    display: grid;
    gap: 12px;
  }
  label {
    display: grid;
    gap: 4px;
    color: var(--muted);
  }
</style>
