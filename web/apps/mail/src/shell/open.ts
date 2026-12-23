// Ce qui est déplié dans la colonne (comptes, archives, dossiers), retenu dans ce navigateur.
import { useSyncExternalStore } from 'react';

const KEY = 'arcmail.mail.open';
const listeners = new Set<() => void>();
let cache: Record<string, boolean> | null = null;

function read(): Record<string, boolean> {
  if (!cache) {
    try {
      const v: unknown = JSON.parse(localStorage.getItem(KEY) ?? '{}');
      cache = v && typeof v === 'object' ? (v as Record<string, boolean>) : {};
    } catch {
      cache = {};
    }
  }
  return cache;
}

export function setOpen(key: string, open: boolean) {
  cache = { ...read(), [key]: open };
  try {
    localStorage.setItem(KEY, JSON.stringify(cache));
  } catch {
    // Stockage refusé : le choix vaut pour cette visite.
  }
  for (const l of listeners) l();
}

/** Le choix fait ; `undefined` tant qu'il n'y en a pas, chacun ayant alors sa valeur de départ. */
export function useOpen(): Record<string, boolean> {
  return useSyncExternalStore(
    (l) => {
      listeners.add(l);
      return () => listeners.delete(l);
    },
    read,
    read,
  );
}
