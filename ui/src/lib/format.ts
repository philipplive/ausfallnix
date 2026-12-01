const nf = new Intl.NumberFormat('de-CH', { maximumFractionDigits: 2 });
const nf0 = new Intl.NumberFormat('de-CH', { maximumFractionDigits: 0 });

export const num = (n: number) => nf0.format(n);

function scaled(v: number, base: number, units: string[]): string {
  let i = 0;
  let x = Math.abs(v);
  while (x >= base && i < units.length - 1) {
    x /= base;
    i++;
  }
  const digits = x >= 100 ? 0 : x >= 10 ? 1 : 2;
  return `${(Math.sign(v) * x).toFixed(digits)} ${units[i]}`;
}

/** Messwert mit Einheit menschenlesbar */
export function fmtValue(v: number | null | undefined, unit?: string | null): string {
  if (v === null || v === undefined || Number.isNaN(v)) return '–';
  switch (unit) {
    case 'bit/s':
      return scaled(v, 1000, ['bit/s', 'kbit/s', 'Mbit/s', 'Gbit/s', 'Tbit/s']);
    case 'bytes':
      return scaled(v, 1024, ['B', 'KiB', 'MiB', 'GiB', 'TiB', 'PiB']);
    case 'ms':
      return `${v >= 100 ? nf0.format(v) : nf.format(v)} ms`;
    case 'days':
      return `${nf.format(v)} d`;
    case 's':
      // Dauer (z.B. Alter des letzten Heartbeats): ab einer Minute als "5 min", "2 h 10 min", "3 d 4 h"
      return v >= 60 ? dur(v) : `${nf.format(v)} s`;
    case '%':
      return `${nf.format(v)} %`;
    case 'code':
      return String(Math.round(v));
    case '#':
    case null:
    case undefined:
    case '':
      return nf.format(v);
    default:
      return `${nf.format(v)} ${unit}`;
  }
}

/** Dauer seit Zeitpunkt (Unix-Sekunden), kurz: "4 min", "2 h", "3 d" */
export function ago(ts: number | null | undefined, now = Date.now() / 1000): string {
  if (!ts) return '–';
  return dur(Math.max(0, now - ts));
}

export function dur(s: number): string {
  if (s < 60) return `${Math.floor(s)} s`;
  if (s < 3600) return `${Math.floor(s / 60)} min`;
  if (s < 86400) return `${Math.floor(s / 3600)} h ${Math.floor((s % 3600) / 60)} min`;
  return `${Math.floor(s / 86400)} d ${Math.floor((s % 86400) / 3600)} h`;
}

const dtf = new Intl.DateTimeFormat('de-CH', { dateStyle: 'short', timeStyle: 'medium' });
export const dateTime = (d: string | number | Date) => dtf.format(typeof d === 'number' ? new Date(d * 1000) : new Date(d));
