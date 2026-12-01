// Zentrales Datenmodell: Snapshot aus /ui/api/snapshot + Live-Deltas per SSE.
//
// Performance: Die Daten liegen in einfachen (typisierten) Arrays ausserhalb von Sveltes Reaktivität.
// Reaktiv sind nur Zähler (`live.rev`, `live.topoRev`); Komponenten lesen sie und holen sich dann
// die benötigten Werte aus `model`. So kostet ein Update von 10'000 Sensoren keine 10'000 Proxies.

import { api, BASE, notifyUnauthorized } from './api';
import { NUM_STATUS, S_UNKNOWN } from './status';

interface Snapshot {
  seq: number;
  version: string;
  now: number;
  groups: { id: number[]; parent: (number | null)[]; name: string[]; paused: boolean[] };
  devices: { id: number[]; group: number[]; name: string[]; host: string[]; paused: boolean[] };
  sensors: {
    id: number[];
    device: number[];
    name: string[];
    type: string[];
    priority: number[];
    interval: number[];
    unit: (string | null)[];
    /** Sensor selbst pausiert (nicht geerbt) */
    paused: boolean[];
    status: number[];
    since: (number | null)[];
    checked: (number | null)[];
    message: (string | null)[];
    value: (number | null)[];
  };
}

export class Model {
  version = '';
  root = 0;
  // Gruppen
  gId: number[] = [];
  gParent = new Int32Array(0);
  gName: string[] = [];
  gPaused: boolean[] = [];
  gChildren: number[][] = [];
  gDevices: number[][] = [];
  gDepth = new Int32Array(0);
  gIdx = new Map<number, number>();
  // Geräte
  dId: number[] = [];
  dGroup = new Int32Array(0);
  dName: string[] = [];
  dHost: string[] = [];
  dPaused: boolean[] = [];
  dSensors: number[][] = [];
  dIdx = new Map<number, number>();
  // Sensoren
  sId: number[] = [];
  sDev = new Int32Array(0);
  sName: string[] = [];
  sType: string[] = [];
  sPrio = new Uint8Array(0);
  sInterval = new Uint32Array(0);
  sUnit: (string | null)[] = [];
  sPaused: boolean[] = [];
  sStatus = new Uint8Array(0);
  sSince = new Float64Array(0);
  sChecked = new Float64Array(0);
  sMsg: (string | null)[] = [];
  sValue = new Float64Array(0);
  sIdx = new Map<number, number>();
  /** Suchtext (klein): "sensor gerät host" */
  sSearch: string[] = [];
  /** Sensor-Indizes in Baumreihenfolge (für die Kachelkarte) */
  order = new Int32Array(0);
  /** Statuszähler: [idx * NUM_STATUS + status] */
  gCounts = new Uint32Array(0);
  dCounts = new Uint32Array(0);
  total = new Uint32Array(NUM_STATUS);
  types: string[] = [];

  get nSensors() {
    return this.sId.length;
  }

  /** Pfad Root → Gruppe (Gruppen-Indizes) */
  groupPath(gi: number): number[] {
    const p: number[] = [];
    for (let g = gi; g >= 0; g = this.gParent[g]) p.unshift(g);
    return p;
  }

  /** Alle Sensor-Indizes unterhalb einer Gruppe (rekursiv) */
  sensorsOfGroup(gi: number): number[] {
    const out: number[] = [];
    const walk = (g: number) => {
      for (const d of this.gDevices[g]) for (const s of this.dSensors[d]) out.push(s);
      for (const c of this.gChildren[g]) walk(c);
    };
    walk(gi);
    return out;
  }

