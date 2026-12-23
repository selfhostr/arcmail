import type { Attachment } from '@arcmail/api';
import { t } from './strings.ts';

export type FileEntry = {
  ordinal: number;
  filename: string;
  type: string;
  size: number;
};

/** Les fichiers montrés sous l'en-tête : les images du corps n'en sont pas. */
export function filesOf(attachments: Attachment[]): FileEntry[] {
  return attachments
    .filter((a) => a.kind !== 'inline')
    .map((a) => ({
      ordinal: a.ordinal,
      filename: a.filename?.trim() || (a.kind === 'message' ? t.attachedMessage : t.unnamed(a.ordinal + 1)),
      type: a.content_type,
      size: a.size,
    }));
}

export type PreviewKind = 'image' | 'pdf' | 'text';

// Ce qui peut porter du script ne s'aperçoit jamais, quel que soit le type annoncé.
const NEVER = new Set(['svg', 'svgz', 'html', 'htm', 'xhtml', 'shtml', 'xml', 'js', 'mjs', 'mht', 'mhtml']);
const BY_EXTENSION: Record<string, PreviewKind> = {
  pdf: 'pdf',
  png: 'image',
  jpg: 'image',
  jpeg: 'image',
  gif: 'image',
  webp: 'image',
  bmp: 'image',
  txt: 'text',
  log: 'text',
  md: 'text',
  csv: 'text',
  tsv: 'text',
  eml: 'text',
  ics: 'text',
  vcf: 'text',
};

/** L'extension d'abord (les types sont souvent `octet-stream`), puis le type annoncé. */
export function previewKind(f: Pick<FileEntry, 'filename' | 'type'>): PreviewKind | null {
  const ext = /\.([a-z0-9]+)$/i.exec(f.filename.trim())?.[1]?.toLowerCase() ?? '';
  if (NEVER.has(ext)) return null;
  const known = BY_EXTENSION[ext];
  if (known) return known;
  const type = f.type.split(';')[0]?.trim().toLowerCase() ?? '';
  if (/^image\/(png|jpe?g|gif|webp|bmp)$/.test(type)) return 'image';
  if (type === 'application/pdf') return 'pdf';
  if (type === 'text/plain' || type === 'text/csv' || type === 'message/rfc822') return 'text';
  return null;
}
