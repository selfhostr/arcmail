// What a screen reader should hear after an action whose result only shows as text: "Lancée", "Enregistré",
// a new mail. A live region inserted together with its text is often not read out; this one is always in the
// page (see Announcer.tsx), and the screens write into it.
import { useEffect, useSyncExternalStore } from 'react';

type Message = { text: string; id: number };

let current: Message = { text: '', id: 0 };
const listeners = new Set<() => void>();

/** Reads `text` out politely, after what the user is hearing. The same text twice is read twice. */
export function announce(text: string) {
  current = { text, id: current.id + 1 };
  for (const l of listeners) l();
}

export function useAnnouncement(): Message {
  return useSyncExternalStore(
    (cb) => {
      listeners.add(cb);
      return () => listeners.delete(cb);
    },
    () => current,
    () => current,
  );
}

/** Announces `text` each time it changes to a non-empty value. */
export function useAnnounce(text: string | null | undefined | false) {
  useEffect(() => {
    if (text) announce(text);
  }, [text]);
}
