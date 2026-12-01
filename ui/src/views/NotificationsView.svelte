<script lang="ts">
  // Benachrichtigungen (nur Rolle admin): Webhooks, Regeln (Trigger) und Protokoll.
  import { api } from '../lib/api';
  import { live, model } from '../lib/store.svelte';
  import { toast } from '../lib/toast.svelte';
  import { dateTime } from '../lib/format';
  import { STATUS_LABEL, statusCode, statusVar } from '../lib/status';
  import Icon from '../components/Icon.svelte';
  import Modal from '../components/Modal.svelte';

  type ObjKind = 'group' | 'device' | 'sensor';
  interface Target {
    id: number;
    name: string;
    kind: string;
    config: { url?: string; headers?: Record<string, string> };
    enabled: boolean;
  }
  interface Trigger {
    id: number;
    object_kind: ObjKind;
    object_id: number;
    statuses: string[];
    delay_seconds: number;
    notify_recovery: boolean;
    target_id: number;
    enabled: boolean;
  }
  interface LogRow {
    time: string;
    trigger_id: number | null;
    target_id: number | null;
    target_name: string | null;
    sensor_id: number | null;
    success: boolean;
    payload: { event?: string; text?: string; new_status?: string } | null;
    error: string | null;
  }

  const TRIGGER_STATUSES = ['down', 'warning', 'unusual', 'up'];
  const DELAYS: [number, string][] = [
    [0, 'sofort'],
    [60, '1 Minute'],
    [120, '2 Minuten'],
    [300, '5 Minuten'],
    [600, '10 Minuten'],
    [900, '15 Minuten'],
    [1800, '30 Minuten'],
    [3600, '1 Stunde'],
  ];
  const KIND_LABEL: Record<ObjKind, string> = { group: 'Gruppe', device: 'Gerät', sensor: 'Sensor' };

  let tab = $state<'webhooks' | 'rules' | 'log'>('webhooks');
  let targets = $state<Target[]>([]);
  let triggers = $state<Trigger[]>([]);
  let log = $state<LogRow[]>([]);
  let error = $state<string | null>(null);
  let busy = $state(false);

  async function load() {
    try {
      [targets, triggers] = await Promise.all([
        api.get<Target[]>('/notification-targets'),
        api.get<Trigger[]>('/notification-triggers'),
      ]);
      error = null;
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    }
  }
  async function loadLog() {
    try {
      log = await api.get<LogRow[]>('/notification-log?limit=200');
    } catch (e) {
      toast(e instanceof Error ? e.message : String(e), 'error');
    }
  }
  load();
  $effect(() => {
    if (tab === 'log') loadLog();
  });

  const fail = (e: unknown) => toast(e instanceof Error ? e.message : String(e), 'error');
  const targetName = (id: number | null) => targets.find((t) => t.id === id)?.name ?? (id ? `#${id}` : '–');
  const rulesFor = (targetId: number) => triggers.filter((t) => t.target_id === targetId).length;

  // ---- Objekte (aus dem Modell der Oberfläche) ----
  function groupPath(gi: number): string {
    const m = model;
    const parts: string[] = [];
    for (let g = gi; g >= 0 && parts.length < 8; g = m.gParent[g]) parts.unshift(m.gName[g]);
    return parts.join(' › ');
  }
  function objectLabel(kind: ObjKind, id: number, _rev = 0): string {
    const m = model;
    if (kind === 'group') {
      const gi = m.gIdx.get(id);
      return gi === undefined ? `Gruppe #${id} (gelöscht)` : groupPath(gi);
    }
    if (kind === 'device') {
      const di = m.dIdx.get(id);
      return di === undefined ? `Gerät #${id} (gelöscht)` : `${m.dName[di]} (${m.dHost[di]})`;
    }
    const si = m.sIdx.get(id);
    return si === undefined ? `Sensor #${id} (gelöscht)` : `${m.dName[m.sDev[si]]} › ${m.sName[si]}`;
  }

  // ---- Webhook-Dialog ----
  let wh = $state<{ id: number; name: string; url: string; headers: { k: string; v: string }[]; enabled: boolean } | null>(null);
  function editWebhook(t?: Target) {
    wh = t
      ? {
          id: t.id,
          name: t.name,
          url: t.config.url ?? '',
          headers: Object.entries(t.config.headers ?? {}).map(([k, v]) => ({ k, v })),
          enabled: t.enabled,
        }
      : { id: 0, name: '', url: 'https://', headers: [], enabled: true };
  }
  async function saveWebhook() {
    if (!wh || busy) return;
    const headers: Record<string, string> = {};
    for (const h of wh.headers) if (h.k.trim()) headers[h.k.trim()] = h.v;
    const config: Target['config'] = { url: wh.url.trim() };
    if (Object.keys(headers).length) config.headers = headers;
    busy = true;
    try {
      if (wh.id) await api.patch(`/notification-targets/${wh.id}`, { name: wh.name.trim(), config, enabled: wh.enabled });
      else await api.post('/notification-targets', { name: wh.name.trim(), kind: 'webhook', config, enabled: wh.enabled });
      toast(wh.id ? 'Webhook gespeichert' : 'Webhook angelegt');
      wh = null;
      await load();
    } catch (e) {
      fail(e);
    }
    busy = false;
  }
  async function testWebhook(t: Target) {
    try {
      const r = await api.post<{ success: boolean; error?: string }>(`/notification-targets/${t.id}/test`);
      if (r.success) toast(`Test an „${t.name}“ erfolgreich zugestellt`);
      else toast(`Test an „${t.name}“ fehlgeschlagen: ${r.error}`, 'error');
    } catch (e) {
      fail(e);
    }
  }
  async function toggleWebhook(t: Target) {
    try {
      await api.patch(`/notification-targets/${t.id}`, { enabled: !t.enabled });
      await load();
    } catch (e) {
      fail(e);
    }
  }

  // ---- Regel-Dialog ----
  let rule = $state<{
    id: number;
    kind: ObjKind;
    objectId: number;
    statuses: string[];
    delay: number;
    recovery: boolean;
    target: number;
    enabled: boolean;
  } | null>(null);
  let pickQuery = $state('');

  function editRule(t?: Trigger) {
    pickQuery = '';
    rule = t
      ? {
          id: t.id,
          kind: t.object_kind,
          objectId: t.object_id,
          statuses: [...t.statuses],
          delay: t.delay_seconds,
          recovery: t.notify_recovery,
          target: t.target_id,
          enabled: t.enabled,
        }
      : {
          id: 0,
          kind: 'group',
          objectId: model.gId[model.gParent.indexOf(-1)] ?? 0, // Root-Gruppe: gilt für alles
          statuses: ['down'],
          delay: 0,
          recovery: true,
          target: targets[0]?.id ?? 0,
          enabled: true,
        };
  }

  // Trefferliste für die Objektauswahl (höchstens 50)
  const matches = $derived.by(() => {
    live.topoRev;
    if (!rule) return [];
    const m = model;
    const q = pickQuery.trim().toLowerCase();
    const out: { id: number; label: string }[] = [];
    const hit = (s: string) => !q || s.toLowerCase().includes(q);
    if (rule.kind === 'group') {
      for (let i = 0; i < m.gId.length && out.length < 50; i++) {
        const l = groupPath(i);
        if (hit(l)) out.push({ id: m.gId[i], label: l });
      }
    } else if (rule.kind === 'device') {
      for (let i = 0; i < m.dId.length && out.length < 50; i++) {
        const l = `${m.dName[i]} (${m.dHost[i]})`;
        if (hit(l)) out.push({ id: m.dId[i], label: l });
      }
    } else {
      for (let i = 0; i < m.sId.length && out.length < 50; i++) {
        const l = `${m.dName[m.sDev[i]]} › ${m.sName[i]}`;
        if (hit(l)) out.push({ id: m.sId[i], label: l });
      }
    }
    return out;
  });

  function setKind(k: ObjKind) {
    if (!rule) return;
    rule.kind = k;
    rule.objectId = 0;
    pickQuery = '';
  }
  function toggleStatus(s: string) {
    if (!rule) return;
    rule.statuses = rule.statuses.includes(s) ? rule.statuses.filter((x) => x !== s) : [...rule.statuses, s];
  }

  async function saveRule() {
    if (!rule || busy) return;
    if (!rule.objectId) return toast('Bitte ein Objekt auswählen', 'error');
    if (!rule.statuses.length) return toast('Bitte mindestens einen Status auswählen', 'error');
    if (!rule.target) return toast('Bitte einen Webhook auswählen', 'error');
    const body = {
      statuses: rule.statuses,
      delay_seconds: rule.delay,
      notify_recovery: rule.recovery,
      target_id: rule.target,
      enabled: rule.enabled,
    };
    busy = true;
    try {
      if (rule.id) await api.patch(`/notification-triggers/${rule.id}`, body);
      else await api.post('/notification-triggers', { object_kind: rule.kind, object_id: rule.objectId, ...body });
      toast(rule.id ? 'Regel gespeichert' : 'Regel angelegt');
      rule = null;
      await load();
    } catch (e) {
      fail(e);
    }
    busy = false;
  }
  async function toggleRule(t: Trigger) {
    try {
      await api.patch(`/notification-triggers/${t.id}`, { enabled: !t.enabled });
      await load();
    } catch (e) {
      fail(e);
    }
  }

  // ---- Löschen (Webhook oder Regel) ----
  let del = $state<{ kind: 'webhook'; t: Target } | { kind: 'rule'; t: Trigger } | null>(null);
  async function confirmDelete() {
    if (!del || busy) return;
    busy = true;
    try {
      if (del.kind === 'webhook') await api.del(`/notification-targets/${del.t.id}`);
      else await api.del(`/notification-triggers/${del.t.id}`);
      toast(del.kind === 'webhook' ? `Webhook „${del.t.name}“ gelöscht` : 'Regel gelöscht');
      del = null;
      await load();
    } catch (e) {
      fail(e);
    }
    busy = false;
  }

  const delayLabel = (s: number) => DELAYS.find(([v]) => v === s)?.[1] ?? `${s} s`;
  const sensorLabel = (id: number | null, _rev: number) => {
    if (id === null) return '–';
    const si = model.sIdx.get(id);
    return si === undefined ? `#${id}` : `${model.dName[model.sDev[si]]} › ${model.sName[si]}`;
  };
  const EVENT_LABEL: Record<string, string> = { status_change: 'Statuswechsel', recovery: 'Wieder up', test: 'Test' };

  const PAYLOAD_EXAMPLE = `{
  "event": "status_change",        // oder "recovery", "test"
  "text": "[DOWN] web1 / HTTPS: connection refused",
  "sensor": { "id": 12, "name": "HTTPS", "type": "http" },
  "device": { "id": 3, "name": "web1", "host": "web1.example.com" },
  "old_status": "up",
  "new_status": "down",
  "message": "connection refused",
  "time": "2026-11-28T10:15:00Z"
}`;
</script>

