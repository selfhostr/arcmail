import { ranges } from './text.ts';

/** Le texte avec les mots cherchés marqués. */
export function Marked({ text, terms }: { text: string; terms: readonly string[] }) {
  const found = ranges(text, terms);
  const out: React.ReactNode[] = [];
  let at = 0;
  for (const [from, to] of found) {
    out.push(text.slice(at, from), <mark key={from}>{text.slice(from, to)}</mark>);
    at = to;
  }
  out.push(text.slice(at));
  return out;
}
