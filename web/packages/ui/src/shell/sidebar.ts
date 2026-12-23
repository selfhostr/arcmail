// The left column's width and its compact (icons only) mode, remembered in this browser.
import { useCallback, useEffect, useState } from 'react';

export const SIDEBAR_MIN = 200;
export const SIDEBAR_MAX = 420;
export const SIDEBAR_DEFAULT = 260;
export const SIDEBAR_COMPACT = 60;
/** The column laid over the page in a narrow window. */
export const SIDEBAR_OVERLAY = 280;
/** Dragging the edge under this width folds the column; dragging it back past it unfolds. */
export const SIDEBAR_SNAP = 150;
const WIDTH_KEY = 'arcmail.sidebar.width';
const COMPACT_KEY = 'arcmail.sidebar.compact';

export const clampWidth = (w: number) => Math.min(SIDEBAR_MAX, Math.max(SIDEBAR_MIN, Math.round(w)));

function readWidth(): number {
  try {
    const n = Number(localStorage.getItem(WIDTH_KEY));
    return Number.isFinite(n) && n > 0 ? clampWidth(n) : SIDEBAR_DEFAULT;
  } catch {
    return SIDEBAR_DEFAULT;
  }
}

function readCompact(): boolean {
  try {
    return localStorage.getItem(COMPACT_KEY) === '1';
  } catch {
    return false;
  }
}

function write(key: string, value: string) {
  try {
    localStorage.setItem(key, value);
  } catch {
    // Private mode or a full quota: the choice holds for this visit.
  }
}

/** `onToggle`, when given, takes Ctrl B instead of the compact mode (the narrow window's overlay). */
export function useSidebar(onToggle?: () => void) {
  const [width, setWidthState] = useState(readWidth);
  const [compact, setCompactState] = useState(readCompact);
  const setWidth = useCallback((w: number) => {
    const next = clampWidth(w);
    setWidthState(next);
    write(WIDTH_KEY, String(next));
  }, []);
  const setCompact = useCallback((on: boolean) => {
    setCompactState(on);
    write(COMPACT_KEY, on ? '1' : '0');
  }, []);
  const toggle = useCallback(() => setCompact(!compact), [compact, setCompact]);
  // Ctrl B (⌘B on a Mac) folds the column, except where it means "bold" or the user is typing.
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key.toLowerCase() !== 'b' || e.altKey || e.shiftKey || e.defaultPrevented) return;
      if (!(e.ctrlKey || e.metaKey)) return;
      const el = e.target instanceof HTMLElement ? e.target : null;
      if (el?.closest('input, textarea, select, [contenteditable]')) return;
      e.preventDefault();
      (onToggle ?? toggle)();
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [toggle, onToggle]);
  return { width, compact, setWidth, setCompact, toggle };
}
