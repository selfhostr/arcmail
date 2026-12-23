// Dates et tailles, en français de Suisse, à l'heure du navigateur.
const LOCALE = 'fr-CH';

export function formatDate(value: string | number | Date, options?: Intl.DateTimeFormatOptions): string {
  return new Intl.DateTimeFormat(
    LOCALE,
    options ?? { day: 'numeric', month: 'long', year: 'numeric' },
  ).format(new Date(value));
}

export function formatNumber(n: number): string {
  return new Intl.NumberFormat(LOCALE).format(n);
}

/** « 812 o », « 48 Ko », « 3,2 Mo ». */
export function formatSize(bytes: number): string {
  if (bytes < 1000) return `${bytes} o`;
  const units = ['Ko', 'Mo', 'Go', 'To'];
  let value = bytes;
  let unit = -1;
  do {
    value /= 1000;
    unit += 1;
  } while (value >= 1000 && unit < units.length - 1);
  const text = new Intl.NumberFormat(LOCALE, { maximumFractionDigits: value < 10 ? 1 : 0 }).format(value);
  return `${text} ${units[unit]}`;
}

/** « il y a 3 min », « hier », « 12 mars 2026 » : quand une chose est arrivée. */
export function ago(iso: string | null | undefined, now = Date.now()): string | null {
  if (!iso) return null;
  const then = Date.parse(iso);
  if (Number.isNaN(then)) return null;
  const s = Math.max(0, Math.round((now - then) / 1000));
  if (s < 45) return 'à l’instant';
  const m = Math.round(s / 60);
  if (m < 60) return `il y a ${m} min`;
  const h = Math.round(m / 60);
  if (h < 24) return `il y a ${h} h`;
  const d = Math.round(h / 24);
  if (d === 1) return 'hier';
  if (d < 7) return `il y a ${d} jours`;
  return formatDate(then);
}
