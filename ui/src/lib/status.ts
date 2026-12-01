// Statuscodes wie im Backend (src/engine/ui.rs: status_code)
export const S_UNKNOWN = 0,
  S_UP = 1,
  S_WARNING = 2,
  S_DOWN = 3,
  S_DOWN_ACK = 4,
  S_PAUSED = 5,
  S_UNUSUAL = 6;
export const NUM_STATUS = 7;

export const STATUS_NAMES = ['unknown', 'up', 'warning', 'down', 'down_ack', 'paused', 'unusual'] as const;
export type StatusName = (typeof STATUS_NAMES)[number];

export const STATUS_LABEL = ['Unbekannt', 'Up', 'Warnung', 'Down', 'Down (bestätigt)', 'Pausiert', 'Ungewöhnlich'];
export const STATUS_SHORT = ['?', 'Up', 'Warn', 'Down', 'Ack', 'Pause', 'Ungew.'];

/** höher = schlimmer (wie Status::severity im Backend) */
export const SEVERITY = [0, 2, 4, 6, 5, 1, 3];

/** Reihenfolge für Anzeige von Zählern */
export const DISPLAY_ORDER = [S_DOWN, S_DOWN_ACK, S_WARNING, S_UNUSUAL, S_UP, S_PAUSED, S_UNKNOWN];

export const statusCode = (name: string): number => {
  const i = STATUS_NAMES.indexOf(name as StatusName);
  return i < 0 ? S_UNKNOWN : i;
};

export const isProblem = (s: number) => s === S_DOWN || s === S_WARNING || s === S_DOWN_ACK || s === S_UNUSUAL;

/** CSS-Variable der Statusfarbe */
export const statusVar = (s: number) => `var(--st-${STATUS_NAMES[s]})`;

/** schlimmster Status aus einem Zähler-Array (Länge NUM_STATUS, ab offset) */
export function worst(counts: Uint32Array, off = 0): number {
  let best = S_UNKNOWN,
    sev = -1;
  for (let s = 0; s < NUM_STATUS; s++) {
    if (counts[off + s] > 0 && SEVERITY[s] > sev) {
      sev = SEVERITY[s];
      best = s;
    }
  }
  return best;
}
