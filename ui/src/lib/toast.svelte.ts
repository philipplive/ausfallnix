export interface Toast {
  id: number;
  text: string;
  kind: 'ok' | 'error';
}
export const toasts = $state<Toast[]>([]);
let n = 0;

export function toast(text: string, kind: 'ok' | 'error' = 'ok') {
  const id = ++n;
  toasts.push({ id, text, kind });
  setTimeout(() => {
    const i = toasts.findIndex((t) => t.id === id);
    if (i >= 0) toasts.splice(i, 1);
  }, kind === 'error' ? 6000 : 3000);
}

/** Führt eine Aktion aus und zeigt Erfolg/Fehler an */
export async function run<T>(fn: () => Promise<T>, ok?: string): Promise<T | undefined> {
  try {
    const r = await fn();
    if (ok) toast(ok);
    return r;
  } catch (e) {
    toast(e instanceof Error ? e.message : String(e), 'error');
    return undefined;
  }
}
