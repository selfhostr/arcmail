// La liste des messages, reprise de Plimail : virtualisée, des lignes de 32 px d'avatar et de texte, des titres de
// jour. Le carré de l'avatar coche la ligne.
import { Button, EmptyState, IconStar, Skeleton } from '@arcmail/ui';
import { useVirtualizer } from '@tanstack/react-virtual';
import { type MouseEvent, memo, useEffect, useInsertionEffect, useRef, useState } from 'react';
import { Marked } from '../search/highlight.tsx';
import { fullDate, rowPeople, rowTime } from './format.ts';
import { IconAnswered, IconCheck, IconClip, IconPerson } from './icons.tsx';
import type { Item } from './items.ts';
import { isListKey } from './keyboard.ts';
import s from './MessageList.module.css';
import type { Row } from './queries.ts';
import { t } from './strings.ts';

export type PickMode = 'toggle' | 'range' | 'rangeAdd';

/** Ce qu'une ligne doit savoir de son archive : le compte à montrer, et si elle est dans des envoyés. */
export type RowContext = {
  account?: string | undefined;
  own: ReadonlySet<string>;
  sent: boolean;
};

export type ListProps = {
  items: Item[];
  status: 'pending' | 'error' | 'success';
  errorText: string;
  onRetry: () => void;
  empty: { title: string; hint: string };
  hasNextPage: boolean;
  isFetchingNextPage: boolean;
  nextPageError: boolean;
  fetchNextPage: () => void;
  openId: number | null;
  cursorKey: string | undefined;
  /** Augmenté pour amener le clavier sur la ligne du curseur. */
  focusRequest: number;
  checked: ReadonlySet<string>;
  context: (row: Row) => RowContext;
  hrefFor: (id: number) => string;
  onOpen: (row: Row) => void;
  onCursor: (key: string) => void;
  onPick: (row: Row, mode: PickMode) => void;
  onListKey: (key: string, from: string | undefined, page: number, extend: boolean) => void;
  now: Date;
};

const estimate = (item: Item | undefined) =>
  item?.kind === 'day' ? 29 : item?.kind === 'row' && item.row.excerpt ? 79 : 61;

