// The icon of a file: a page with a folded corner, a band in the colour of its family and its extension in
// small capitals. Drawn for Plimail, with no product logo: the colour and the letters say what the file is.
import { type FileKind, fileKind } from './attachmentKind.ts';
import s from './FileIcon.module.css';

/** What the band says when the name has no short extension of its own. */
const fallback: Record<FileKind, string> = {
  pdf: 'PDF',
  doc: 'DOC',
  sheet: 'XLS',
  slides: 'PPT',
  image: 'IMG',
  archive: 'ZIP',
  audio: 'AUD',
  video: 'VID',
  code: '</>',
  calendar: 'ICS',
  contact: 'VCF',
  mail: 'EML',
  text: 'TXT',
  other: '',
};

/** The letters on the band: the real extension when it is one to four letters, else the family's. */
export function fileLabel(filename: string, kind: FileKind): string {
  const ext = /\.([A-Za-z0-9]{1,4})$/.exec(filename.trim())?.[1];
  return ext ? ext.toUpperCase() : fallback[kind];
}

const fontSize = (label: string) => (label.length >= 4 ? 4.4 : label.length === 3 ? 5 : 5.6);

/** `size`: the height in pixels; the width follows the page (5:6). */
export function FileIcon({ filename, type, size = 24 }: { filename: string; type: string; size?: number }) {
  const kind = fileKind(filename, type);
  const label = fileLabel(filename, kind);
  return (
    <svg
      className={s.icon}
      data-kind={kind}
      data-file-icon
      viewBox="0 0 20 24"
      width={Math.round((size * 20) / 24)}
      height={size}
      aria-hidden="true"
      focusable="false"
    >
      <path className={s.page} d="M2.5 1h10.5l5.5 5.5V22a1 1 0 0 1-1 1h-15a1 1 0 0 1-1-1V2a1 1 0 0 1 1-1z" />
      <path className={s.fold} d="M13 1v4.5a1 1 0 0 0 1 1h4.5" />
      {label ? (
        <>
          <rect className={s.band} x="0.5" y="12.5" width="16" height="7.5" rx="1.5" />
          <text
            className={s.ext}
            x="8.5"
            y={16.25}
            fontSize={fontSize(label)}
            textAnchor="middle"
            dominantBaseline="central"
          >
            {label}
          </text>
        </>
      ) : null}
    </svg>
  );
}
