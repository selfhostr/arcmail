// Repris de Plimail : le texte du cadre est entouré de <mark> depuis la page. Seuls des <mark> sont ajoutés, et
// les retirer remet les nœuds de texte comme avant. Tout passe par les prototypes : un nom dans le corps du mail
// ne peut pas se substituer à une méthode du document.
import { ranges } from './text.ts';

const SKIP = new Set(['SCRIPT', 'STYLE', 'NOSCRIPT', 'TEXTAREA']);

/** `find` : la recherche dans le message ; `term` : les mots de la recherche d'archive. */
export type MarkKind = 'find' | 'term';

const COLORS: Record<MarkKind, string> = { find: '#ffd54a', term: '#ffe9a3' };

export function clearMarks(doc: Document, kind: MarkKind): void {
  const marks = Array.from(Document.prototype.querySelectorAll.call(doc, `mark[data-${kind}]`));
  for (const m of marks) {
    const parent = m.parentNode;
    if (!parent) continue;
    while (m.firstChild) parent.insertBefore(m.firstChild, m);
    parent.removeChild(m);
    parent.normalize();
  }
}

/** Marque les occurrences dans le texte de `doc` et les rend, dans l'ordre. */
export function markWords(doc: Document, words: readonly string[], kind: MarkKind): HTMLElement[] {
  clearMarks(doc, kind);
  if (words.length === 0 || !doc.body) return [];
  const walker = Document.prototype.createTreeWalker.call(doc, doc.body, 4 /* SHOW_TEXT */);
  const nodes: Text[] = [];
  for (let n = walker.nextNode(); n; n = walker.nextNode()) {
    const parent = n.parentElement;
    if (parent && !SKIP.has(parent.tagName)) nodes.push(n as Text);
  }
  const marks: HTMLElement[] = [];
  for (const node of nodes) {
    const local: HTMLElement[] = [];
    // Depuis la fin : les positions précédentes restent justes pendant la découpe.
    for (const [from, to] of ranges(node.data, words).reverse()) {
      const hit = node.splitText(from);
      hit.splitText(to - from);
      const mark = Document.prototype.createElement.call(doc, 'mark');
      mark.setAttribute(`data-${kind}`, '');
      mark.style.background = COLORS[kind];
      mark.style.color = '#000';
      hit.parentNode?.replaceChild(mark, hit);
      mark.appendChild(hit);
      local.unshift(mark);
    }
    marks.push(...local);
  }
  return marks;
}

/** La marque courante, plus forte et amenée à l'écran. */
export function focusMark(marks: readonly HTMLElement[], index: number): void {
  marks.forEach((m, i) => {
    m.style.background = i === index ? '#ff9800' : COLORS.find;
  });
  marks[index]?.scrollIntoView?.({ block: 'center' });
}