  static from(snap: Snapshot): Model {
    const m = new Model();
    m.version = snap.version;
    const G = snap.groups.id.length,
      D = snap.devices.id.length,
      S = snap.sensors.id.length;

    m.gId = snap.groups.id;
    m.gName = snap.groups.name;
    m.gPaused = snap.groups.paused;
    m.gId.forEach((id, i) => m.gIdx.set(id, i));
    m.gParent = new Int32Array(G);
    m.gChildren = Array.from({ length: G }, () => []);
    m.gDevices = Array.from({ length: G }, () => []);
    for (let i = 0; i < G; i++) {
      const p = snap.groups.parent[i];
      const pi = p === null ? -1 : (m.gIdx.get(p) ?? -1);
      m.gParent[i] = pi;
      if (pi >= 0) m.gChildren[pi].push(i);
      else if (p === null) m.root = i;
    }
    m.gDepth = new Int32Array(G);
    for (let i = 0; i < G; i++) {
      let d = 0;
      for (let g = m.gParent[i]; g >= 0 && d < 64; g = m.gParent[g]) d++;
      m.gDepth[i] = d;
    }

    m.dId = snap.devices.id;
    m.dName = snap.devices.name;
    m.dHost = snap.devices.host;
    m.dPaused = snap.devices.paused;
    m.dId.forEach((id, i) => m.dIdx.set(id, i));
    m.dGroup = new Int32Array(D);
    m.dSensors = Array.from({ length: D }, () => []);
    for (let i = 0; i < D; i++) {
      const gi = m.gIdx.get(snap.devices.group[i]) ?? m.root;
      m.dGroup[i] = gi;
      m.gDevices[gi].push(i);
    }

    const s = snap.sensors;
    m.sId = s.id;
    m.sName = s.name;
    m.sType = s.type;
    m.sUnit = s.unit;
    m.sPaused = s.paused;
    m.sMsg = s.message;
    m.sDev = new Int32Array(S);
    m.sPrio = Uint8Array.from(s.priority);
    m.sInterval = Uint32Array.from(s.interval);
    m.sStatus = Uint8Array.from(s.status);
    m.sSince = Float64Array.from(s.since, (x) => x ?? 0);
    m.sChecked = Float64Array.from(s.checked, (x) => x ?? 0);
    m.sValue = Float64Array.from(s.value, (x) => (typeof x === 'number' ? x : NaN));
    m.sSearch = new Array(S);
    const types = new Set<string>();
    for (let i = 0; i < S; i++) {
      m.sIdx.set(s.id[i], i);
      const di = m.dIdx.get(s.device[i]) ?? -1;
      m.sDev[i] = di;
      if (di >= 0) m.dSensors[di].push(i);
      m.sSearch[i] = `${s.name[i]} ${di >= 0 ? m.dName[di] + ' ' + m.dHost[di] : ''}`.toLowerCase();
      types.add(s.type[i]);
    }
    m.types = [...types].sort();

    // Natürliche Sortierung (web2 < web11 < web101) für Baum und Listen
    const coll = new Intl.Collator('de', { numeric: true, sensitivity: 'base' });
    for (const c of m.gChildren) c.sort((a, b) => coll.compare(m.gName[a], m.gName[b]));
    for (const c of m.gDevices) c.sort((a, b) => coll.compare(m.dName[a], m.dName[b]));
    for (const c of m.dSensors) c.sort((a, b) => coll.compare(m.sName[a], m.sName[b]));

    // Zähler
    m.dCounts = new Uint32Array(D * NUM_STATUS);
    m.gCounts = new Uint32Array(G * NUM_STATUS);
    for (let i = 0; i < S; i++) m.count(i, m.sStatus[i], 1);

    // Baumreihenfolge
    const order: number[] = [];
    const walk = (g: number) => {
      for (const c of m.gChildren[g]) walk(c);
      for (const d of m.gDevices[g]) for (const si of m.dSensors[d]) order.push(si);
    };
    if (G > 0) walk(m.root);
    m.order = Int32Array.from(order);
    return m;
  }

  /** Zähler für Sensor i und Status st um delta ändern (Gerät, alle Gruppen bis Root, Total) */
  count(i: number, st: number, delta: number) {
    this.total[st] += delta;
    const di = this.sDev[i];
    if (di < 0) return;
    this.dCounts[di * NUM_STATUS + st] += delta;
    for (let g = this.dGroup[di]; g >= 0; g = this.gParent[g]) this.gCounts[g * NUM_STATUS + st] += delta;
  }
}

export interface Change {
  time: number;
  id: number;
  old: number;
  new: number;
  message: string | null;
}

export const live = $state({
  /** erhöht sich bei jedem Delta-Paket */
  rev: 0,
  /** erhöht sich bei jedem neuen Snapshot (Struktur) */
  topoRev: 0,
  connected: false,
  loading: true,
  error: null as string | null,
  /** Unix-Sekunden, tickt jede Sekunde (für "seit"-Anzeigen) */
  now: Math.floor(Date.now() / 1000),
});

export let model = new Model();

/**
 * Modell lesen und dabei von `live.rev`/`live.topoRev` abhängen. In Templates jeden Zugriff
 * über `M()` machen, damit der Ausdruck bei Live-Updates neu ausgewertet wird.
 */
export function M(): Model {
  live.rev;
  live.topoRev;
  return model;
}
/** Letzte Statuswechsel (neueste zuerst), live ergänzt */
export const recent: Change[] = [];
const MAX_RECENT = 200;

type Listener = (changed: number[]) => void;
const listeners = new Set<Listener>();
/** Wird nach jedem Delta mit den geänderten Sensor-Indizes aufgerufen */
export function onDelta(fn: Listener) {
  listeners.add(fn);
  return () => listeners.delete(fn);
}

let snapSeq = -1;
let loadingSnap: Promise<void> | null = null;
let buffered: { seq: number; s: unknown[][] }[] = [];
/** Während eines laufenden Ladevorgangs kam eine weitere Anforderung (z.B. geänderte Topologie) */
let reloadAgain = false;

