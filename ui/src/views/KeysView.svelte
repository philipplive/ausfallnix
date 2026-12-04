<script lang="ts">
  // API-Keys verwalten (nur Rolle admin). Ein Key ist zugleich das Login für die Weboberfläche.
  import { api } from '../lib/api';
  import { session, type Role } from '../lib/auth.svelte';
  import { run, toast } from '../lib/toast.svelte';
  import { ago, dateTime } from '../lib/format';
  import Icon from '../components/Icon.svelte';
  import Modal from '../components/Modal.svelte';
  import { link } from '../lib/router.svelte';

  interface Key {
    id: number;
    name: string;
    prefix: string;
    role: Role;
    expires_at: string | null;
    last_used_at: string | null;
    created_at: string;
    revoked_at: string | null;
    sessions: number;
  }

  const ROLE_LABEL: Record<Role, string> = { read: 'Lesen', write: 'Schreiben', admin: 'Admin' };
  const ROLE_HINT: Record<Role, string> = {
    read: 'Nur lesen (z.B. Grafana, Dashboards)',
    write: 'Objekte, Sensoren, Limits, Pausen ändern',
    admin: 'Zusätzlich API-Keys, Audit-Log, Benachrichtigungen',
  };
  const EXPIRY: [number, string][] = [
    [0, 'Nie'],
    [30, '30 Tage'],
    [90, '90 Tage'],
    [365, '1 Jahr'],
  ];

  let keys = $state<Key[]>([]);
  let error = $state<string | null>(null);
  let showRevoked = $state(false);
  let creating = $state(false);
  let revoking = $state<Key | null>(null);
  let created = $state<{ name: string; token: string } | null>(null);

  // Formular "Neuer Key"
  let fName = $state('');
  let fRole = $state<Role>('write');
  let fDays = $state(0);
  let busy = $state(false);

  async function load() {
    try {
      keys = await api.get<Key[]>('/api-keys');
      error = null;
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    }
  }
  load();

  const now = () => Date.now();
  const expired = (k: Key) => k.expires_at !== null && Date.parse(k.expires_at) <= now();
  const visible = $derived(keys.filter((k) => showRevoked || !k.revoked_at));
  const revokedCount = $derived(keys.filter((k) => k.revoked_at).length);

  function openCreate() {
    fName = '';
    fRole = 'write';
    fDays = 0;
    creating = true;
  }

  async function create() {
    if (!fName.trim() || busy) return;
    busy = true;
    const body: Record<string, unknown> = { name: fName.trim(), role: fRole };
    if (fDays) body.expires_at = new Date(Date.now() + fDays * 86400_000).toISOString();
    const r = await run(() => api.post<{ name: string; token: string }>('/api-keys', body));
    busy = false;
    if (r) {
      creating = false;
      created = { name: r.name, token: r.token };
      load();
    }
  }

  async function revoke() {
    const k = revoking!;
    busy = true;
    try {
      await api.del(`/api-keys/${k.id}`);
      toast(`Key „${k.name}“ widerrufen`);
      // Eigener Key widerrufen: Die Session ist damit beendet, nach dem Neuladen erscheint das Login
      if (k.id === session.keyId) location.reload();
    } catch (e) {
      toast(e instanceof Error ? e.message : String(e), 'error');
    }
    busy = false;
    revoking = null;
    load();
  }

  async function copy(text: string) {
    try {
      await navigator.clipboard.writeText(text);
      toast('In die Zwischenablage kopiert');
    } catch {
      toast('Kopieren nicht möglich – bitte manuell markieren', 'error');
    }
  }
</script>

