export type FileKind =
  | 'pdf'
  | 'image'
  | 'sheet'
  | 'doc'
  | 'slides'
  | 'archive'
  | 'audio'
  | 'video'
  | 'code'
  | 'calendar'
  | 'contact'
  | 'mail'
  | 'text'
  | 'other';

const byExtension: Record<string, FileKind> = {
  pdf: 'pdf',
  png: 'image',
  jpg: 'image',
  jpeg: 'image',
  gif: 'image',
  webp: 'image',
  avif: 'image',
  bmp: 'image',
  svg: 'image',
  heic: 'image',
  tif: 'image',
  tiff: 'image',
  xls: 'sheet',
  xlsx: 'sheet',
  xlsm: 'sheet',
  ods: 'sheet',
  csv: 'sheet',
  tsv: 'sheet',
  doc: 'doc',
  docx: 'doc',
  odt: 'doc',
  rtf: 'doc',
  pages: 'doc',
  ppt: 'slides',
  pptx: 'slides',
  odp: 'slides',
  key: 'slides',
  zip: 'archive',
  rar: 'archive',
  '7z': 'archive',
  tar: 'archive',
  gz: 'archive',
  tgz: 'archive',
  bz2: 'archive',
  xz: 'archive',
  mp3: 'audio',
  wav: 'audio',
  flac: 'audio',
  m4a: 'audio',
  ogg: 'audio',
  mp4: 'video',
  mov: 'video',
  avi: 'video',
  mkv: 'video',
  webm: 'video',
  js: 'code',
  ts: 'code',
  json: 'code',
  html: 'code',
  htm: 'code',
  xml: 'code',
  css: 'code',
  py: 'code',
  sh: 'code',
  ics: 'calendar',
  ical: 'calendar',
  vcf: 'contact',
  vcard: 'contact',
  eml: 'mail',
  msg: 'mail',
  txt: 'text',
  md: 'text',
  log: 'text',
};

/** What kind of file an attachment is, from its extension first (types are often octet-stream), then its type. */
export function fileKind(filename: string, type: string): FileKind {
  const ext = /\.([A-Za-z0-9]+)$/.exec(filename)?.[1]?.toLowerCase();
  const known = ext ? byExtension[ext] : undefined;
  if (known) return known;
  const t = type.split(';')[0]?.trim().toLowerCase() ?? '';
  if (t.startsWith('image/')) return 'image';
  if (t.startsWith('audio/')) return 'audio';
  if (t.startsWith('video/')) return 'video';
  if (t === 'application/pdf') return 'pdf';
  if (t === 'text/calendar') return 'calendar';
  if (t === 'text/vcard' || t === 'text/x-vcard') return 'contact';
  if (t === 'message/rfc822') return 'mail';
  if (t.startsWith('text/')) return 'text';
  if (/zip|compressed|tar|rar/.test(t)) return 'archive';
  if (/spreadsheet|excel/.test(t)) return 'sheet';
  if (/presentation|powerpoint/.test(t)) return 'slides';
  if (/word|document/.test(t)) return 'doc';
  return 'other';
}
