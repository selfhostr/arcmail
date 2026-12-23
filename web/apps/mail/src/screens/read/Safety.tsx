// Les avertissements de Plimail qui restent dans une archive : où mène un lien, et les fichiers à risque.
import { Button, DialogFrame, dialogStyles } from '@arcmail/ui';
import { Heading } from 'react-aria-components';
import { IconExternal, IconWarning } from './icons.tsx';
import type { LinkInfo, LinkReason } from './links.ts';
import type { Risk } from './risk.ts';
import s from './Safety.module.css';
import { t } from './strings.ts';

/** Où mène le lien survolé, son vrai domaine d'abord. */
export function LinkStatus({ link }: { link: LinkInfo | null }) {
  if (!link) return null;
  const suspicious = link.reasons.length > 0;
  return (
    <div className={s.status} data-suspicious={suspicious || undefined} aria-hidden="true" data-link-status>
      {suspicious ? <IconWarning /> : <IconExternal />}
      <span>{t.linkTo}</span>
      <span className={s.host}>
        {link.displayHost}
        {link.displayHost !== link.host ? ` (${link.host})` : ''}
      </span>
      {suspicious ? <span className={s.flag}>{t.linkWarning}</span> : null}
      <span className={s.rest}>
        {link.scheme === 'mailto' ? link.href.replace(/^mailto:/i, '') : link.href}
      </span>
    </div>
  );
}

function reasonText(reason: LinkReason, link: LinkInfo): string {
  switch (reason) {
    case 'mismatch':
      return t.mismatch(link.shownHost ?? '', link.displayHost);
    case 'lookalike':
      return t.lookalike(link.displayHost, link.host);
    case 'userinfo':
      return t.userinfo(link.displayHost);
    case 'ip':
      return t.ip(link.host);
  }
}

/** Demandé avant d'ouvrir un lien qui peut tromper. « Annuler » a le curseur. */
export function LinkDialog({
  link,
  onCancel,
  onOpen,
}: {
  link: LinkInfo | null;
  onCancel: () => void;
  onOpen: (link: LinkInfo) => void;
}) {
  return (
    <DialogFrame open={!!link} onClose={onCancel} role="alertdialog">
      {link ? (
        <>
          <Heading slot="title" className={dialogStyles.dialogTitle}>
            {t.linkTitle}
          </Heading>
          <ul className={s.reasons}>
            {link.reasons.map((r) => (
              <li key={r} data-tone={r === 'mismatch' || r === 'lookalike' ? 'warning' : undefined}>
                <IconWarning />
                <span>{reasonText(r, link)}</span>
              </li>
            ))}
          </ul>
          <p className={s.urlLabel}>{t.destination}</p>
          <p className={s.url}>{link.href}</p>
          <div className={dialogStyles.dialogActions}>
            <Button onPress={onCancel} autoFocus>
              {t.cancel}
            </Button>
            <Button onPress={() => onOpen(link)}>{t.openAnyway}</Button>
          </div>
        </>
      ) : null}
    </DialogFrame>
  );
}

export type DownloadAsk =
  | { kind: 'file'; filename: string; name: string; risk: Risk; href: string }
  | { kind: 'zip'; names: string[]; href: string };

export function DownloadDialog({
  ask,
  onCancel,
  onConfirm,
}: {
  ask: DownloadAsk | null;
  onCancel: () => void;
  onConfirm: (ask: DownloadAsk) => void;
}) {
  return (
    <DialogFrame open={!!ask} onClose={onCancel} role="alertdialog">
      {ask ? (
        <>
          <Heading slot="title" className={dialogStyles.dialogTitle}>
            {ask.kind === 'zip' ? t.zipTitle : t.downloadTitle(ask.name)}
          </Heading>
          <ul className={s.reasons}>
            {ask.kind === 'zip' ? (
              <li data-tone="warning">
                <IconWarning />
                <span>{t.zipBody(ask.names.join(', '))}</span>
              </li>
            ) : (
              <>
                <li data-tone={ask.risk.level === 'block' ? 'warning' : undefined}>
                  <IconWarning />
                  <span>{(ask.risk.level === 'block' ? t.block : t.warn)(ask.risk.ext ?? t.noExt)}</span>
                </li>
                {ask.name !== ask.filename ? (
                  <li data-tone="warning">
                    <IconWarning />
                    <span>{t.disguised(ask.name)}</span>
                  </li>
                ) : null}
              </>
            )}
          </ul>
          <div className={dialogStyles.dialogActions}>
            <Button onPress={onCancel} autoFocus>
              {t.cancel}
            </Button>
            <Button onPress={() => onConfirm(ask)}>{t.downloadAnyway}</Button>
          </div>
        </>
      ) : null}
    </DialogFrame>
  );
}
