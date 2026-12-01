<script lang="ts">
  // Vererbbare Einstellungen. Leere Felder = Wert wird geerbt (als Platzhalter angezeigt).
  import type { InheritedMap, SettingsForm } from '../lib/settings';
  import { MASK, MIN_INTERVAL } from '../lib/settings';

  let {
    form = $bindable(),
    inherited,
    showSnmp = true,
  }: { form: SettingsForm; inherited: InheritedMap | null; showSnmp?: boolean } = $props();

  let snmpOpen = $state(false);
  $effect(() => {
    if (Object.values(form.snmp).some((v) => v.trim())) snmpOpen = true;
  });

  const ph = (k: string) => {
    const i = inherited?.[k];
    if (!i) return 'geerbt';
    const v = k.endsWith('password') || k.endsWith('community') ? '••••' : i.value;
    return `${v} (${i.from})`;
  };
  const effVersion = $derived(form.snmp.version.trim() || inherited?.['snmp.version']?.value || '2c');
</script>

<fieldset>
  <legend>Einstellungen <span class="faint">– leer lassen, um den übergeordneten Wert zu erben</span></legend>
  <div class="grid3">
    <label title="Mindestens {MIN_INTERVAL} Sekunden">Intervall (s, min. {MIN_INTERVAL})
      <input bind:value={form.interval_seconds} inputmode="numeric" placeholder={ph('interval_seconds')} />
    </label>
    <label>Timeout (s)<input bind:value={form.timeout_seconds} inputmode="numeric" placeholder={ph('timeout_seconds')} /></label>
    <label title="Anzahl Fehlversuche (Status Warnung), bevor der Sensor auf Down geht">
      Wiederholungen<input bind:value={form.retries} inputmode="numeric" placeholder={ph('retries')} />
    </label>
  </div>

  {#if showSnmp}
    <button type="button" class="ghost toggle" onclick={() => (snmpOpen = !snmpOpen)}>
      {snmpOpen ? '▾' : '▸'} SNMP-Zugangsdaten
    </button>
    {#if snmpOpen}
      <p class="faint hint">
        Werden auf dieser Ebene gesetzte Felder geändert, ersetzt das alle SNMP-Werte dieser Ebene.
        Unveränderte Passwörter ({MASK}) bleiben erhalten.
      </p>
      <div class="grid3">
        <label>Version
          <select bind:value={form.snmp.version}>
            <option value="">geerbt: {inherited?.['snmp.version']?.value ?? '2c'}</option>
            <option value="1">v1</option>
            <option value="2c">v2c</option>
            <option value="3">v3</option>
          </select>
        </label>
        <label>Port<input bind:value={form.snmp.port} inputmode="numeric" placeholder={ph('snmp.port')} /></label>
        {#if effVersion !== '3'}
          <label>Community<input bind:value={form.snmp.community} type="password" autocomplete="off" placeholder={ph('snmp.community')} /></label>
        {:else}
          <label>Benutzer<input bind:value={form.snmp.username} autocomplete="off" placeholder={ph('snmp.username')} /></label>
          <label>Auth-Protokoll
            <select bind:value={form.snmp.auth_protocol}>
              <option value="">geerbt: {inherited?.['snmp.auth_protocol']?.value ?? 'sha1'}</option>
              {#each ['md5', 'sha1', 'sha224', 'sha256', 'sha384', 'sha512'] as p}<option value={p}>{p}</option>{/each}
            </select>
          </label>
          <label>Auth-Passwort<input bind:value={form.snmp.auth_password} type="password" autocomplete="new-password" placeholder={ph('snmp.auth_password')} /></label>
          <label>Context<input bind:value={form.snmp.context} placeholder={ph('snmp.context')} /></label>
          <label>Priv-Protokoll
            <select bind:value={form.snmp.priv_protocol}>
              <option value="">geerbt: {inherited?.['snmp.priv_protocol']?.value ?? 'aes128'}</option>
              {#each ['des', 'aes128', 'aes192', 'aes256'] as p}<option value={p}>{p}</option>{/each}
            </select>
          </label>
          <label>Priv-Passwort<input bind:value={form.snmp.priv_password} type="password" autocomplete="new-password" placeholder={ph('snmp.priv_password')} /></label>
        {/if}
      </div>
    {/if}
  {/if}
</fieldset>

<style>
  fieldset {
    border: 1px solid var(--border);
    border-radius: var(--radius);
    padding: 10px 12px 12px;
    margin: 0;
    display: grid;
    gap: 10px;
  }
  legend {
    padding: 0 4px;
    font-weight: 600;
  }
  legend .faint {
    font-weight: 400;
    font-size: 12px;
  }
  .grid3 {
    display: grid;
    grid-template-columns: repeat(3, minmax(0, 1fr));
    gap: 10px;
  }
  label {
    display: grid;
    gap: 3px;
    color: var(--muted);
    font-size: 12px;
  }
  input,
  select {
    width: 100%;
    font-size: 13px;
  }
  .toggle {
    justify-self: start;
    padding: 2px 0;
    color: var(--accent);
  }
  .hint {
    margin: 0;
    font-size: 12px;
  }
</style>
