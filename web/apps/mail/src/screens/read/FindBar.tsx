// Ctrl/⌘ F dans la lecture (repris de Plimail) : marque les mots dans le corps et passe de l'un à l'autre.
import { IconButton, IconChevronDown, IconChevronUp, IconClose } from '@arcmail/ui';
import { useEffect, useRef, useState } from 'react';
import { clearMarks, focusMark, markWords } from './findInDoc.ts';
import s from './ReadingPane.module.css';
import { t } from './strings.ts';

function framesOf(pane: HTMLElement | null): Document[] {
  return [...(pane?.querySelectorAll('iframe') ?? [])]
    .map((f) => f.contentDocument)
    .filter((d): d is Document => !!d?.body);
}

export function FindBar({
  pane,
  focusKey,
  bodyKey,
  onClose,
}: {
  pane: HTMLElement | null;
  /** Avance à chaque Ctrl F, pour remettre le curseur dans le champ. */
  focusKey: number;
  /** Avance quand un corps a fini de charger. */
  bodyKey: number;
  onClose: () => void;
}) {
  const input = useRef<HTMLInputElement>(null);
  const marks = useRef<HTMLElement[]>([]);
  const [query, setQuery] = useState('');
  const [index, setIndex] = useState(0);
  const [count, setCount] = useState(0);

  // biome-ignore lint/correctness/useExhaustiveDependencies: focusKey est le déclencheur
  useEffect(() => {
    input.current?.focus();
    input.current?.select();
  }, [focusKey]);

  // biome-ignore lint/correctness/useExhaustiveDependencies: bodyKey est un déclencheur
  useEffect(() => {
    marks.current = framesOf(pane).flatMap((d) => markWords(d, query ? [query] : [], 'find'));
    setCount(marks.current.length);
    setIndex(0);
    focusMark(marks.current, 0);
  }, [pane, query, bodyKey]);

  useEffect(
    () => () => {
      for (const d of framesOf(pane)) clearMarks(d, 'find');
    },
    [pane],
  );

  const go = (step: number) => {
    if (marks.current.length === 0) return;
    const next = (index + step + marks.current.length) % marks.current.length;
    setIndex(next);
    focusMark(marks.current, next);
  };

  return (
    <search className={s.find} aria-label={t.find}>
      <input
        ref={input}
        className={s.findInput}
        type="search"
        value={query}
        placeholder={t.findPlaceholder}
        aria-label={t.find}
        onChange={(e) => setQuery(e.target.value)}
        onKeyDown={(e) => {
          if (e.key === 'Enter') {
            e.preventDefault();
            go(e.shiftKey ? -1 : 1);
          } else if (e.key === 'Escape') {
            e.preventDefault();
            e.stopPropagation();
            onClose();
          }
        }}
      />
      <span className={s.findCount} role="status">
        {query ? (count === 0 ? t.findNone : t.findPosition(index + 1, count)) : ''}
      </span>
      <IconButton
        size="sm"
        aria-label={t.previous}
        icon={<IconChevronUp size="sm" />}
        onPress={() => go(-1)}
      />
      <IconButton size="sm" aria-label={t.next} icon={<IconChevronDown size="sm" />} onPress={() => go(1)} />
      <IconButton size="sm" aria-label={t.close} icon={<IconClose size="sm" />} onPress={onClose} />
    </search>
  );
}
