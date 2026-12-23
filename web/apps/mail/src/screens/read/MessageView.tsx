// Le message ouvert, comme une carte de Plimail : expéditeur, destinataires, date, les actions, les pièces, le
// bandeau des images distantes puis le corps.
import type { Message } from '@arcmail/api';
import {
  Button,
  formatSize,
  IconButton,
  IconDownload,
  IconMore,
  IconSearch,
  menuStyles,
  Skeleton,
  showToast,
  Tip,
  useColorScheme,
} from '@arcmail/ui';
import { useState } from 'react';
import { Menu, MenuItem, MenuTrigger, Popover } from 'react-aria-components';
import { OutlookActions } from '../../host/OutlookActions.tsx';
import { ArchiveInfo, copyText } from './ArchiveInfo.tsx';
import { AttachmentBlock, blockId } from './AttachmentBlock.tsx';
import { attachmentUrl, bodyUrl, rawUrl, zipUrl } from './api.ts';
import { type FileEntry, filesOf } from './attachments.ts';
import { type BodyFacts, BodyFrame, openLink } from './BodyFrame.tsx';
import { fullDate, messageDate, personFull, personName, readingDate } from './format.ts';
import { IconClip, IconContrast, IconOriginal, IconPrint, IconShieldCheck } from './icons.tsx';
import type { LinkInfo } from './links.ts';
import { OriginalDialog } from './OriginalDialog.tsx';
import { AttachmentPreview } from './Preview.tsx';
import { type PrintHeader, printMessage } from './print.ts';
import s from './ReadingPane.module.css';
import { AddressMenu, Recipients } from './Recipients.tsx';
import { attachmentRisk, plainName, saveFile } from './risk.ts';
import { type DownloadAsk, DownloadDialog, LinkDialog, LinkStatus } from './Safety.tsx';
import { t } from './strings.ts';
import { type BodyTheme, readReadingTheme, saveReadingTheme } from './theme.ts';

function printHeader(m: Message): PrintHeader {
  return {
    subject: m.subject.trim() || t.noSubject,
    from: m.from.map(personFull).join(', '),
    to: m.to.map(personFull).join(', '),
    cc: m.cc.map(personFull).join(', '),
    date: fullDate(messageDate(m)) ?? '',
    attachments: filesOf(m.attachments).map((f) => plainName(f.filename)),
  };
}

export function BodySkeleton() {
  return (
    <div role="status" aria-label={t.loading} className={s.bodyState}>
      <Skeleton width="85%" />
      <Skeleton width="70%" />
      <Skeleton width="40%" />
    </div>
  );
}

