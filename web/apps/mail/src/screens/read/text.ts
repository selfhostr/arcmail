// Les mots cherchés : comparés sans accents ni casse, et retrouvés à leur place dans le texte d'origine.

// Accents latins et grecs, et voyelles brèves arabes. Les signes japonais (dakuten) ne sont pas des accents.
const MARKS = /[\u0300-\u036f\u064b-\u065f\u0670]/g;

/** Le texte plié, et pour chacune de ses unités la position d'origine (début et fin du caractère). */
function fold(text: string): { folded: string; start: number[]; end: number[] } {
  let folded = '';
  const start: number[] = [];
  const end: number[] = [];
  let at = 0;
  for (const c of text) {
    const f = c.normalize('NFD').replace(MARKS, '').normalize('NFC').toLowerCase();
    // Un accent combinant seul prolonge le caractère qui le précède.
    if (!f && end.length) end[end.length - 1] = at + c.length;
    for (let i = 0; i < f.length; i += 1) {
      start.push(at);
      end.push(at + c.length);
    }
    folded += f;
    at += c.length;
  }
  return { folded, start, end };
}

export const foldText = (text: string): string => fold(text).folded;

/** Les intervalles de `text` où l'un des mots apparaît, triés et sans recouvrement. */
export function ranges(text: string, needles: readonly string[]): [number, number][] {
  const wanted = needles.map(foldText).filter(Boolean);
  if (wanted.length === 0 || !text) return [];
  const { folded, start, end } = fold(text);
  const found: [number, number][] = [];
  for (const needle of wanted) {
    for (let i = folded.indexOf(needle); i >= 0; i = folded.indexOf(needle, i + needle.length)) {
      found.push([start[i] as number, end[i + needle.length - 1] as number]);
    }
  }
  found.sort((a, b) => a[0] - b[0] || b[1] - a[1]);
  const merged: [number, number][] = [];
  for (const r of found) {
    const last = merged.at(-1);
    if (last && r[0] < last[1]) last[1] = Math.max(last[1], r[1]);
    else merged.push([r[0], r[1]]);
  }
  return merged;
}

/** Les mots d'une recherche à surligner : expressions entre guillemets entières, mots exclus ignorés. */
export function highlightTerms(terms: readonly string[]): string[] {
  const out: string[] = [];
  for (const term of terms) {
    for (const m of term.matchAll(/(-?)(?:"([^"]+)"|([^\s"]+))/g)) {
      if (m[1]) continue;
      const word = (m[2] ?? m[3] ?? '').replace(/\*+$/, '').trim();
      if (word) out.push(word);
    }
  }
  return out;
}
