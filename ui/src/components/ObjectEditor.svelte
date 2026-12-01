<script lang="ts">
  // Anlegen und Bearbeiten von Gruppen, Geräten und Sensoren (inkl. Einstellungen, Tags, Sensor-Config).
  import { api, kindPath, type Kind } from '../lib/api';
  import { model, refreshSoon, waitFor } from '../lib/store.svelte';
  import { go } from '../lib/router.svelte';
  import { toast } from '../lib/toast.svelte';
  import { catalog, loadCatalog, typeLabel } from '../lib/catalog.svelte';
  import {
    createPatch,
    loadInherited,
    toForm,
    updatePatch,
    type InheritedMap,
    type SettingsForm,
  } from '../lib/settings';
  import { onMount } from 'svelte';
  import Modal from './Modal.svelte';
  import SettingsFields from './SettingsFields.svelte';

  let {
    kind,
    id = 0,
    parent = 0,
    onclose,
  }: {
    kind: Kind;
    /** Bearbeiten: ID des Objekts; 0 = neu anlegen */
    id?: number;
    /** Neu: Gruppe (für Gruppe/Gerät) bzw. Gerät (für Sensor) */
    parent?: number;
    onclose: () => void;
  } = $props();

  const isNew = $derived(!id);
  const KIND_LABEL = { group: 'Gruppe', device: 'Gerät', sensor: 'Sensor' };

  // Formularzustand
  let name = $state('');
  let host = $state('');
  let groupId = $state(0);
  let parentId = $state(0);
  let deviceId = $state(0);
  let masterId = $state(0);
  let sensorType = $state('');
  let priority = $state(3);
  let tags = $state('');
  let addPing = $state(true);
  let pingMaster = $state(true);
  let cfg = $state<Record<string, string>>({});
  let settings = $state<SettingsForm>(toForm({}));

  // Ausgangswerte (zum Erkennen von Änderungen)
  let orig = $state<Record<string, unknown>>({});
  let origSettings: SettingsForm = toForm({});
  let origTags = '';
  let origConfig: Record<string, unknown> = {};

  let inherited = $state<InheritedMap | null>(null);
  let loaded = $state(false);
  let busy = $state(false);
  let error = $state('');

  // Konfigurationsfelder: Typen nach Schlüssel
  const NUM_KEYS = new Set(['count', 'port', 'if_index', 'max_age_seconds']);
  const JSON_KEYS = new Set(['headers', 'expected_status', 'channels']);
  const isBool = (desc: string) => /Standard (true|false)/.test(desc);
  const defaultTrue = (desc: string) => /Standard true/.test(desc);
  // Feste Auswahl, z.B. "none|starttls|tls (Standard none)"
  const choices = (desc: string): string[] | null => {
    const m = desc.match(/^([a-z0-9_]+(?:\|[a-z0-9_]+)+)\b/);
    return m && !desc.startsWith('GET') ? m[1].split('|') : null;
  };
  const choiceDefault = (desc: string) => desc.match(/Standard ([a-z0-9_]+)/)?.[1] ?? '';

  const typeInfo = $derived(catalog.types.find((t) => t.type === sensorType));

  function showVal(v: unknown): string {
    if (v === undefined || v === null) return '';
    return typeof v === 'string' ? v : JSON.stringify(v);
  }
  function parseVal(key: string, desc: string, raw: string): unknown {
    const t = raw.trim();
    if (!t) return undefined;
    if (isBool(desc)) return t === 'true';
    if (NUM_KEYS.has(key)) {
      const n = Number(t);
      if (!Number.isFinite(n)) throw new Error(`${key}: Zahl erwartet`);
      return n;
    }
    if (JSON_KEYS.has(key) || t.startsWith('[') || t.startsWith('{')) {
      try {
        return JSON.parse(t);
      } catch {
        if (JSON_KEYS.has(key)) throw new Error(`${key}: ungültiges JSON`);
      }
    }
    return t;
  }
  function buildConfig(): Record<string, unknown> {
    const out: Record<string, unknown> = { ...origConfig };
    for (const [k, desc] of Object.entries(typeInfo?.config ?? {})) {
      const v = parseVal(k, desc, cfg[k] ?? '');
      if (v === undefined) delete out[k];
      else out[k] = v;
    }
    return out;
  }

  // Gruppenauswahl (eingerückt). Beim Verschieben einer Gruppe: sich selbst und Nachfahren ausschliessen.
  const groupOptions = $derived.by(() => {
    const m = model;
    const out: { id: number; label: string }[] = [];
    const self = kind === 'group' && id ? m.gIdx.get(id) : undefined;
    const walk = (g: number, depth: number) => {
      if (g === self) return;
      out.push({ id: m.gId[g], label: '  '.repeat(depth) + m.gName[g] });
      for (const c of m.gChildren[g]) walk(c, depth + 1);
    };
    if (m.gId.length) walk(m.root, 0);
    return out;
  });
  const deviceSensors = $derived.by(() => {
    const di = model.dIdx.get(id);
    return di === undefined ? [] : model.dSensors[di].map((s) => ({ id: model.sId[s], name: model.sName[s] }));
  });

  // Laden (einmalig beim Öffnen)
  onMount(() => {
    loadCatalog().catch((e) => (error = String(e)));
    const m = model;
    if (isNew) {
      loaded = true;
      if (kind === 'sensor') deviceId = parent;
      else if (kind === 'device') groupId = parent || m.gId[m.root];
      else parentId = parent || m.gId[m.root];
      const gi =
        kind === 'sensor' ? m.dGroup[m.dIdx.get(parent) ?? -1] ?? -1 : (m.gIdx.get(kind === 'device' ? groupId : parentId) ?? -1);
      loadInherited(gi, kind === 'sensor' ? parent : undefined).then((x) => (inherited = x)).catch(() => {});
      return;
    }
    (async () => {
      const [o, t] = await Promise.all([
        api.get<Record<string, any>>(`/${kindPath(kind)}/${id}`),
        api.get<string[]>(`/${kindPath(kind)}/${id}/tags`),
      ]);
      orig = o;
      name = o.name;
      settings = toForm(o.settings);
      origSettings = toForm(o.settings);
      tags = origTags = t.join(', ');
      let gi = -1;
      if (kind === 'group') {
        parentId = o.parent_id ?? 0;
        gi = m.gIdx.get(parentId) ?? -1;
      } else if (kind === 'device') {
        host = o.host;
        groupId = o.group_id;
        masterId = o.master_sensor_id ?? 0;
        gi = m.gIdx.get(groupId) ?? -1;
      } else {
        sensorType = o.sensor_type;
        priority = o.priority;
        deviceId = o.device_id;
        origConfig = o.config ?? {};
        cfg = Object.fromEntries(Object.entries(origConfig).map(([k, v]) => [k, showVal(v)]));
        gi = m.dGroup[m.dIdx.get(deviceId) ?? -1] ?? -1;
      }
      loaded = true;
      inherited = await loadInherited(gi, kind === 'sensor' ? deviceId : undefined, kind === 'sensor' ? sensorType : undefined);
    })().catch((e) => (error = e instanceof Error ? e.message : String(e)));
  });

  // Neuer Sensor: Typ-Standardintervall in der Vererbungsanzeige berücksichtigen
  $effect(() => {
    if (!isNew || kind !== 'sensor' || !sensorType) return;
    const t = sensorType;
    const gi = model.dGroup[model.dIdx.get(parent) ?? -1] ?? -1;
    loadInherited(gi, parent, t).then((x) => t === sensorType && (inherited = x)).catch(() => {});
  });

  // Neuer Sensor: Name aus Typ vorschlagen
  let nameTouched = false;
  $effect(() => {
    if (isNew && kind === 'sensor' && sensorType && !nameTouched) name = typeLabel(sensorType);
  });

  const parseTags = (s: string) => [...new Set(s.split(/[,\s]+/).map((t) => t.trim()).filter(Boolean))];

  async function save() {
    error = '';
    busy = true;
    try {
      if (!name.trim()) throw new Error('Name fehlt');
      let newId = id;
      if (isNew) {
        const s = createPatch(settings);
        if (kind === 'group') {
          newId = (await api.post<{ id: number }>('/groups', { parent_id: parentId, name: name.trim(), settings: s })).id;
        } else if (kind === 'device') {
          if (!host.trim()) throw new Error('Host fehlt');
          newId = (await api.post<{ id: number }>('/devices', { group_id: groupId, name: name.trim(), host: host.trim(), settings: s })).id;
          if (addPing) {
            const p = await api.post<{ id: number }>('/sensors', { device_id: newId, name: 'Ping', sensor_type: 'ping' });
            if (pingMaster) await api.patch(`/devices/${newId}`, { master_sensor_id: p.id });
          }
        } else {
          if (!sensorType) throw new Error('Sensortyp wählen');
          newId = (
            await api.post<{ id: number }>('/sensors', {
              device_id: deviceId,
              name: name.trim(),
              sensor_type: sensorType,
              config: buildConfig(),
              settings: s,
              priority,
            })
          ).id;
        }
      } else {
        const body: Record<string, unknown> = {};
        if (name.trim() !== orig.name) body.name = name.trim();
        const s = updatePatch(origSettings, settings);
        if (s) body.settings = s;
        if (kind === 'group' && parentId !== (orig.parent_id ?? 0) && orig.parent_id !== null) body.parent_id = parentId;
        if (kind === 'device') {
          if (host.trim() !== orig.host) body.host = host.trim();
          if (groupId !== orig.group_id) body.group_id = groupId;
          if (masterId !== (orig.master_sensor_id ?? 0)) body.master_sensor_id = masterId || null;
        }
        if (kind === 'sensor') {
          const c = buildConfig();
          if (JSON.stringify(c) !== JSON.stringify(origConfig)) body.config = c;
          if (priority !== orig.priority) body.priority = priority;
        }
        if (Object.keys(body).length) await api.patch(`/${kindPath(kind)}/${id}`, body);
      }
      const t = parseTags(tags);
      if (t.join(',') !== parseTags(origTags).join(',')) await api.put(`/${kindPath(kind)}/${newId}/tags`, t);

      if (isNew) {
        // Werte sichern: nach onclose() ist die Komponente entfernt
        const k = kind;
        toast(`${KIND_LABEL[k]} „${name.trim()}“ angelegt`);
        onclose();
        if (await waitFor(k, newId)) go(`${k}/${newId}`);
      } else {
        toast('Gespeichert');
        refreshSoon();
        onclose();
      }
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      busy = false;
    }
  }

  const deviceName = $derived(deviceId ? (model.dName[model.dIdx.get(deviceId) ?? -1] ?? `#${deviceId}`) : '');
