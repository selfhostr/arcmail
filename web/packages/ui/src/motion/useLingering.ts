import { useEffect, useState } from 'react';
import { BASE_MS, prefersReducedMotion } from './reduced.ts';

/**
 * Keeps showing the last value for `ms` after it goes away, so that what was on screen can play its exit
 * animation instead of vanishing. `leaving` is true during that time. With reduced motion the value goes at once.
 */
export function useLingering<T>(value: T | null, ms = BASE_MS): { value: T | null; leaving: boolean } {
  const [held, setHeld] = useState<T | null>(value);
  if (value !== null && value !== held) setHeld(value);
  useEffect(() => {
    if (value !== null || held === null) return;
    if (prefersReducedMotion()) {
      setHeld(null);
      return;
    }
    const timer = setTimeout(() => setHeld(null), ms);
    return () => clearTimeout(timer);
  }, [value, held, ms]);
  if (value !== null) return { value, leaving: false };
  return { value: prefersReducedMotion() ? null : held, leaving: held !== null };
}
