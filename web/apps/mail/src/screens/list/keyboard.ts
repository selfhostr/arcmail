// Les raccourcis de la liste, ceux de Plimail qui ont un sens dans une archive : j et k parcourent, Entrée et o
// ouvrent, x coche, Échap décoche ou revient à la liste, u referme le message. Les flèches, Début, Fin et les pages
// ouvrent en passant ; avec Maj, elles étendent la sélection.
import { useEffect, useEffectEvent } from 'react';

export type Shortcut = 'next' | 'previous' | 'open' | 'select' | 'clear' | 'back' | 'search';

type KeyLike = Pick<
  KeyboardEvent,
  'key' | 'ctrlKey' | 'metaKey' | 'altKey' | 'defaultPrevented' | 'isComposing'
> &
  Partial<Pick<KeyboardEvent, 'repeat'>> & { target: EventTarget | null };

/** Là où une frappe ne doit rien déclencher : les champs, les menus et les fenêtres ouvertes. */
export function typingIn(target: EventTarget | null): boolean {
  if (!target || typeof (target as Element).closest !== 'function') return false;
  const el = target as HTMLElement;
  if (el.isContentEditable) return true;
  return !!el.closest(
    'input, textarea, select, [contenteditable], [role="menu"], [role="dialog"], [role="alertdialog"], [role="listbox"]',
  );
}

/** Les liens et les boutons gardent leur Entrée. */
function activates(target: EventTarget | null): boolean {
  if (!target || typeof (target as Element).closest !== 'function') return false;
  return !!(target as Element).closest('a[href], button, [role="button"], [role="menuitem"]');
}

export function shortcutOf(e: KeyLike): Shortcut | null {
  if (e.defaultPrevented || e.isComposing) return null;
  const mod = e.ctrlKey || e.metaKey;
  // Ctrl K (⌘K) ouvre la recherche, même depuis un champ.
  if (mod && !e.altKey && e.key.toLowerCase() === 'k') return 'search';
  if (mod || e.altKey || typingIn(e.target)) return null;
  switch (e.key) {
    case 'j':
      return 'next';
    case 'k':
      return 'previous';
    case 'o':
      return e.repeat ? null : 'open';
    case 'Enter':
      return e.repeat || activates(e.target) ? null : 'open';
    case 'x':
      return 'select';
    case 'Escape':
      return 'clear';
    case 'u':
      return 'back';
    case '/':
      return 'search';
    default:
      return null;
  }
}

/** Écoute le document tant que l'écran est affiché ; `false` laisse la touche aux autres. */
export function useShortcuts(handler: (shortcut: Shortcut) => boolean | undefined) {
  const onShortcut = useEffectEvent(handler);
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      const shortcut = shortcutOf(e);
      if (shortcut && onShortcut(shortcut) !== false) e.preventDefault();
    };
    document.addEventListener('keydown', onKey);
    return () => document.removeEventListener('keydown', onKey);
  }, []);
}

const LIST_KEYS: ReadonlySet<string> = new Set(['ArrowDown', 'ArrowUp', 'Home', 'End', 'PageDown', 'PageUp']);

export function isListKey(e: Pick<KeyboardEvent, 'key' | 'ctrlKey' | 'metaKey' | 'altKey'>) {
  return LIST_KEYS.has(e.key) && !e.ctrlKey && !e.metaKey && !e.altKey;
}

/** La ligne où mène une touche : l'index, qui ne sort pas des bouts. `from` à -1 : aucune ligne encore. */
export function listTarget(key: string, from: number, count: number, page: number): number | null {
  if (count <= 0 || !LIST_KEYS.has(key)) return null;
  const last = count - 1;
  const clamp = (n: number) => Math.min(Math.max(n, 0), last);
  switch (key) {
    case 'ArrowDown':
      return from < 0 ? 0 : clamp(from + 1);
    case 'ArrowUp':
      return from < 0 ? last : clamp(from - 1);
    case 'PageDown':
      return clamp(Math.max(from, 0) + Math.max(page, 1));
    case 'PageUp':
      return clamp(Math.max(from, 0) - Math.max(page, 1));
    case 'Home':
      return 0;
    default:
      return last;
  }
}
