// Dünne Hülle um die UI-API (/ui/api = REST-API mit Session-Cookie + UI-Endpunkte).

export const BASE = '/ui/api';

export class ApiError extends Error {
  constructor(public status: number, message: string) {
    super(message);
  }
}

let unauthorized: () => void = () => {};
/** Wird bei jeder 401-Antwort aufgerufen (Login nötig) */
export function onUnauthorized(fn: () => void) {
  unauthorized = fn;
}
/** Für Requests ausserhalb von `api` (Snapshot, Live-Verbindung) */
export function notifyUnauthorized() {
  unauthorized();
}

async function req<T>(method: string, path: string, body?: unknown): Promise<T> {
  const res = await fetch(BASE + path, {
    method,
    headers: body !== undefined ? { 'Content-Type': 'application/json' } : undefined,
    body: body !== undefined ? JSON.stringify(body) : undefined,
  });
  if (!res.ok) {
    let msg = res.statusText;
    try {
      msg = (await res.json()).error ?? msg;
    } catch {
      /* kein JSON */
    }
    // Fehlgeschlagenes Login ist kein Ablauf der Session
    if (res.status === 401 && path !== '/login') unauthorized();
    throw new ApiError(res.status, msg);
  }
  if (res.status === 204) return undefined as T;
  const text = await res.text();
  return (text ? JSON.parse(text) : undefined) as T;
}

export const api = {
  get: <T>(p: string) => req<T>('GET', p),
  post: <T>(p: string, b?: unknown) => req<T>('POST', p, b ?? {}),
  patch: <T>(p: string, b: unknown) => req<T>('PATCH', p, b),
  put: <T>(p: string, b: unknown) => req<T>('PUT', p, b),
  del: <T>(p: string) => req<T>('DELETE', p),
};

export type Kind = 'group' | 'device' | 'sensor';
export const kindPath = (k: Kind) => (k === 'group' ? 'groups' : k === 'device' ? 'devices' : 'sensors');
