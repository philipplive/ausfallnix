<script lang="ts">
  import { login, session } from './lib/auth.svelte';
  import Icon from './components/Icon.svelte';
  import logo from './assets/logo.webp';

  let key = $state('');
  let busy = $state(false);
  let error = $state<string | null>(null);

  async function submit(e: SubmitEvent) {
    e.preventDefault();
    if (!key.trim() || busy) return;
    busy = true;
    error = null;
    try {
      await login(key);
    } catch (err) {
      error = err instanceof Error ? err.message : String(err);
      busy = false;
    }
  }
</script>

<div class="wrap">
  <form class="box panel" onsubmit={submit}>
    <img class="brand" src={logo} alt="Ausfallnix" />
    {#if session.expired}
      <p class="note">Deine Sitzung ist abgelaufen oder wurde beendet. Bitte melde dich erneut an.</p>
    {/if}
    {#if session.error}
      <p class="err">Server nicht erreichbar: {session.error}</p>
    {/if}
    <label>
      API-Key
      <!-- svelte-ignore a11y_autofocus -->
      <input type="password" bind:value={key} autocomplete="current-password" placeholder="ax_…" autofocus />
    </label>
    {#if error}<p class="err">{error === 'invalid API key' ? 'Ungültiger oder widerrufener API-Key' : error}</p>{/if}
    <button class="primary" type="submit" disabled={busy || !key.trim()}>
      <Icon name="lock" size={15} />{busy ? 'Anmelden …' : 'Anmelden'}
    </button>
    <p class="hint">
      Die Rechte richten sich nach der Rolle des Keys (read, write, admin). Beim ersten Start meldest du dich mit
      dem Wert von <code>BOOTSTRAP_API_KEY</code> an.
    </p>
  </form>
</div>

<style>
  .wrap {
    min-height: 100%;
    display: grid;
    place-items: center;
    padding: 24px 16px;
  }
  .box {
    width: min(380px, 100%);
    padding: 28px;
    display: grid;
    gap: 14px;
  }
  .brand {
    display: block;
    width: 100%;
    height: auto;
    margin: 0 auto 6px;
  }
  label {
    display: grid;
    gap: 4px;
    color: var(--muted);
  }
  button {
    justify-content: center;
  }
  .err {
    margin: 0;
    color: var(--st-down);
    font-weight: 600;
  }
  .note {
    margin: 0;
    color: var(--muted);
  }
  .hint {
    margin: 0;
    font-size: 12px;
    color: var(--faint);
  }
</style>
