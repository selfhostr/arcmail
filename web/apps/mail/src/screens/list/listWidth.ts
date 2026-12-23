import { useCallback, useState } from 'react';

export const LIST_MIN = 280;
export const LIST_MAX = 720;
export const LIST_DEFAULT = 400;
export const LIST_STEP = 16;
const KEY = 'arcmail.mail.listWidth';

export function clampListWidth(width: number): number {
  return Math.min(LIST_MAX, Math.max(LIST_MIN, Math.round(width)));
}

function read(): number {
  try {
    const n = Number(localStorage.getItem(KEY));
    return Number.isFinite(n) && n > 0 ? clampListWidth(n) : LIST_DEFAULT;
  } catch {
    return LIST_DEFAULT;
  }
}

/** The width of the message list, kept in this browser: it depends on the screen, not on the account. */
export function useListWidth() {
  const [width, setWidth] = useState(read);
  const set = useCallback((next: number) => {
    const w = clampListWidth(next);
    setWidth(w);
    try {
      localStorage.setItem(KEY, String(w));
    } catch {
      // Private mode or a full quota: the width still holds for this visit.
    }
  }, []);
  return [width, set] as const;
}