<div class="view">
  <div class="head">
    <h1>Benachrichtigungen</h1>
    <span class="muted">Webhooks bei Statuswechseln</span>
    <span style:flex="1"></span>
    {#if tab === 'webhooks'}
      <button class="primary" onclick={() => editWebhook()}><Icon name="plus" size={15} stroke={2.2} />Neuer Webhook</button>
    {:else if tab === 'rules'}
      <button class="primary" disabled={!targets.length} title={targets.length ? '' : 'Zuerst einen Webhook anlegen'}
        onclick={() => editRule()}><Icon name="plus" size={15} stroke={2.2} />Neue Regel</button>
    {:else}
      <button onclick={loadLog}><Icon name="refresh" size={15} />Aktualisieren</button>
    {/if}
  </div>

  <div class="seg tabs">
    <button class:on={tab === 'webhooks'} onclick={() => (tab = 'webhooks')}>Webhooks ({targets.length})</button>
    <button class:on={tab === 'rules'} onclick={() => (tab = 'rules')}>Regeln ({triggers.length})</button>
    <button class:on={tab === 'log'} onclick={() => (tab = 'log')}>Protokoll</button>
  </div>

  {#if error}<div class="panel empty">Fehler: {error}</div>{/if}

  {#if tab === 'webhooks'}
    <div class="panel list">
      {#each targets as t (t.id)}
        <div class="row wh" class:off={!t.enabled}>
          <span class="ellipsis"><b>{t.name}</b>{#if !t.enabled}<span class="badge">deaktiviert</span>{/if}</span>
          <span class="mono muted ellipsis" title={t.config.url}>{t.config.url}</span>
          <span class="muted">{rulesFor(t.id)} {rulesFor(t.id) === 1 ? 'Regel' : 'Regeln'}</span>
          <span class="act">
            <button class="small" onclick={() => testWebhook(t)} title="Testmeldung senden">Testen</button>
            <button class="small ghost" onclick={() => toggleWebhook(t)}>{t.enabled ? 'Deaktivieren' : 'Aktivieren'}</button>
            <button class="small ghost" onclick={() => editWebhook(t)} aria-label="Bearbeiten"><Icon name="edit" size={14} /></button>
            <button class="small ghost danger" onclick={() => (del = { kind: 'webhook', t })} aria-label="Löschen"><Icon name="trash" size={14} /></button>
          </span>
        </div>
      {:else}
        <div class="empty">Noch keine Webhooks. Lege einen an und erstelle danach eine Regel, wann er ausgelöst wird.</div>
      {/each}
    </div>
    <details class="panel help">
      <summary>Was wird gesendet?</summary>
      <p class="muted">
        Bei jeder Meldung ein <code>POST</code> mit JSON an die URL, mit den eingetragenen Headern (z.B. für ein Token).
        Eine Antwort mit Status 2xx gilt als zugestellt; sonst wird bis zu 8-mal wiederholt (30 s bis 30 min Abstand).
      </p>
      <pre class="mono">{PAYLOAD_EXAMPLE}</pre>
    </details>
  {:else if tab === 'rules'}
    <div class="panel list">
      {#each triggers as t (t.id)}
        <div class="row rule" class:off={!t.enabled}>
          <span class="ellipsis">
            <span class="kind">{KIND_LABEL[t.object_kind]}</span>
            <b title={objectLabel(t.object_kind, t.object_id, live.topoRev)}>{objectLabel(t.object_kind, t.object_id, live.topoRev)}</b>
            {#if !t.enabled}<span class="badge">deaktiviert</span>{/if}
          </span>
          <span class="sts">
            {#each t.statuses as s}<span class="st" style:--c={statusVar(statusCode(s))}>{STATUS_LABEL[statusCode(s)]}</span>{/each}
          </span>
          <span class="muted">{delayLabel(t.delay_seconds)}{t.notify_recovery ? ' · mit Entwarnung' : ''}</span>
          <span class="ellipsis"><Icon name="arrow" size={13} /> {targetName(t.target_id)}</span>
          <span class="act">
            <button class="small ghost" onclick={() => toggleRule(t)}>{t.enabled ? 'Deaktivieren' : 'Aktivieren'}</button>
            <button class="small ghost" onclick={() => editRule(t)} aria-label="Bearbeiten"><Icon name="edit" size={14} /></button>
            <button class="small ghost danger" onclick={() => (del = { kind: 'rule', t })} aria-label="Löschen"><Icon name="trash" size={14} /></button>
          </span>
        </div>
      {:else}
        <div class="empty">
          Noch keine Regeln. Eine Regel auf der Root-Gruppe gilt für alle Sensoren; Regeln vererben sich nach unten.
        </div>
      {/each}
    </div>
    <p class="faint small">
      Keine Meldungen für pausierte Sensoren, Wartungsfenster, bestätigte Probleme und Sensoren, die wegen einer Abhängigkeit
      pausiert sind. Mit Verzögerung wird nur gemeldet, wenn der Status danach noch derselbe ist.
    </p>
  {:else}
    <div class="panel list">
      {#each log as l, i (i)}
        <div class="row logr">
          <span class="muted nowrap">{dateTime(l.time)}</span>
          <span>
            {#if l.success}<span class="ok">zugestellt</span>{:else}<span class="err" title={l.error ?? ''}>Fehler</span>{/if}
          </span>
          <span class="muted">{EVENT_LABEL[l.payload?.event ?? ''] ?? l.payload?.event ?? '–'}</span>
          <span class="ellipsis" title={l.payload?.text ?? ''}>{l.payload?.text ?? sensorLabel(l.sensor_id, live.topoRev)}</span>
          <span class="ellipsis muted">{l.target_name ?? targetName(l.target_id)}</span>
        </div>
        {#if !l.success && l.error}<div class="row errline mono">{l.error}</div>{/if}
      {:else}
        <div class="empty">Noch nichts versendet</div>
      {/each}
    </div>
  {/if}
</div>

{#if wh}
  <Modal title={wh.id ? 'Webhook bearbeiten' : 'Neuer Webhook'} onclose={() => (wh = null)} width={560}>
    <div class="form">
      <label>Name
        <!-- svelte-ignore a11y_autofocus -->
        <input bind:value={wh.name} placeholder="z.B. ops-chat" autofocus />
      </label>
      <label>URL
        <input bind:value={wh.url} class="mono" placeholder="https://…" />
      </label>
      <div class="hdrs">
        <span class="lbl">Header (optional)</span>
        {#each wh.headers as h, i (i)}
          <div class="hdr">
            <input bind:value={h.k} placeholder="Authorization" class="mono" />
            <input bind:value={h.v} placeholder="Bearer …" class="mono" />
            <button class="small ghost" onclick={() => wh!.headers.splice(i, 1)} aria-label="Header entfernen">✕</button>
          </div>
        {/each}
        <button class="small" onclick={() => wh!.headers.push({ k: '', v: '' })}><Icon name="plus" size={13} />Header</button>
      </div>
      <label class="chk"><input type="checkbox" bind:checked={wh.enabled} />Aktiv</label>
    </div>
    {#snippet footer()}
      <button onclick={() => (wh = null)}>Abbrechen</button>
      <button class="primary" disabled={busy || !wh!.name.trim() || !wh!.url.trim()} onclick={saveWebhook}>Speichern</button>
    {/snippet}
  </Modal>
{/if}

{#if rule}
  <Modal title={rule.id ? 'Regel bearbeiten' : 'Neue Regel'} onclose={() => (rule = null)} width={600}>
    <div class="form">
      <div class="fld">
        <span class="lbl">Gilt für</span>
        {#if rule.id}
          <div class="fixed"><span class="kind">{KIND_LABEL[rule.kind]}</span> {objectLabel(rule.kind, rule.objectId, live.topoRev)}</div>
        {:else}
          <div class="seg">
            {#each ['group', 'device', 'sensor'] as const as k (k)}
              <button class:on={rule.kind === k} onclick={() => setKind(k)}>{KIND_LABEL[k]}</button>
            {/each}
          </div>
          <input bind:value={pickQuery} placeholder="Suchen …" />
          <div class="pick">
            {#each matches as o (o.id)}
              <button class="ghost opt" class:on={rule.objectId === o.id} onclick={() => (rule!.objectId = o.id)}>{o.label}</button>
            {:else}
              <div class="muted pad">Keine Treffer</div>
            {/each}
          </div>
          <span class="faint small">Die Regel gilt auch für alles darunter (Geräte und Sensoren einer Gruppe).</span>
        {/if}
      </div>
      <div class="fld">
        <span class="lbl">Melden bei Status</span>
        <div class="checks">
          {#each TRIGGER_STATUSES as s (s)}
            <label class="chk">
              <input type="checkbox" checked={rule.statuses.includes(s)} onchange={() => toggleStatus(s)} />
              <span class="dot" style:background={statusVar(statusCode(s))}></span>{STATUS_LABEL[statusCode(s)]}
            </label>
          {/each}
        </div>
      </div>
      <div class="two">
        <label>Verzögerung
          <select bind:value={rule.delay}>
            {#each DELAYS as [v, l]}<option value={v}>{l}</option>{/each}
            {#if !DELAYS.some(([v]) => v === rule!.delay)}<option value={rule.delay}>{rule.delay} s</option>{/if}
          </select>
        </label>
        <label>Webhook
          <select bind:value={rule.target}>
            {#each targets as t (t.id)}<option value={t.id}>{t.name}{t.enabled ? '' : ' (deaktiviert)'}</option>{/each}
          </select>
        </label>
      </div>
      <label class="chk"><input type="checkbox" bind:checked={rule.recovery} />Entwarnung senden, wenn der Sensor wieder up ist</label>
      <label class="chk"><input type="checkbox" bind:checked={rule.enabled} />Aktiv</label>
    </div>
    {#snippet footer()}
      <button onclick={() => (rule = null)}>Abbrechen</button>
      <button class="primary" disabled={busy} onclick={saveRule}>Speichern</button>
    {/snippet}
  </Modal>
{/if}

{#if del}
  <Modal title={del.kind === 'webhook' ? 'Webhook löschen' : 'Regel löschen'} onclose={() => (del = null)}>
    {#if del.kind === 'webhook'}
      <p>
        Webhook <b>{del.t.name}</b> löschen?
        {#if rulesFor(del.t.id)}<br />Damit werden auch <b>{rulesFor(del.t.id)} {rulesFor(del.t.id) === 1 ? 'Regel' : 'Regeln'}</b> gelöscht, die ihn verwenden.{/if}
      </p>
    {:else}
      <p>Regel für <b>{objectLabel(del.t.object_kind, del.t.object_id, live.topoRev)}</b> → {targetName(del.t.target_id)} löschen?</p>
    {/if}
    {#snippet footer()}
      <button onclick={() => (del = null)}>Abbrechen</button>
      <button class="danger" disabled={busy} onclick={confirmDelete}>Löschen</button>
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
  .tabs {
    align-self: flex-start;
  }
  .list {
    padding: 4px 0;
  }
  .row {
    display: grid;
    gap: 12px;
    align-items: center;
    padding: 9px 16px;
    border-top: 1px solid var(--border);
  }
  .row:first-child {
    border-top: none;
  }
  .row.off {
    opacity: 0.55;
  }
  .wh {
    grid-template-columns: minmax(140px, 1fr) minmax(0, 2fr) 90px auto;
  }
  .rule {
    grid-template-columns: minmax(0, 2fr) minmax(120px, 1fr) 170px minmax(100px, 1fr) auto;
  }
  .logr {
    grid-template-columns: 150px 90px 110px minmax(0, 3fr) minmax(80px, 1fr);
  }
  .errline {
    display: block;
    border-top: none;
    padding-top: 0;
    font-size: 12px;
    color: var(--st-down);
    word-break: break-all;
  }
  .act {
    display: flex;
    gap: 4px;
    justify-content: flex-end;
  }
  .badge,
  .kind {
    font-size: 11px;
    font-weight: 700;
    padding: 1px 7px;
    border-radius: 999px;
    background: var(--hover);
    color: var(--muted);
    margin: 0 6px;
  }
  .kind {
    margin: 0 6px 0 0;
  }
  .sts {
    display: flex;
    flex-wrap: wrap;
    gap: 4px;
  }
  .st {
    font-size: 12px;
    font-weight: 700;
    padding: 1px 8px;
    border-radius: 999px;
    color: var(--c);
    background: color-mix(in srgb, var(--c) 14%, transparent);
  }
  .ok {
    color: var(--st-up);
    font-weight: 700;
  }
  .err {
    color: var(--st-down);
    font-weight: 700;
  }
  .help {
    padding: 10px 16px;
  }
  .help summary {
    cursor: pointer;
    font-weight: 600;
  }
  .help pre {
    margin: 8px 0 0;
    padding: 10px 12px;
    background: var(--panel-2);
    border-radius: var(--radius-sm);
    font-size: 12px;
    overflow-x: auto;
  }
  .small {
    font-size: 12px;
  }
  .form {
    display: grid;
    gap: 14px;
  }
  .form label,
  .fld {
    display: grid;
    gap: 5px;
    color: var(--muted);
  }
  .lbl {
    color: var(--muted);
  }
  .two {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: 12px;
  }
  .chk {
    display: flex !important;
    align-items: center;
    gap: 7px;
    color: var(--text) !important;
  }
  .checks {
    display: flex;
    flex-wrap: wrap;
    gap: 6px 16px;
  }
  .dot {
    width: 9px;
    height: 9px;
    border-radius: 50%;
  }
  .hdrs {
    display: grid;
    gap: 6px;
    justify-items: start;
  }
  .hdr {
    display: grid;
    grid-template-columns: 1fr 1.6fr auto;
    gap: 6px;
    width: 100%;
  }
  .pick {
    max-height: 210px;
    overflow-y: auto;
    border: 1px solid var(--border-strong);
    border-radius: var(--radius-sm);
    padding: 4px;
    display: grid;
  }
  .opt {
    justify-content: flex-start;
    text-align: left;
    font-weight: 500;
    padding: 6px 10px;
  }
  .opt.on {
    background: var(--accent-soft);
    color: var(--accent);
    font-weight: 700;
  }
  .pad {
    padding: 8px 10px;
  }
  .fixed {
    color: var(--text);
    font-weight: 600;
  }
  @media (max-width: 860px) {
    .view {
      padding: 12px 16px 16px;
    }
    .wh,
    .rule,
    .logr {
      grid-template-columns: minmax(0, 1fr) auto;
    }
    .wh > :nth-child(2),
    .wh > :nth-child(3),
    .rule > :nth-child(2),
    .rule > :nth-child(3),
    .rule > :nth-child(4),
    .logr > :nth-child(3),
    .logr > :nth-child(4),
    .logr > :nth-child(5) {
      display: none;
    }
    .two {
      grid-template-columns: 1fr;
    }
  }
</style>
