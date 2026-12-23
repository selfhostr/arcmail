// Ce qui est propre à une archive : où le message se trouve, depuis quand, jusqu'à quand, ses drapeaux d'origine
// et son empreinte. Un petit panneau ouvert par une icône.
import type { Message, MessageLocation } from '@arcmail/api';
import { formatSize, IconArchive, IconButton, InfoTip, showToast, copyText as write } from '@arcmail/ui';
import { Dialog, DialogTrigger, Popover } from 'react-aria-components';
import { folderPathLabel } from '../../shell/folders.ts';
import s from './ArchiveInfo.module.css';
import { usePlaces } from './api.ts';
import { fullDate, longDate, retentionDate } from './format.ts';
import { t } from './strings.ts';

export async function copyText(text: string) {
  if (await write(text)) showToast({ text: t.copied, close: { label: t.close } });
  else showToast({ text: t.copyFailed, tone: 'error', close: { label: t.close } });
}

const flagName = (flag: string) => t.flagNames[flag.toLowerCase()] ?? flag.replace(/^[\\$]/, '');

function Line({
  label,
  children,
  title,
}: {
  label: string;
  children: React.ReactNode;
  title?: string | undefined;
}) {
  return (
    <>
      <dt>{label}</dt>
      <dd title={title}>{children}</dd>
    </>
  );
}

function Places({ tenant, message }: { tenant: string; message: Message }) {
  const places = usePlaces(
    tenant,
    message.instances.map((i) => i.archive),
  );
  const nameOf = (i: MessageLocation) => {
    const archive = places.archives.find((a) => a.id === i.archive);
    const account = places.accounts.find((a) => a.id === archive?.account);
    return [account?.name, archive?.name].filter(Boolean).join(', ') || `#${i.archive}`;
  };
  return (
    <ul className={s.places}>
      {message.instances.map((i) => {
        const folder = places.folders.find((f) => f.id === i.folder);
        return (
          <li key={i.id}>
            <dl className={s.list}>
              <Line label={t.archive}>{nameOf(i)}</Line>
              <Line label={t.folder}>
                {folder ? (
                  <span title={folder.path.join('/')}>{folderPathLabel(folder.path)}</span>
                ) : (
                  `#${i.folder}`
                )}
                {folder?.gone_at ? <span className={s.gone}> ({t.gone})</span> : null}
              </Line>
              {i.received_at ? (
                <Line label={t.receivedAt} title={fullDate(i.received_at)}>
                  {longDate(i.received_at)}
                </Line>
              ) : null}
              <Line label={t.archivedAt} title={fullDate(i.archived_at)}>
                {longDate(i.archived_at)}
              </Line>
              {i.removed_from_server ? (
                <Line label={t.onServer} title={fullDate(i.removed_from_server)}>
                  {t.removedOn(longDate(i.removed_from_server))}
                </Line>
              ) : null}
              <Line label={t.retainedUntil}>
                {i.retained_until ? retentionDate(i.retained_until) : t.noRetention}
              </Line>
              <Line label={t.flags}>
                {i.flags.length === 0 ? (
                  t.noFlags
                ) : (
                  <span className={s.flags}>
                    {i.flags.map((f) => (
                      <span key={f} className={s.flag}>
                        {flagName(f)}
                      </span>
                    ))}
                  </span>
                )}
              </Line>
            </dl>
          </li>
        );
      })}
    </ul>
  );
}

export function ArchiveInfo({ tenant, message }: { tenant: string; message: Message }) {
  return (
    <DialogTrigger>
      <IconButton aria-label={t.info} icon={<IconArchive />} />
      <Popover placement="bottom end" className={s.popover}>
        <Dialog className={s.panel} aria-label={t.info}>
          <Places tenant={tenant} message={message} />
          <dl className={s.list}>
            <Line label={t.size}>{formatSize(message.size)}</Line>
            <dt>
              {t.hash} <InfoTip>{t.hashInfo}</InfoTip>
            </dt>
            <dd>
              <button
                type="button"
                className={s.hash}
                title={message.raw_hash}
                aria-label={t.copyHash}
                onClick={() => void copyText(message.raw_hash)}
              >
                {message.raw_hash}
              </button>
            </dd>
          </dl>
        </Dialog>
      </Popover>
    </DialogTrigger>
  );
}
