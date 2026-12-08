// Aktionen auf Objekten (einzeln und als Massenaktion)
import { api, kindPath, type Kind } from './api';
import { refreshSoon } from './store.svelte';
import { toast } from './toast.svelte';

/** Führt fn für alle ids aus (max. 8 parallel) und meldet das Ergebnis gesammelt */
export async function bulk(ids: number[], fn: (id: number) => Promise<unknown>, label: string) {
  let ok = 0;
  const errors: string[] = [];
  let next = 0;
  const worker = async () => {
    while (next < ids.length) {
      const id = ids[next++];
      try {
        await fn(id);
        ok++;
      } catch (e) {
        errors.push(`#${id}: ${e instanceof Error ? e.message : e}`);
      }
    }
  };
  await Promise.all(Array.from({ length: Math.min(8, ids.length) }, worker));
  if (errors.length) toast(`${label}: ${ok} ok, ${errors.length} Fehler – ${errors[0]}`, 'error');
  else toast(ids.length === 1 ? `${label}: erledigt` : `${label}: ${ok} Objekte`);
}

export const pause = (kind: Kind, ids: number[], reason: string, duration_seconds?: number) =>
  bulk(ids, (id) => api.post(`/${kindPath(kind)}/${id}/pause`, { reason: reason || undefined, duration_seconds }), 'Pausiert').then(
    refreshSoon,
  );

export const resume = (kind: Kind, ids: number[]) =>
  bulk(ids, (id) => api.post(`/${kindPath(kind)}/${id}/resume`), 'Fortgesetzt').then(refreshSoon);

export const acknowledge = (ids: number[], message: string) =>
  bulk(ids, (id) => api.post(`/sensors/${id}/acknowledge`, { message: message || undefined }), 'Bestätigt');

export const checkNow = (ids: number[]) => bulk(ids, (id) => api.post(`/sensors/${id}/check-now`), 'Prüfung ausgelöst');

export const remove = (kind: Kind, ids: number[]) =>
  bulk(ids, (id) => api.del(`/${kindPath(kind)}/${id}`), 'Gelöscht').then(refreshSoon);

/** MIME-Typ für Drag & Drop von Sensoren (Wert: kommagetrennte Sensor-IDs) */
export const SENSOR_DRAG = 'application/x-ausfallnix-sensors';

/** MIME-Typen für Drag & Drop von Geräten bzw. Gruppen (Wert: kommagetrennte IDs) */
export const DEVICE_DRAG = 'application/x-ausfallnix-devices';
export const GROUP_DRAG = 'application/x-ausfallnix-groups';

/** Gerade gezogene Gruppen-IDs: getData() ist während dragover nicht lesbar, für die Zielprüfung aber nötig */
export const dragging = { groups: [] as number[] };

/** Ziehen beginnen (Sensoren, Geräte oder Gruppen) */
export function startDrag(e: DragEvent, type: string, ids: number[], text: string) {
  if (!e.dataTransfer) return;
  e.dataTransfer.setData(type, ids.join(','));
  e.dataTransfer.setData('text/plain', text);
  e.dataTransfer.effectAllowed = 'move';
  dragging.groups = type === GROUP_DRAG ? ids : [];
}
export function endDrag() {
  dragging.groups = [];
}

/** Sensoren auf ein anderes Gerät verschieben */
export async function moveSensors(ids: number[], deviceId: number, label: string) {
  await bulk(ids, (id) => api.patch(`/sensors/${id}`, { device_id: deviceId }), `Verschoben nach ${label}`);
  refreshSoon();
}

/** Geräte in eine andere Gruppe verschieben */
export async function moveDevices(ids: number[], groupId: number, label: string) {
  await bulk(ids, (id) => api.patch(`/devices/${id}`, { group_id: groupId }), `Verschoben nach ${label}`);
  refreshSoon();
}

/** Gruppen (samt Inhalt) unter eine andere Gruppe verschieben */
export async function moveGroups(ids: number[], parentId: number, label: string) {
  await bulk(ids, (id) => api.patch(`/groups/${id}`, { parent_id: parentId }), `Verschoben nach ${label}`);
  refreshSoon();
}
