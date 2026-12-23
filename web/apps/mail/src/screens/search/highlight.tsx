// Les mots cherchés, marqués dans ce que la liste montre. Repris de Plimail : un contexte, pour qu'une ligne n'ait
// rien à savoir de la recherche.
import { createContext, type ReactNode, useContext } from 'react';
import s from './Search.module.css';

export type Piece = { text: string; match: boolean };

const fold = (s: string) => s.normalize('NFD').replace(/\p{M}/gu, '').toLowerCase();

/** Coupe `text` là où un mot apparaît, casse et accents ignorés : « etude » marque « Étude ». */
export function highlight(text: string, terms: readonly string[]): Piece[] {
  const needles = terms.map(fold).filter(Boolean);
  if (needles.length === 0 || !text) return [{ text, match: false }];
  const chars = [...text];
  // Plié caractère par caractère, pour que les deux chaînes restent alignées.
  const folded = chars.map((c) => fold(c) || c.toLowerCase());
  const flat = folded.join('');
  const owner: number[] = [];
  folded.forEach((f, i) => {
    for (let k = 0; k < f.length; k++) owner.push(i);
  });
  const marked = new Array<boolean>(chars.length).fill(false);
  for (const needle of needles) {
    for (let at = flat.indexOf(needle); at !== -1; at = flat.indexOf(needle, at + 1)) {
      for (let k = at; k < at + needle.length; k++) marked[owner[k] as number] = true;
    }
  }
  const pieces: Piece[] = [];
  chars.forEach((c, i) => {
    const last = pieces[pieces.length - 1];
    if (last && last.match === marked[i]) last.text += c;
    else pieces.push({ text: c, match: marked[i] as boolean });
  });
  return pieces;
}

const Terms = createContext<readonly string[]>([]);

export function HighlightTerms({ terms, children }: { terms: readonly string[]; children: ReactNode }) {
  return <Terms.Provider value={terms}>{children}</Terms.Provider>;
}

export function Marked({ text }: { text: string }) {
  const terms = useContext(Terms);
  if (terms.length === 0) return <>{text}</>;
  return (
    <>
      {highlight(text, terms).map((p, i) =>
        p.match ? (
          // Les morceaux ne changent jamais d'ordre : leur rang est leur identité.
          // biome-ignore lint/suspicious/noArrayIndexKey: voir ci-dessus
          <mark key={i} className={s.mark}>
            {p.text}
          </mark>
        ) : (
          // biome-ignore lint/suspicious/noArrayIndexKey: voir ci-dessus
          <span key={i}>{p.text}</span>
        ),
      )}
    </>
  );
}
