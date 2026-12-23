// Motion is off when the person asks for less of it (prefers-reduced-motion), and where it cannot be asked
// (no matchMedia: jsdom, a test), so that what is not drawn is not waited for either.
export function prefersReducedMotion(): boolean {
  if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') return true;
  return window.matchMedia('(prefers-reduced-motion: reduce)').matches;
}

/** Durations of the CSS tokens (--motion-fast, -base, -slow), for what React has to wait out before unmounting. */
export const FAST_MS = 120;
export const BASE_MS = 180;
export const SLOW_MS = 220;
