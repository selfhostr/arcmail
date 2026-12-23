// Les pièces d'un message (repris de Plimail) : un titre (combien, « Tout enregistrer ») puis des cartes. Un clic
// ouvre l'aperçu ; un fichier que son nom rend risqué pose d'abord la question.
import { formatSize, IconDownload } from '@arcmail/ui';
import { useState } from 'react';
import b from './AttachmentBlock.module.css';
import { attachmentUrl, zipUrl } from './api.ts';
import { fileKind } from './attachmentKind.ts';
import { type FileEntry, previewKind } from './attachments.ts';
import { FileIcon } from './FileIcon.tsx';
import { IconWarning } from './icons.tsx';
import { attachmentRisk, plainName, type Risk } from './risk.ts';
import { t } from './strings.ts';

/** Une image au-delà n'est pas chargée pour sa seule vignette. */
const THUMB_MAX = 4 * 1024 * 1024;

export const blockId = (message: number) => `attachments-${message}`;

function Tile({
  tenant,
  message,
  file,
  onPreview,
  onRisky,
}: {
  tenant: string;
  message: number;
  file: FileEntry;
  onPreview: (file: FileEntry) => void;
  onRisky: (file: FileEntry, risk: Risk) => void;
}) {
  const risk = attachmentRisk(file.filename);
  const name = plainName(file.filename);
  const kind = risk ? null : previewKind(file);
  const href = attachmentUrl(tenant, message, file.ordinal);
  const [broken, setBroken] = useState(false);
  const image = kind === 'image' && file.size <= THUMB_MAX && !broken;
  const size = formatSize(file.size);

  const content = (
    <>
      <span className={b.look} data-file-kind={fileKind(name, file.type)} aria-hidden="true">
        {image ? (
          <img
            src={attachmentUrl(tenant, message, file.ordinal, true)}
            alt=""
            loading="lazy"
            decoding="async"
            draggable={false}
            onError={() => setBroken(true)}
          />
        ) : (
          <FileIcon filename={name} type={file.type} size={40} />
        )}
      </span>
      <span className={b.meta}>
        <FileIcon filename={name} type={file.type} size={22} />
        <span className={b.metaText}>
          <span className="sr-only">{kind ? t.preview('') : t.downloadName('')}</span>
          <span className={b.name} title={name}>
            {name}
          </span>
          <span className={b.size}>{size}</span>
          {risk ? <span className="sr-only">{t.risky}</span> : null}
        </span>
        {risk ? (
          <span className={b.alert} data-level={risk.level} title={t.risky}>
            <IconWarning />
          </span>
        ) : null}
      </span>
    </>
  );

  return (
    <li className={b.tile} data-risk={risk?.level}>
      {kind ? (
        <button type="button" className={b.main} aria-haspopup="dialog" onClick={() => onPreview(file)}>
          {content}
        </button>
      ) : risk ? (
        <button type="button" className={b.main} aria-haspopup="dialog" onClick={() => onRisky(file, risk)}>
          {content}
        </button>
      ) : (
        <a className={b.main} href={href} download={name}>
          {content}
        </a>
      )}
      {kind ? (
        <span className={b.actions}>
          <a
            className={b.action}
            href={href}
            download={name}
            aria-label={t.downloadName(name)}
            title={t.download}
          >
            <IconDownload size="sm" />
          </a>
        </span>
      ) : null}
    </li>
  );
}

export function AttachmentBlock({
  tenant,
  message,
  files,
  onPreview,
  onRisky,
  onRiskyZip,
}: {
  tenant: string;
  message: number;
  files: FileEntry[];
  onPreview: (file: FileEntry) => void;
  onRisky: (file: FileEntry, risk: Risk) => void;
  /** « Tout enregistrer » demande d'abord quand un fichier est risqué. */
  onRiskyZip: (names: string[]) => void;
}) {
  if (files.length === 0) return null;
  const titleId = `${blockId(message)}-title`;
  const risky = files.filter((f) => attachmentRisk(f.filename)).map((f) => plainName(f.filename));
  return (
    <section id={blockId(message)} className={b.block} aria-labelledby={titleId} tabIndex={-1}>
      <div className={b.head}>
        <h3 id={titleId} className={b.title}>
          {t.attachments(files.length)}
        </h3>
        {risky.length > 0 ? (
          <button type="button" className={b.all} aria-haspopup="dialog" onClick={() => onRiskyZip(risky)}>
            <IconDownload size="sm" />
            {t.downloadAll}
          </button>
        ) : (
          <a className={b.all} href={zipUrl(tenant, message)} download>
            <IconDownload size="sm" />
            {t.downloadAll}
          </a>
        )}
      </div>
      <ul className={b.tiles} aria-label={t.attachmentList}>
        {files.map((f) => (
          <Tile
            key={f.ordinal}
            tenant={tenant}
            message={message}
            file={f}
            onPreview={onPreview}
            onRisky={onRisky}
          />
        ))}
      </ul>
    </section>
  );
}