async function loadSnapshot() {
  if (loadingSnap) {
    // Der laufende Abruf kann noch den alten Stand liefern: danach noch einmal laden
    reloadAgain = true;
    return loadingSnap;
  }
  loadingSnap = (async () => {
    try {
      const t0 = performance.now();
      const res = await fetch(BASE + '/snapshot');
      if (res.status === 401) {
        notifyUnauthorized();
        return;
      }
      if (!res.ok) throw new Error(`Snapshot: HTTP ${res.status}`);
      const snap: Snapshot = await res.json();
      model = Model.from(snap);
      snapSeq = snap.seq;
      const pend = buffered.filter((b) => b.seq > snapSeq);
      buffered = [];
      for (const b of pend) applyDelta(b.s, false);
      live.error = null;
      live.topoRev++;
      live.rev++;
      console.debug(`snapshot: ${model.nSensors} Sensoren in ${Math.round(performance.now() - t0)} ms`);
    } catch (e) {
      live.error = String(e);
      scheduleReload(5000);
    } finally {
      live.loading = false;
      loadingSnap = null;
      if (reloadAgain) {
        reloadAgain = false;
        scheduleReload(0);
      }
    }
  })();
  return loadingSnap;
}

function applyDelta(items: unknown[][], notify = true) {
  const m = model;
  const changed: number[] = [];
  const now = Math.floor(Date.now() / 1000);
  for (const it of items) {
    const [id, st, since, checked, msg, val] = it as [number, number, number, number | null, string | null, number | null];
    const i = m.sIdx.get(id);
    if (i === undefined) continue; // neuer Sensor: kommt mit dem nächsten Snapshot
    const old = m.sStatus[i];
    if (old !== st) {
      m.count(i, old, -1);
      m.count(i, st, 1);
      m.sStatus[i] = st;
      recent.unshift({ time: since || now, id, old, new: st, message: msg });
    }
    m.sSince[i] = since ?? 0;
    m.sChecked[i] = checked ?? 0;
    m.sMsg[i] = msg;
    m.sValue[i] = typeof val === 'number' ? val : NaN;
    changed.push(i);
  }
  if (recent.length > MAX_RECENT) recent.length = MAX_RECENT;
  if (notify) {
    for (const l of listeners) l(changed);
    live.rev++;
  }
}

let reloadTimer: ReturnType<typeof setTimeout> | undefined;
function scheduleReload(ms = 300) {
  clearTimeout(reloadTimer);
  reloadTimer = setTimeout(loadSnapshot, ms);
}

/** Nach eigenen Änderungen (anlegen, löschen, umbenennen) schnell neu laden */
export function refreshSoon() {
  scheduleReload(800);
}

/**
 * Wartet, bis ein neu angelegtes Objekt im Modell ist (Engine lädt entprellt neu,
 * danach kommt der Snapshot). Gibt false zurück, wenn es nach `ms` noch fehlt.
 */
export async function waitFor(kind: 'group' | 'device' | 'sensor', id: number, ms = 8000): Promise<boolean> {
  const has = () => (kind === 'group' ? model.gIdx : kind === 'device' ? model.dIdx : model.sIdx).has(id);
  const end = Date.now() + ms;
  while (!has() && Date.now() < end) {
    await new Promise((r) => setTimeout(r, 400));
    if (!has()) await loadSnapshot();
  }
  return has();
}

export function start() {
  setInterval(() => (live.now = Math.floor(Date.now() / 1000)), 1000);

  api
    .get<{ time: string; sensor_id: number; old: string; new: string; message: string | null }[]>('/changes?limit=100')
    .then((rows) => {
      const names = ['unknown', 'up', 'warning', 'down', 'down_ack', 'paused', 'unusual'];
      const code = (s: string) => Math.max(0, names.indexOf(s));
      for (const r of rows)
        recent.push({ time: Date.parse(r.time) / 1000, id: r.sensor_id, old: code(r.old), new: code(r.new), message: r.message });
      live.rev++;
    })
    .catch(() => {});

  connect();
}

function connect() {
  const es = new EventSource(BASE + '/events');
  es.onopen = () => {
    live.connected = true;
    // Erst abonnieren, dann Snapshot laden: so geht keine Änderung verloren
    loadSnapshot();
  };
  es.onerror = () => {
    live.connected = false;
    // Netzwerkfehler: Der Browser verbindet selbst neu. Bei einer Fehlerantwort (401, 502 …) gibt er auf:
    // dann prüfen, ob die Session noch gilt (401 zeigt das Login), sonst später neu verbinden.
    if (es.readyState !== EventSource.CLOSED) return;
    setTimeout(() => {
      api.get('/session').then(connect, (e) => {
        if (!(e && e.status === 401)) setTimeout(connect, 5000);
      });
    }, 2000);
  };
  es.onmessage = (ev) => {
    const msg = JSON.parse(ev.data);
    switch (msg.type) {
      case 'delta':
        if (loadingSnap) buffered.push({ seq: msg.seq, s: msg.s });
        else if (msg.seq > snapSeq) applyDelta(msg.s);
        break;
      case 'topology':
        if (msg.version !== model.version) scheduleReload();
        break;
      case 'resync':
        scheduleReload(0);
        break;
    }
  };
}

export const emptyCounts = () => new Uint32Array(NUM_STATUS);
export { S_UNKNOWN };