<div class="view">
  <div class="head">
    <h1>API-Keys</h1>
    <span class="muted">Für die REST-API und als Login für die Weboberfläche</span>
    <span style:flex="1"></span>
    {#if revokedCount}
      <label class="chk"><input type="checkbox" bind:checked={showRevoked} />Widerrufene anzeigen ({revokedCount})</label>
    {/if}
    <button class="primary" onclick={openCreate}><Icon name="plus" size={15} stroke={2.2} />Neuer Key</button>
  </div>

  {#if error}<div class="panel empty">Fehler: {error}</div>{/if}

  <div class="panel list">
    <div class="row hd">
      <span>Name</span><span>Rolle</span><span>Präfix</span><span>Zuletzt benutzt</span><span>Läuft ab</span><span>Logins</span><span></span>
    </div>
    {#each visible as k (k.id)}
      <div class="row" class:off={k.revoked_at || expired(k)}>
        <span class="ellipsis name">
          <b>{k.name}</b>
          {#if k.id === session.keyId}<span class="me">du</span>{/if}
          {#if k.revoked_at}<span class="badge">widerrufen {dateTime(k.revoked_at)}</span>
          {:else if expired(k)}<span class="badge">abgelaufen</span>{/if}
        </span>
        <span><span class="role {k.role}" title={ROLE_HINT[k.role]}>{ROLE_LABEL[k.role]}</span></span>
        <span class="mono muted">{k.prefix}…</span>
        <span class="muted" title={k.last_used_at ? dateTime(k.last_used_at) : ''}>
          {k.last_used_at ? 'vor ' + ago(Date.parse(k.last_used_at) / 1000) : 'nie'}
        </span>
        <span class="muted">{k.expires_at ? dateTime(k.expires_at) : '–'}</span>
        <span class="muted num">{k.sessions || '–'}</span>
        <span class="act">
          {#if !k.revoked_at}
            <button class="small danger" onclick={() => (revoking = k)}>Widerrufen</button>
          {/if}
        </span>
      </div>
    {:else}
      <div class="empty">Keine Keys</div>
    {/each}
  </div>
  <p class="faint small">
    Tipp: Lege für jede Person und jede Integration einen eigenen Key an. Dann zeigt das <a href={link('audit')}>Audit-Log</a>, wer was geändert hat,
    und ein einzelner Zugang lässt sich gezielt widerrufen. Widerrufen beendet auch alle Logins dieses Keys.
  </p>
</div>

{#if creating}
  <Modal title="Neuer API-Key" onclose={() => (creating = false)}>
    <div class="form">
      <label>Name
        <!-- svelte-ignore a11y_autofocus -->
        <input bind:value={fName} placeholder="z.B. phil, grafana" autofocus onkeydown={(e) => e.key === 'Enter' && create()} />
      </label>
      <div class="roles">
        {#each ['read', 'write', 'admin'] as const as r (r)}
          <label class="opt" class:on={fRole === r}>
            <input type="radio" bind:group={fRole} value={r} />
            <span><b>{ROLE_LABEL[r]}</b><br /><span class="muted small">{ROLE_HINT[r]}</span></span>
          </label>
        {/each}
      </div>
      <label>Gültigkeit
        <select bind:value={fDays}>
          {#each EXPIRY as [v, l]}<option value={v}>{l}</option>{/each}
        </select>
      </label>
    </div>
    {#snippet footer()}
      <button onclick={() => (creating = false)}>Abbrechen</button>
      <button class="primary" disabled={busy || !fName.trim()} onclick={create}>Anlegen</button>
    {/snippet}
  </Modal>
{/if}

{#if created}
  <Modal title="Key „{created.name}“ angelegt" onclose={() => (created = null)} width={560}>
    <p>Kopiere den Key jetzt. Er wird <b>nur dieses eine Mal</b> angezeigt und lässt sich nicht wiederherstellen.</p>
    <div class="token">
      <code class="mono">{created.token}</code>
      <button class="small" onclick={() => copy(created!.token)}><Icon name="copy" size={14} />Kopieren</button>
    </div>
    {#snippet footer()}
      <button class="primary" onclick={() => (created = null)}>Fertig</button>
    {/snippet}
  </Modal>
{/if}

{#if revoking}
  <Modal title="Key widerrufen" onclose={() => (revoking = null)}>
    <p>
      Key <b>{revoking.name}</b> widerrufen? Integrationen, die ihn benutzen, verlieren sofort den Zugriff,
      und alle Logins mit diesem Key werden beendet.
      {#if revoking.id === session.keyId}<br /><b>Das ist dein eigener Key – du wirst abgemeldet.</b>{/if}
    </p>
    {#snippet footer()}
      <button onclick={() => (revoking = null)}>Abbrechen</button>
      <button class="danger" disabled={busy} onclick={revoke}>Widerrufen</button>
    {/snippet}
  </Modal>
{/if}

<style>
  .view {
    display: flex;
    flex-direction: column;
    gap: 12px;
    padding: 12px 24px 24px;
    height: 100%;
    overflow-y: auto;
  }
  .head {
    display: flex;
    align-items: center;
    gap: 12px;
    flex-wrap: wrap;
  }
  .chk {
    display: flex;
    align-items: center;
    gap: 6px;
    color: var(--muted);
  }
  .list {
    padding: 4px 0;
  }
  .row {
    display: grid;
    grid-template-columns: minmax(160px, 2fr) 100px 110px 130px 140px 60px 110px;
    gap: 12px;
    align-items: center;
    padding: 9px 16px;
    border-top: 1px solid var(--border);
  }
  .row.hd {
    border-top: none;
    font-size: 12px;
    font-weight: 700;
    color: var(--faint);
  }
  .row.off {
    opacity: 0.55;
  }
  .name {
    display: flex;
    align-items: center;
    gap: 8px;
  }
  .me,
  .badge {
    font-size: 11px;
    font-weight: 700;
    padding: 1px 7px;
    border-radius: 999px;
    background: var(--accent-soft);
    color: var(--accent);
  }
  .badge {
    background: var(--hover);
    color: var(--muted);
  }
  .role {
    font-size: 12px;
    font-weight: 700;
    padding: 2px 9px;
    border-radius: 999px;
    background: var(--hover);
  }
  .role.write {
    background: var(--accent-soft);
    color: var(--accent);
  }
  .role.admin {
    background: var(--ink);
    color: var(--ink-text);
  }
  .act {
    text-align: right;
  }
  .small {
    font-size: 12px;
  }
  .form {
    display: grid;
    gap: 12px;
  }
  .form > label {
    display: grid;
    gap: 4px;
    color: var(--muted);
  }
  .roles {
    display: grid;
    gap: 6px;
  }
  .opt {
    display: flex;
    gap: 10px;
    align-items: flex-start;
    padding: 8px 10px;
    border: 1px solid var(--border-strong);
    border-radius: var(--radius-sm);
    cursor: pointer;
  }
  .opt.on {
    border-color: var(--accent);
    background: var(--accent-soft);
  }
  .opt input {
    margin-top: 3px;
  }
  .token {
    display: flex;
    gap: 10px;
    align-items: center;
    padding: 10px 12px;
    background: var(--panel-2);
    border: 1px solid var(--border-strong);
    border-radius: var(--radius-sm);
  }
  .token code {
    flex: 1;
    word-break: break-all;
    user-select: all;
    font-size: 13px;
  }
  @media (max-width: 860px) {
    .view {
      padding: 12px 16px 16px;
    }
    .row {
      grid-template-columns: minmax(0, 1fr) auto auto;
    }
    .row > :nth-child(3),
    .row > :nth-child(4),
    .row > :nth-child(5),
    .row > :nth-child(6) {
      display: none;
    }
  }
</style>
