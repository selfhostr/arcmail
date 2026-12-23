// La lecture d'un message (le volet de Plimail). La liste ne connaît que ces propriétés.
import { ApiError, type Message } from '@arcmail/api';
import { Button, EmptyState, IconAlert, IconMail, Skeleton } from '@arcmail/ui';
import { type ReactNode, useEffect, useEffectEvent, useRef, useState } from 'react';
import { useMessage } from './api.ts';
import { FindBar } from './FindBar.tsx';
import { Marked } from './Marked.tsx';
import { MessageView } from './MessageView.tsx';
import s from './ReadingPane.module.css';
import { t } from './strings.ts';
import { highlightTerms } from './text.ts';

export type ReadingPaneProps = {
  tenant: string;
  message: number;
  /** Mots cherchés, à surligner. */
  terms?: readonly string[];
  onClose: () => void;
};

export function ReadingPane(props: ReadingPaneProps): ReactNode {
  const { tenant, message, onClose } = props;
  const pane = useRef<HTMLElement>(null);
  const [find, setFind] = useState<number | null>(null);
  const [bodyKey, setBodyKey] = useState(0);
  const query = useMessage(tenant, message);
  const terms = highlightTerms(props.terms ?? []);

  const openFind = () => setFind((f) => (f ?? 0) + 1);
  const onKey = useEffectEvent((e: KeyboardEvent) => {
    const target = e.target as HTMLElement | null;
    if (e.defaultPrevented || e.isComposing) return;
    if (
      target?.closest?.(
        'input, textarea, select, [contenteditable], [role=menu], [role=dialog], [role=alertdialog]',
      )
    )
      return;
    if (e.key.toLowerCase() === 'f' && (e.ctrlKey || e.metaKey) && !e.altKey && !e.shiftKey) {
      e.preventDefault();
      openFind();
      return;
    }
    if (e.ctrlKey || e.metaKey || e.altKey || e.repeat) return;
    if (e.key === 'Escape' || e.key === 'u') {
      e.preventDefault();
      if (find !== null) setFind(null);
      else onClose();
    } else if (e.key === 'i') {
      const show = pane.current?.querySelector<HTMLButtonElement>('[data-show-images]');
      if (show) {
        e.preventDefault();
        show.click();
      }
    }
  });
  useEffect(() => {
    const listen = (e: KeyboardEvent) => onKey(e);
    document.addEventListener('keydown', listen);
    return () => document.removeEventListener('keydown', listen);
  }, []);
  // Un autre message, une autre recherche.
  // biome-ignore lint/correctness/useExhaustiveDependencies: le message est le déclencheur
  useEffect(() => setFind(null), [message]);

  const detail = query.data?.id === message ? query.data : undefined;
  const status = query.error instanceof ApiError ? query.error : null;

  return (
    <section ref={pane} className={s.pane} aria-label={t.region}>
      {find !== null ? (
        <FindBar pane={pane.current} focusKey={find} bodyKey={bodyKey} onClose={() => setFind(null)} />
      ) : null}
      {detail ? (
        <Article
          key={detail.id}
          tenant={tenant}
          detail={detail}
          terms={terms}
          onFind={openFind}
          onBodyReady={() => setBodyKey((k) => k + 1)}
        />
      ) : query.isError ? (
        <div className={s.empty} role="alert">
          {status?.status === 404 ? (
            <EmptyState
              level={2}
              icon={<IconMail />}
              title={t.notFound}
              description={t.notFoundText}
              action={<Button onPress={onClose}>{t.close}</Button>}
            />
          ) : status?.code === 'damaged' ? (
            <EmptyState level={2} icon={<IconAlert />} title={t.damaged} description={t.damagedText} />
          ) : (
            <EmptyState
              level={2}
              icon={<IconAlert />}
              title={t.failed}
              action={<Button onPress={() => void query.refetch()}>{t.retry}</Button>}
            />
          )}
        </div>
      ) : (
        <div role="status" aria-label={t.loading} className={s.article}>
          <Skeleton width="60%" height={24} />
          <Skeleton width="40%" />
          <Skeleton width="90%" />
        </div>
      )}
    </section>
  );
}

function Article({
  tenant,
  detail,
  terms,
  onFind,
  onBodyReady,
}: {
  tenant: string;
  detail: Message;
  terms: readonly string[];
  onFind: () => void;
  onBodyReady: () => void;
}) {
  // « Afficher les images » ne vaut que pour cette vue d'un message.
  const [images, setImages] = useState(false);
  return (
    <article className={s.article}>
      <h2 className={s.subject} dir="auto">
        <Marked text={detail.subject.trim() || t.noSubject} terms={terms} />
      </h2>
      <MessageView
        tenant={tenant}
        message={detail}
        terms={terms}
        onFind={onFind}
        onBodyReady={onBodyReady}
        imagesShown={images}
        onShowImages={() => setImages(true)}
      />
    </article>
  );
}