</script>

<Modal title={isNew ? `${KIND_LABEL[kind]} anlegen` : `${KIND_LABEL[kind]} bearbeiten`} {onclose} width={640}>
  {#if !loaded}
    <div class="empty">Lade …</div>
  {:else}
    <form class="form" onsubmit={(e) => { e.preventDefault(); save(); }}>
      {#if kind === 'sensor'}
        <div class="row2">
          <label>Gerät<input value={deviceName} disabled /></label>
          <label>Typ
            {#if isNew}
              <select bind:value={sensorType} required>
                <option value="" disabled>– wählen –</option>
                {#each catalog.types as t}<option value={t.type}>{typeLabel(t.type)}</option>{/each}
              </select>
            {:else}
              <input value={typeLabel(sensorType)} disabled />
            {/if}
          </label>
        </div>
        {#if typeInfo}<p class="faint desc">{typeInfo.description}</p>{/if}
      {/if}

      <div class="row2">
        <label>Name
          <!-- svelte-ignore a11y_autofocus -->
          <input bind:value={name} oninput={() => (nameTouched = true)} required autofocus={isNew && kind !== 'sensor'} />
        </label>
        {#if kind === 'device'}
          <label>Host (IP oder FQDN)<input bind:value={host} required placeholder="z.B. 192.0.2.10" /></label>
        {:else if kind === 'sensor'}
          <label>Priorität
            <select bind:value={priority}>
              {#each [5, 4, 3, 2, 1] as p}<option value={p}>{'★'.repeat(p)}{'☆'.repeat(5 - p)}</option>{/each}
            </select>
          </label>
        {:else if !isNew && orig.parent_id === null}
          <label>Übergeordnete Gruppe<input value="– (Root)" disabled /></label>
        {:else}
          <label>Übergeordnete Gruppe
            <select bind:value={parentId}>
              {#each groupOptions as g (g.id)}<option value={g.id}>{g.label}</option>{/each}
            </select>
          </label>
        {/if}
      </div>

      {#if kind === 'device'}
        <div class="row2">
          <label>Gruppe
            <select bind:value={groupId}>
              {#each groupOptions as g (g.id)}<option value={g.id}>{g.label}</option>{/each}
            </select>
          </label>
          {#if isNew}
            <div class="checks">
              <label class="check"><input type="checkbox" bind:checked={addPing} /> Ping-Sensor anlegen</label>
              <label class="check" title="Ist der Ping down, werden alle anderen Sensoren des Geräts pausiert. Nicht verwenden, wenn der Host keine Pings beantwortet.">
                <input type="checkbox" bind:checked={pingMaster} disabled={!addPing} /> als Master-Sensor (Host muss Ping beantworten)
              </label>
            </div>
          {:else}
            <label title="Ist der Master-Sensor down, werden alle anderen Sensoren des Geräts pausiert">Master-Sensor
              <select bind:value={masterId}>
                <option value={0}>– keiner –</option>
                {#each deviceSensors as s (s.id)}<option value={s.id}>{s.name}</option>{/each}
              </select>
            </label>
          {/if}
        </div>
      {/if}

      {#if kind === 'sensor' && typeInfo && Object.keys(typeInfo.config).length}
        <fieldset>
          <legend>Konfiguration <span class="faint">– <code>{'{host}'}</code> wird durch den Host des Geräts ersetzt</span></legend>
          <div class="cfg">
            {#each Object.entries(typeInfo.config) as [k, desc] (k)}
              <label>
                <span class="mono">{k}</span>
                {#if isBool(desc)}
                  <select bind:value={cfg[k]}>
                    <option value="">Standard ({defaultTrue(desc) ? 'ja' : 'nein'})</option>
                    <option value="true">ja</option>
                    <option value="false">nein</option>
                  </select>
                {:else if choices(desc)}
                  <select bind:value={cfg[k]}>
                    <option value="">Standard ({choiceDefault(desc)})</option>
                    {#each choices(desc) ?? [] as c}<option value={c}>{c}</option>{/each}
                  </select>
                {:else if k === 'password'}
                  <input bind:value={cfg[k]} type="password" autocomplete="new-password"
                    placeholder={isNew ? desc : 'unverändert lassen = bisheriges Passwort'} />
                {:else if k === 'channels' || k === 'headers' || k === 'body'}
                  <textarea bind:value={cfg[k]} rows="3" class="mono" placeholder={desc}></textarea>
                {:else}
                  <input bind:value={cfg[k]} placeholder={desc} />
                {/if}
              </label>
            {/each}
          </div>
        </fieldset>
      {/if}

      <label>Tags <span class="faint">(durch Komma oder Leerzeichen getrennt)</span>
        <input bind:value={tags} placeholder="z.B. prod, web" />
      </label>

      <SettingsFields bind:form={settings} {inherited} />

      {#if error}<div class="error">{error}</div>{/if}
      <button type="submit" hidden aria-hidden="true"></button>
    </form>
  {/if}
  {#snippet footer()}
    <button onclick={onclose}>Abbrechen</button>
    <button class="primary" disabled={busy || !loaded} onclick={save}>{isNew ? 'Anlegen' : 'Speichern'}</button>
  {/snippet}
</Modal>

<style>
  .form {
    display: grid;
    gap: 12px;
  }
  .row2 {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: 12px;
  }
  label {
    display: grid;
    gap: 3px;
    color: var(--muted);
    font-size: 12px;
    align-content: start;
  }
  label input,
  label select,
  label textarea {
    width: 100%;
    font-size: 13px;
    color: var(--text);
  }
  .check {
    display: flex;
    align-items: center;
    gap: 6px;
    align-self: end;
    padding-bottom: 6px;
  }
  .checks {
    display: grid;
    gap: 2px;
    align-self: end;
  }
  .checks .check {
    padding-bottom: 0;
  }
  .check input {
    width: auto;
  }
  .desc {
    margin: -6px 0 0;
    font-size: 12px;
  }
  fieldset {
    border: 1px solid var(--border);
    border-radius: var(--radius);
    padding: 10px 12px 12px;
    margin: 0;
  }
  legend {
    padding: 0 4px;
    font-weight: 600;
  }
  legend .faint {
    font-weight: 400;
    font-size: 12px;
  }
  .cfg {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: 10px;
  }
  .error {
    color: var(--st-down);
    background: color-mix(in srgb, var(--st-down) 10%, transparent);
    padding: 8px 10px;
    border-radius: 5px;
  }
</style>
