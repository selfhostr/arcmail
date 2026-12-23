// Which way the user is driving the page, as `data-input` on <html>. The browser's own :focus-visible says "show
// the ring" for any focus it did not see a click cause, including the focus a menu moves to the item under a
// hovering pointer. The stylesheet hides the ring while this reads `pointer`: it shows for keyboard use only.

const KEYS = new Set([
  'Tab',
  'ArrowUp',
  'ArrowDown',
  'ArrowLeft',
  'ArrowRight',
  'Enter',
  ' ',
  'Escape',
  'Home',
  'End',
]);

export function installInputModality(doc: Document = document): () => void {
  const root = doc.documentElement;
  const set = (v: 'pointer' | 'keyboard') => {
    if (root.dataset.input !== v) root.dataset.input = v;
  };
  const onKey = (e: KeyboardEvent) => {
    if (KEYS.has(e.key) && !e.ctrlKey && !e.metaKey && !e.altKey) set('keyboard');
  };
  const onPointer = () => set('pointer');
  doc.addEventListener('keydown', onKey, true);
  doc.addEventListener('pointerdown', onPointer, true);
  doc.addEventListener('pointermove', onPointer, true);
  return () => {
    doc.removeEventListener('keydown', onKey, true);
    doc.removeEventListener('pointerdown', onPointer, true);
    doc.removeEventListener('pointermove', onPointer, true);
  };
}
