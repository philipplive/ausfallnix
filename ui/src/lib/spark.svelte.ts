// Sparkline-Daten: gesammelt angefragt (ein Request für alle sichtbaren Sensoren), gecacht.
import { api } from './api';

interface Entry {
  data: (number | null)[];
  fetched: number;
}

const cache = new Map<number, Entry>();
const wanted = new Set<number>();
let timer: ReturnType<typeof setTimeout> | undefined;
const MAX_AGE = 5 * 60_000;

export const spark = $state({ rev: 0 });

export function getSpark(id: number): (number | null)[] | undefined {
  return cache.get(id)?.data;
}

/** Sensoren anmelden, deren Sparkline gebraucht wird (z.B. sichtbare Zeilen) */
export function want(ids: Iterable<number>) {
  const now = Date.now();
  for (const id of ids) {
    const e = cache.get(id);
    if (!e || now - e.fetched > MAX_AGE) wanted.add(id);
  }
  if (wanted.size && !timer) timer = setTimeout(flush, 120);
}

async function flush() {
  timer = undefined;
  const ids = [...wanted].slice(0, 500);
  ids.forEach((id) => wanted.delete(id));
  const now = Date.now();
  // Doppelte Anfragen verhindern, auch wenn keine Daten kommen
  for (const id of ids) if (!cache.has(id)) cache.set(id, { data: [], fetched: now });
  try {
    const res = await api.post<{ series: Record<string, (number | null)[]> }>('/sparklines', { ids, hours: 24 });
    for (const id of ids) cache.set(id, { data: res.series[id] ?? [], fetched: now });
    spark.rev++;
  } catch {
    /* Anzeige bleibt leer */
  }
  if (wanted.size) timer = setTimeout(flush, 50);
}