export function MessageList(props: ListProps) {
  // Le virtualiseur est un objet qui change en place : le compilateur en retiendrait la réponse et figerait la liste.
  'use no memo';
  const { items, status, hasNextPage, isFetchingNextPage, nextPageError, fetchNextPage } = props;
  const scrollRef = useRef<HTMLDivElement>(null);
  const virtualizer = useVirtualizer({
    count: items.length,
    getScrollElement: () => scrollRef.current,
    estimateSize: (i) => estimate(items[i]),
    getItemKey: (i) => items[i]?.key ?? i,
    overscan: 8,
  });
  const virtualItems = virtualizer.getVirtualItems();
  const lastIndex = virtualItems.at(-1)?.index ?? -1;
  // Deux écrans d'avance, pour qu'un défilement rapide trouve les lignes suivantes déjà là.
  useEffect(() => {
    if (lastIndex >= items.length - 30 && hasNextPage && !isFetchingNextPage && !nextPageError)
      fetchNextPage();
  }, [lastIndex, items.length, hasNextPage, isFetchingNextPage, nextPageError, fetchNextPage]);

  const { focusRequest, cursorKey } = props;
  // Seule une nouvelle demande déplace le clavier : une relecture de la liste ne doit pas le voler.
  // biome-ignore lint/correctness/useExhaustiveDependencies: sur la demande seule
  useEffect(() => {
    if (!focusRequest || !cursorKey) return;
    const index = items.findIndex((it) => it.key === cursorKey);
    if (index < 0) return;
    virtualizer.scrollToIndex(index, { align: 'auto' });
    let tries = 0;
    let frame = 0;
    const focus = () => {
      const link = scrollRef.current?.querySelector<HTMLElement>(`[data-row="${cursorKey}"] a`);
      if (link) link.focus({ preventScroll: true });
      else if (tries++ < 10) frame = requestAnimationFrame(focus);
    };
    frame = requestAnimationFrame(focus);
    return () => cancelAnimationFrame(frame);
  }, [focusRequest]);

  const on = useHandlers(props);

  if (status === 'pending') return <ListSkeleton />;
  if (status === 'error') {
    return (
      <div className={s.state}>
        <p role="alert" className={s.stateText}>
          {props.errorText}
        </p>
        <Button onPress={props.onRetry}>{t.exporting.retry}</Button>
      </div>
    );
  }
  if (items.length === 0) {
    return <EmptyState level={2} title={props.empty.title} description={props.empty.hint} />;
  }

  const firstKey = items.find((it) => it.kind === 'row')?.key;
  const stop = items.some((it) => it.key === cursorKey) ? cursorKey : firstKey;
  return (
    // biome-ignore lint/a11y/noStaticElementInteractions: les lignes prennent le focus, ceci n'entend que leurs flèches
    <div
      ref={scrollRef}
      className={s.scroll}
      data-list-scroll
      onKeyDown={(e) => {
        if (e.defaultPrevented || !(e.target instanceof HTMLElement)) return;
        if (!isListKey(e)) return;
        e.preventDefault();
        props.onListKey(
          e.key,
          e.target.closest<HTMLElement>('[data-row]')?.dataset.row,
          Math.max(Math.floor((scrollRef.current?.clientHeight ?? 0) / 61) - 1, 1),
          e.shiftKey,
        );
      }}
    >
      <div className={s.inner} style={{ height: virtualizer.getTotalSize() }}>
        {virtualItems.map((v) => {
          const item = items[v.index];
          if (!item) return null;
          return (
            <div
              key={v.key}
              ref={virtualizer.measureElement}
              data-index={v.index}
              className={s.item}
              style={{ transform: `translateY(${v.start}px)` }}
            >
              {item.kind === 'day' ? (
                <p className={s.day}>{item.label}</p>
              ) : (
                <MessageRow
                  row={item.row}
                  context={props.context(item.row)}
                  selected={item.row.id === props.openId}
                  checked={props.checked.has(item.key)}
                  tabStop={item.key === stop}
                  time={rowTime(item.row.date, props.now)}
                  href={props.hrefFor(item.row.id)}
                  on={on}
                />
              )}
            </div>
          );
        })}
      </div>
      {isFetchingNextPage ? (
        <p role="status" className={s.more}>
          {t.loadingMore}
        </p>
      ) : nextPageError ? (
        <div className={s.more}>
          <p role="alert" className={s.stateText}>
            {t.listError}
          </p>
          <Button onPress={fetchNextPage}>{t.exporting.retry}</Button>
        </div>
      ) : null}
    </div>
  );
}

type Handlers = Pick<ListProps, 'onOpen' | 'onCursor' | 'onPick'>;

/** Les rappels de la liste sous une identité qui ne change pas : une ligne ne se redessine que pour elle-même. */
function useHandlers(props: ListProps): Handlers {
  const latest = useRef(props);
  useInsertionEffect(() => {
    latest.current = props;
  });
  const [on] = useState<Handlers>(() => ({
    onOpen: (row) => latest.current.onOpen(row),
    onCursor: (key) => latest.current.onCursor(key),
    onPick: (row, mode) => latest.current.onPick(row, mode),
  }));
  return on;
}

function pickMode(e: Pick<MouseEvent, 'shiftKey' | 'ctrlKey' | 'metaKey'>): PickMode {
  return e.shiftKey ? (e.ctrlKey || e.metaKey ? 'rangeAdd' : 'range') : 'toggle';
}

type RowProps = {
  row: Row;
  context: RowContext;
  selected: boolean;
  checked: boolean;
  tabStop: boolean;
  time: string;
  href: string;
  on: Handlers;
};

const sameContext = (a: RowContext, b: RowContext) =>
  a.sent === b.sent && a.account === b.account && a.own === b.own;

