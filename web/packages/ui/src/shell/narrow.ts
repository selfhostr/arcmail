// A narrow window (a desktop window pulled small, not a phone): the left column folds to its icons and opens over
// the page on demand, so the screens keep the width they need.
import { useSyncExternalStore } from 'react';

/** Under this width the column stops taking room of its own. */
export const NARROW_MAX = 1099;
const QUERY = `(max-width: ${NARROW_MAX}px)`;

function subscribe(onChange: () => void) {
  if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') return () => {};
  const mq = window.matchMedia(QUERY);
  mq.addEventListener('change', onChange);
  return () => mq.removeEventListener('change', onChange);
}

function snapshot(): boolean {
  if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') return false;
  return window.matchMedia(QUERY).matches;
}

export function useNarrowWindow(): boolean {
  return useSyncExternalStore(subscribe, snapshot, () => false);
}