export function MessageView({
  tenant,
  message,
  terms,
  onFind,
  onBodyReady,
  imagesShown,
  onShowImages,
}: {
  tenant: string;
  message: Message;
  terms: readonly string[];
  onFind: () => void;
  onBodyReady: () => void;
  imagesShown: boolean;
  onShowImages: () => void;
}) {
  const app = useColorScheme();
  const [chosen, setChosen] = useState<BodyTheme | null>(readReadingTheme);
  const [facts, setFacts] = useState<BodyFacts | null>(null);
  const [hovered, setHovered] = useState<LinkInfo | null>(null);
  const [askLink, setAskLink] = useState<LinkInfo | null>(null);
  const [askDownload, setAskDownload] = useState<DownloadAsk | null>(null);
  const [preview, setPreview] = useState<FileEntry | null>(null);
  const [original, setOriginal] = useState(false);

  // Un mail dessiné pour le clair s'ouvre en clair, sauf choix contraire (le serveur l'inverse alors).
  const lightOnly = facts?.lightOnly === true;
  const theme: BodyTheme = chosen ?? (lightOnly ? 'light' : app);
  const from = message.from[0];
  const date = messageDate(message);
  const files = filesOf(message.attachments);
  const src = bodyUrl(tenant, message.id, {
    theme: chosen ?? app,
    images: imagesShown,
    invert: chosen === 'dark' && lightOnly,
  });

  const print = () =>
    void printMessage(message.subject, tenant, message.id, printHeader(message)).catch(() =>
      showToast({ text: t.printError, tone: 'error', close: { label: t.close } }),
    );

  return (
    <div className={s.card} data-scheme={theme}>
      <div className={s.sender}>
        <div className={s.who}>
          <span className={s.name}>
            {from ? <AddressMenu person={from} /> : t.noSender}
            {from && personName(from) !== from.address ? (
              <span className={s.senderAddress} title={from.address}>
                {from.address}
              </span>
            ) : null}
          </span>
          <span className={s.metaLine}>
            <span className={s.meta}>
              <Recipients message={message} />
            </span>
            {files.length > 0 ? (
              <button
                type="button"
                className={s.jump}
                aria-label={t.jump(files.length)}
                onClick={() => {
                  const block = document.getElementById(blockId(message.id));
                  block?.scrollIntoView({ block: 'nearest' });
                  block?.focus();
                }}
              >
                <IconClip />
                {files.length}
              </button>
            ) : null}
            {date ? (
              <time className={s.date} dateTime={date} title={fullDate(date)}>
                {readingDate(date)}
              </time>
            ) : null}
            <span className={s.tools}>
              <Tip label={t.theme}>
                <IconButton
                  aria-label={t.theme}
                  aria-pressed={theme === 'light'}
                  isDisabled={!facts}
                  icon={<IconContrast />}
                  onPress={() => {
                    const next = theme === 'light' ? 'dark' : 'light';
                    saveReadingTheme(next);
                    setChosen(next);
                  }}
                />
              </Tip>
            </span>
          </span>
        </div>
        <div className={s.actions}>
          <OutlookActions tenant={tenant} message={message.id} />
          <ArchiveInfo tenant={tenant} message={message} />
          <Tip label={t.eml}>
            <a className={s.iconLink} href={rawUrl(tenant, message.id)} download aria-label={t.eml}>
              <IconDownload />
            </a>
          </Tip>
          <Tip label={t.print}>
            <IconButton aria-label={t.print} icon={<IconPrint />} onPress={print} />
          </Tip>
          <Tip label={t.find}>
            <IconButton aria-label={t.find} icon={<IconSearch />} onPress={onFind} />
          </Tip>
          <Tip label={t.original}>
            <IconButton aria-label={t.original} icon={<IconOriginal />} onPress={() => setOriginal(true)} />
          </Tip>
          <MenuTrigger>
            <IconButton aria-label={t.more} icon={<IconMore />} />
            <Popover placement="bottom end" className={menuStyles.popover}>
              <Menu className={menuStyles.menu} aria-label={t.more}>
                {files.length > 0 ? (
                  <MenuItem
                    className={menuStyles.item}
                    onAction={() => {
                      const names = files
                        .filter((f) => attachmentRisk(f.filename))
                        .map((f) => plainName(f.filename));
                      const href = zipUrl(tenant, message.id);
                      if (names.length) setAskDownload({ kind: 'zip', names, href });
                      else saveFile(href, '');
                    }}
                  >
                    {t.zip}
                  </MenuItem>
                ) : null}
                {message.message_id ? (
                  <MenuItem
                    className={menuStyles.item}
                    onAction={() => void copyText(message.message_id ?? '')}
                  >
                    {t.copyMessageId}
                  </MenuItem>
                ) : null}
                <MenuItem className={menuStyles.item} onAction={() => void copyText(message.raw_hash)}>
                  {t.copyHash}
                </MenuItem>
              </Menu>
            </Popover>
          </MenuTrigger>
        </div>
      </div>

      <AttachmentBlock
        tenant={tenant}
        message={message.id}
        files={files}
        onPreview={setPreview}
        onRisky={(f, risk) =>
          setAskDownload({
            kind: 'file',
            filename: f.filename,
            name: plainName(f.filename),
            risk,
            href: attachmentUrl(tenant, message.id, f.ordinal),
          })
        }
        onRiskyZip={(names) => setAskDownload({ kind: 'zip', names, href: zipUrl(tenant, message.id) })}
      />

      {facts && facts.remoteImages > 0 && !imagesShown ? (
        <section className={s.images} aria-label={t.imagesRegion}>
          <span className={s.imagesText}>
            <IconShieldCheck />
            {t.imagesBlocked(facts.remoteImages)}
          </span>
          <Button className={s.imagesAction} onPress={onShowImages} data-show-images="">
            {t.imagesShow}
          </Button>
        </section>
      ) : null}
      {facts?.truncated ? (
        <p role="status" className={s.truncated}>
          {t.truncated}{' '}
          <a href={rawUrl(tenant, message.id)} download>
            {t.eml} ({formatSize(message.size)})
          </a>
        </p>
      ) : null}

      <BodyFrame
        key={src}
        src={src}
        terms={terms}
        placeholder={<BodySkeleton />}
        onFacts={(f) => {
          setFacts(f);
          onBodyReady();
        }}
        onLinkHover={setHovered}
        onLinkOpen={(link) => (link.reasons.length > 0 ? setAskLink(link) : openLink(link))}
      />

      <AttachmentPreview
        tenant={tenant}
        message={message.id}
        file={preview}
        onClose={() => setPreview(null)}
      />
      <OriginalDialog
        tenant={tenant}
        message={message.id}
        open={original}
        onClose={() => setOriginal(false)}
      />
      <LinkStatus link={hovered} />
      <LinkDialog
        link={askLink}
        onCancel={() => setAskLink(null)}
        onOpen={(link) => {
          setAskLink(null);
          openLink(link);
        }}
      />
      <DownloadDialog
        ask={askDownload}
        onCancel={() => setAskDownload(null)}
        onConfirm={(ask) => {
          setAskDownload(null);
          saveFile(ask.href, ask.kind === 'file' ? ask.name : '');
        }}
      />
    </div>
  );
}