const MessageRow = memo(
  function MessageRow({ row, context, selected, checked, tabStop, time, href, on }: RowProps) {
    const people = rowPeople(row.from, row.to, context.own, context.sent);
    const subject = row.subject.trim() || t.noSubject;
    const flagged = row.flags.includes('\\Flagged');
    const answered = row.flags.includes('\\Answered');
    const { account } = context;
    const label = [
      people.label,
      subject,
      time,
      flagged ? t.flagged : null,
      answered ? t.answered : null,
      row.attachments ? t.attachment : null,
      account,
      checked ? t.picked : null,
    ]
      .filter(Boolean)
      .join(', ');
    return (
      <div
        className={s.row}
        data-row={row.key}
        data-selected={selected || undefined}
        data-checked={checked || undefined}
      >
        <button
          type="button"
          className={s.pick}
          aria-label={t.pick(people.label)}
          aria-pressed={checked}
          onClick={(e) => on.onPick(row, pickMode(e))}
        >
          {checked ? (
            <span className={s.checkSquare}>
              <IconCheck />
            </span>
          ) : (
            <span className={s.fav} aria-hidden="true">
              <IconPerson />
            </span>
          )}
        </button>
        <span className={s.text}>
          <span className={s.fromLine}>
            <span className={s.sender}>
              <a
                draggable={false}
                className={s.link}
                href={href}
                aria-label={label}
                aria-current={selected ? 'true' : undefined}
                tabIndex={tabStop ? 0 : -1}
                title={fullDate(row.date)}
                onFocus={() => on.onCursor(row.key)}
                onClick={(e) => {
                  if (e.button !== 0 || e.altKey) return;
                  e.preventDefault();
                  on.onCursor(row.key);
                  if (e.ctrlKey || e.metaKey || e.shiftKey) on.onPick(row, pickMode(e));
                  else on.onOpen(row);
                }}
              >
                <Marked text={people.label} />
              </a>
              {people.address ? <span className={s.address}>{people.address}</span> : null}
            </span>
            {flagged || answered || row.attachments ? (
              <span className={s.marks}>
                {flagged ? (
                  <span role="img" aria-label={t.flagged} title={t.flagged} className={s.flagged}>
                    <IconStar size="sm" />
                  </span>
                ) : null}
                {answered ? (
                  <span role="img" aria-label={t.answered} title={t.answered}>
                    <IconAnswered />
                  </span>
                ) : null}
                {row.attachments ? (
                  <span role="img" aria-label={t.attachment} title={t.attachment} data-clip>
                    <IconClip />
                  </span>
                ) : null}
              </span>
            ) : null}
            <span className={s.time}>{time}</span>
          </span>
          {account ? (
            <span className={s.subjectLine}>
              <span className={s.subject} ref={unmarkCut}>
                <Marked text={subject} />
              </span>
              <span className={s.account}>{account}</span>
            </span>
          ) : (
            <span className={s.subject} ref={unmarkCut}>
              <Marked text={subject} />
            </span>
          )}
          {row.excerpt ? (
            <span className={s.excerpt}>
              {row.excerpt.filename ? (
                <span className={s.excerptFile}>
                  <IconClip />
                  {row.excerpt.filename}
                </span>
              ) : null}
              {row.excerpt.segments.map((part, i) =>
                part.highlight ? (
                  // biome-ignore lint/suspicious/noArrayIndexKey: des morceaux d'un texte, qui ne bougent pas
                  <mark key={i} className={s.mark}>
                    {part.text}
                  </mark>
                ) : (
                  // biome-ignore lint/suspicious/noArrayIndexKey: voir ci-dessus
                  <span key={i}>{part.text}</span>
                ),
              )}
            </span>
          ) : null}
        </span>
      </div>
    );
  },
  (a, b) =>
    a.row === b.row &&
    a.selected === b.selected &&
    a.checked === b.checked &&
    a.tabStop === b.tabStop &&
    a.time === b.time &&
    a.href === b.href &&
    sameContext(a.context, b.context),
);

/**
 * Un mot surligné que l'objet coupe se lirait « f… » dans un pavé jaune : il perd alors son surlignage. Se
 * recalcule quand la largeur de la liste change.
 */
function unmarkCut(line: HTMLElement | null) {
  if (!line?.querySelector('mark') || typeof ResizeObserver === 'undefined') return;
  const observer = new ResizeObserver(() => {
    const clipped = line.scrollWidth > line.clientWidth;
    // La place des points de suspension, qui remplacent les derniers caractères visibles.
    const limit = line.getBoundingClientRect().right - 14;
    for (const mark of line.querySelectorAll('mark'))
      mark.toggleAttribute('data-cut', clipped && mark.getBoundingClientRect().right > limit);
  });
  observer.observe(line);
  return () => observer.disconnect();
}

function ListSkeleton() {
  return (
    <div role="status" aria-label={t.loadingMore} className={s.scroll}>
      {[0, 1, 2, 3, 4, 5].map((i) => (
        <div key={i} className={s.row}>
          <Skeleton width={32} height={32} />
          <span className={s.text}>
            <Skeleton width={i % 2 ? 140 : 180} />
            <Skeleton width={i % 2 ? 220 : 260} />
          </span>
        </div>
      ))}
    </div>
  );
}
