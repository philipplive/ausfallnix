// Vererbbare Einstellungen: Formularzustand, Vererbung anzeigen, PATCH bauen.
import { api } from './api';
import { model } from './store.svelte';

export const SNMP_KEYS = [
  'version',
  'port',
  'community',
  'username',
  'auth_protocol',
  'auth_password',
  'priv_protocol',
  'priv_password',
  'context',
] as const;
export const SECRET_KEYS = ['community', 'auth_password', 'priv_password'];
export const MASK = '********';

type Json = Record<string, unknown>;

/** Formularzustand: alles als Text, leer = nicht auf dieser Ebene gesetzt */
export interface SettingsForm {
  interval_seconds: string;
  timeout_seconds: string;
  retries: string;
  snmp: Record<string, string>;
}

export function toForm(s: Json | null | undefined): SettingsForm {
  const snmp = (s?.snmp ?? {}) as Json;
  const str = (v: unknown) => (v === undefined || v === null ? '' : String(v));
  return {
    interval_seconds: str(s?.interval_seconds),
    timeout_seconds: str(s?.timeout_seconds),
    retries: str(s?.retries),
    snmp: Object.fromEntries(SNMP_KEYS.map((k) => [k, str(snmp[k])])),
  };
}

function numOrNull(v: string, field: string): number | null {
  const t = v.trim();
  if (!t) return null;
  const n = Number(t);
  if (!Number.isFinite(n) || n < 0 || !Number.isInteger(n)) throw new Error(`${field}: ganze Zahl erwartet`);
  return n;
}

/** Muss zu MIN_INTERVAL_SECS im Backend (src/models.rs) passen */
export const MIN_INTERVAL = 30;

function intervalOrNull(v: string): number | null {
  const n = numOrNull(v, 'Intervall');
  if (n !== null && n < MIN_INTERVAL) throw new Error(`Intervall: mindestens ${MIN_INTERVAL} Sekunden`);
  return n;
}

function snmpObject(f: SettingsForm): Json | null {
  const o: Json = {};
  for (const k of SNMP_KEYS) {
    const v = f.snmp[k].trim();
    if (!v) continue;
    o[k] = k === 'port' ? numOrNull(v, 'SNMP-Port') : v;
  }
  return Object.keys(o).length ? o : null;
}

/** Settings für POST (nur gesetzte Werte) */
export function createPatch(f: SettingsForm): Json | undefined {
  const o: Json = {};
  const i = intervalOrNull(f.interval_seconds);
  const t = numOrNull(f.timeout_seconds, 'Timeout');
  const r = numOrNull(f.retries, 'Wiederholungen');
  if (i !== null) o.interval_seconds = i;
  if (t !== null) o.timeout_seconds = t;
  if (r !== null) o.retries = r;
  const snmp = snmpObject(f);
  if (snmp) o.snmp = snmp;
  return Object.keys(o).length ? o : undefined;
}

/** Settings für PATCH: nur Änderungen; geleerte Felder werden mit null entfernt */
export function updatePatch(orig: SettingsForm, f: SettingsForm): Json | undefined {
  const o: Json = {};
  for (const k of ['interval_seconds', 'timeout_seconds', 'retries'] as const) {
    if (f[k].trim() !== orig[k].trim()) o[k] = k === 'interval_seconds' ? intervalOrNull(f[k]) : numOrNull(f[k], k);
  }
  if (SNMP_KEYS.some((k) => f.snmp[k].trim() !== orig.snmp[k].trim())) o.snmp = snmpObject(f);
  return Object.keys(o).length ? o : undefined;
}

export interface Inherited {
  value: string;
  from: string;
}
/** Effektive Werte der übergeordneten Ebenen: Schlüssel → Wert + Herkunft */
export type InheritedMap = Record<string, Inherited>;

const DEFAULTS: InheritedMap = {
  interval_seconds: { value: '60', from: 'Standard' },
  timeout_seconds: { value: '20', from: 'Standard' },
  retries: { value: '1', from: 'Standard' },
  'snmp.version': { value: '2c', from: 'Standard' },
  'snmp.port': { value: '161', from: 'Standard' },
  'snmp.community': { value: 'public', from: 'Standard' },
  'snmp.auth_protocol': { value: 'sha1', from: 'Standard' },
  'snmp.priv_protocol': { value: 'aes128', from: 'Standard' },
};

/**
 * Lädt die Settings aller übergeordneten Ebenen (Root zuerst) und berechnet,
 * was ein Objekt unterhalb davon erben würde.
 * `groupIdx`: Gruppe, in der das Objekt liegt (bzw. Elterngruppe); `deviceId` optional (für Sensoren).
 */
/** Muss zu type_default_interval im Backend (src/models.rs) passen */
const TYPE_INTERVAL: Record<string, number> = { ssl_cert: 86400 };

export async function loadInherited(groupIdx: number, deviceId?: number, sensorType?: string): Promise<InheritedMap> {
  const m = model;
  const levels: { path: string; label: string }[] = [];
  if (groupIdx >= 0) for (const g of m.groupPath(groupIdx)) levels.push({ path: `/groups/${m.gId[g]}`, label: `Gruppe „${m.gName[g]}“` });
  if (deviceId) {
    const di = m.dIdx.get(deviceId);
    levels.push({ path: `/devices/${deviceId}`, label: `Gerät „${di !== undefined ? m.dName[di] : deviceId}“` });
  }
  const all = await Promise.all(levels.map((l) => api.get<{ settings: Json }>(l.path).then((r) => r.settings ?? {})));
  const out: InheritedMap = { ...DEFAULTS };
  all.forEach((s, n) => {
    const from = levels[n].label;
    for (const k of ['interval_seconds', 'timeout_seconds', 'retries'])
      if (s[k] !== undefined && s[k] !== null) out[k] = { value: String(s[k]), from };
    const snmp = (s.snmp ?? {}) as Json;
    for (const k of SNMP_KEYS) if (snmp[k] !== undefined && snmp[k] !== null) out['snmp.' + k] = { value: String(snmp[k]), from };
  });
  const ti = sensorType ? TYPE_INTERVAL[sensorType] : undefined;
  if (ti) out.interval_seconds = { value: String(ti), from: 'Standard für diesen Sensortyp' };
  return out;
}
