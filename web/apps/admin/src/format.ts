// Dates et durées, pareilles sur toutes les pages.
import { formatDate } from '@arcmail/ui';
import { useEffect, useState } from 'react';

export const dateTime = (iso: string) =>
  formatDate(iso, { day: 'numeric', month: 'long', year: 'numeric', hour: '2-digit', minute: '2-digit' });

/** « Mardi 22 décembre, 03:30 » : une date proche, avec son jour. */
export const dayTime = (iso: string) => {
  const text = formatDate(iso, {
    weekday: 'long',
    day: 'numeric',
    month: 'long',
    hour: '2-digit',
    minute: '2-digit',
  });
  return text.charAt(0).toUpperCase() + text.slice(1);
};

export const day = (iso: string) => formatDate(iso);

/** L'instant exact, en UTC, tel que le journal le garde. */
export const utc = (iso: string) => `${iso.replace('T', ' ').replace(/(\.\d+)?(Z|\+00:00)$/, '')} UTC`;

/** Un jour sans heure (« 2026-11-23 ») : le même partout, quel que soit le fuseau. */
export const calendarDay = (date: string) =>
  formatDate(date, { day: 'numeric', month: 'long', year: 'numeric', timeZone: 'UTC' });

/** « 12 s », « 4 min », « 2 h 05 », « 3 jours ». */
export function duration(seconds: number): string {
  const s = Math.max(0, Math.round(seconds));
  if (s < 60) return `${s} s`;
  if (s < 3600) return `${Math.floor(s / 60)} min`;
  if (s < 48 * 3600) {
    const m = Math.floor((s % 3600) / 60);
    return m ? `${Math.floor(s / 3600)} h ${String(m).padStart(2, '0')}` : `${Math.floor(s / 3600)} h`;
  }
  return `${Math.floor(s / 86_400)} jours`;
}

/** L'heure qui avance, pour « en cours depuis ». */
export function useNow(active: boolean): number {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    if (!active) return;
    setNow(Date.now());
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, [active]);
  return now;
}
