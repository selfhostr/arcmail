// Les avis en bas de l’écran : « Export prêt. Télécharger », une erreur qui reste jusqu’à sa fermeture. Chaque
// écran y dépose les siens et `ToastRegion` (monté une fois par le cadre) les montre tous.
import { useSyncExternalStore } from 'react';

/** Why a notice went away. `acted` is one of its buttons, `closed` the cross. */
export type ToastEnd = 'expired' | 'closed' | 'replaced' | 'acted';

export type ToastAction = { label: string; run: () => void };

export type ToastSpec = {
  /** A new notice with the same slot takes the place of the one on screen (one undo bar at a time). */
  slot?: string;
  text: string;
  /** `error` stays until closed (a failure that fades away unread is a silent one) and is announced at once. */
  tone?: 'info' | 'error';
  /** Compact text buttons, in order. Each closes the notice after it ran. */
  actions?: ToastAction[];
  /** The cross. Its label is also its tooltip; `run` is what closing means besides going away (« Annuler l'envoi »). */
  close: { label: string; run?: () => void };
  /** How long it stays, in ms; `null` until closed. Errors default to `null`, the others to `TOAST_MS`. */
  ms?: number | null;
  /** The time left runs out as a bar under the notice (the undo window). Such a notice does not pause. */
  progress?: boolean;
  /** Runs once, whichever way the notice goes. */
  onEnd?: (why: ToastEnd) => void;
};

export type ToastItem = ToastSpec & { id: number; ms: number | null };

export const TOAST_MS = 5000;
/** Most notices on screen at once; the oldest goes when another comes. */
const MAX = 3;

let items: ToastItem[] = [];
let counter = 0;
const timers = new Map<number, ReturnType<typeof setTimeout>>();
const listeners = new Set<() => void>();
const emit = () => {
  for (const l of listeners) l();
};

function arm(item: ToastItem) {
  clearTimeout(timers.get(item.id));
  timers.delete(item.id);
  if (item.ms !== null)
    timers.set(
      item.id,
      setTimeout(() => closeToast(item.id, 'expired'), item.ms),
    );
}

/** Shows a notice. Returns its id. */
export function showToast(spec: ToastSpec): number {
  counter += 1;
  const item: ToastItem = {
    ...spec,
    id: counter,
    ms: spec.ms !== undefined ? spec.ms : spec.tone === 'error' ? null : TOAST_MS,
  };
  const gone = items.filter((x) => (spec.slot !== undefined && x.slot === spec.slot) || false);
  items = items.filter((x) => !gone.includes(x));
  const over = items.length >= MAX ? items.slice(0, items.length - MAX + 1) : [];
  items = [...items.filter((x) => !over.includes(x)), item];
  for (const x of [...gone, ...over]) {
    clearTimeout(timers.get(x.id));
    timers.delete(x.id);
  }
  arm(item);
  emit();
  for (const x of [...gone, ...over]) x.onEnd?.('replaced');
  return item.id;
}

/** The notice goes away. Nothing happens when it is already gone. */
export function closeToast(id: number, why: ToastEnd = 'closed') {
  const item = items.find((x) => x.id === id);
  if (!item) return;
  clearTimeout(timers.get(id));
  timers.delete(id);
  items = items.filter((x) => x !== item);
  emit();
  item.onEnd?.(why);
}

/**
 * Changes a notice on screen in place (a progress count): same position, no new announcement, and its clock
 * starts again when `ms` is given. False when it is already gone.
 */
export function updateToast(id: number, patch: Partial<Pick<ToastSpec, 'text' | 'tone' | 'ms' | 'actions'>>) {
  const item = items.find((x) => x.id === id);
  if (!item) return false;
  const next: ToastItem = { ...item, ...patch, ms: patch.ms !== undefined ? patch.ms : item.ms };
  items = items.map((x) => (x === item ? next : x));
  if (patch.ms !== undefined) arm(next);
  emit();
  return true;
}

/** Closes the notice of a slot, if any (its action was taken elsewhere, a key press undid it). */
export function closeSlot(slot: string, why: ToastEnd = 'acted') {
  const item = items.find((x) => x.slot === slot);
  if (item) closeToast(item.id, why);
}

/** The pointer or the focus is on a notice: its clock stops, and starts again when they leave. */
export function holdToast(id: number) {
  const item = items.find((x) => x.id === id);
  if (!item || item.progress) return;
  clearTimeout(timers.get(id));
  timers.delete(id);
}
export function releaseToast(id: number) {
  const item = items.find((x) => x.id === id);
  if (item && !item.progress && !timers.has(id)) arm(item);
}

/** Tests: forget every notice without running anything. */
export function resetToasts() {
  for (const timer of timers.values()) clearTimeout(timer);
  timers.clear();
  items = [];
  emit();
}

/** The notices on screen now (tests, and code outside React). */
export const toastItems = (): readonly ToastItem[] => items;

export function useToastItems(): readonly ToastItem[] {
  return useSyncExternalStore(
    (cb) => {
      listeners.add(cb);
      return () => listeners.delete(cb);
    },
    () => items,
    () => items,
  );
}
