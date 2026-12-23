// La recherche tient dans l'adresse : partageable, et le retour arrière la retrouve. Ici, de l'adresse aux filtres,
// et des filtres à la requête de l'API.
import type { AttachmentKind, SearchRequest } from '@arcmail/api';

export type Sort = 'relevance' | 'newest' | 'oldest';

export type Filters = {
  q: string;
  from: string;
  to: string;
  /** Jours `aaaa-mm-jj`, bornes incluses. */
  after: string;
  before: string;
  attachment: boolean;
  kind: AttachmentKind | '';
  /** En Mo. */
  min: string;
  max: string;
  account: number | null;
  archive: number | null;
  folder: number | null;
  sort: Sort | null;
};

export const emptyFilters: Filters = {
  q: '',
  from: '',
  to: '',
  after: '',
  before: '',
  attachment: false,
  kind: '',
  min: '',
  max: '',
  account: null,
  archive: null,
  folder: null,
  sort: null,
};

export const KINDS: readonly AttachmentKind[] = [
  'pdf',
  'document',
  'spreadsheet',
  'presentation',
  'image',
  'audio',
  'video',
  'archive',
  'email',
  'calendar',
  'other',
];

export type Params = Readonly<Record<string, string | undefined>>;

const day = (v: string | undefined) => (v && /^\d{4}-\d{2}-\d{2}$/.test(v) ? v : '');
const size = (v: string | undefined) => (v && /^\d+(\.\d+)?$/.test(v) ? v : '');
const id = (v: string | undefined) => (v && /^\d+$/.test(v) && Number(v) > 0 ? Number(v) : null);

export function parseFilters(p: Params): Filters {
  return {
    q: p.q ?? '',
    from: p.from ?? '',
    to: p.to ?? '',
    after: day(p.after),
    before: day(p.before),
    attachment: p.att === '1',
    kind: KINDS.find((k) => k === p.kind) ?? '',
    min: size(p.min),
    max: size(p.max),
    account: id(p.account),
    archive: id(p.archive),
    folder: id(p.folder),
    sort: p.sort === 'relevance' || p.sort === 'newest' || p.sort === 'oldest' ? p.sort : null,
  };
}

export function filterParams(f: Filters): Record<string, string> {
  const out: Record<string, string> = {};
  const put = (k: string, v: string | number | null) => {
    if (v !== null && v !== '') out[k] = String(v);
  };
  put('q', f.q);
  put('from', f.from);
  put('to', f.to);
  put('after', f.after);
  put('before', f.before);
  if (f.attachment) out.att = '1';
  put('kind', f.kind);
  put('min', f.min);
  put('max', f.max);
  put('account', f.account);
  put('archive', f.archive);
  put('folder', f.folder);
  put('sort', f.sort);
  return out;
}

/** Les filtres posés en dehors des mots : la pastille du bouton des filtres. */
export function activeCount(f: Filters): number {
  return [
    f.from,
    f.to,
    f.after || f.before,
    f.attachment || f.kind,
    f.min || f.max,
    f.account,
    f.archive,
    f.folder,
  ].filter(Boolean).length;
}

export const isEmpty = (f: Filters) => !f.q.trim() && activeCount(f) === 0;

/** Sans choix : la pertinence quand il y a des mots, sinon le plus récent d'abord. */
export const sortOf = (f: Filters): Sort => f.sort ?? (f.q.trim() ? 'relevance' : 'newest');

const MB = 1_000_000;

export function toRequest(f: Filters, cursor: string | null, limit: number): SearchRequest {
  // Les bornes sont des jours à l'heure du navigateur.
  const at = (d: string, end: boolean) => new Date(`${d}T${end ? '23:59:59.999' : '00:00:00'}`).toISOString();
  return {
    text: f.q.trim(),
    sort: sortOf(f),
    limit,
    ...(cursor ? { cursor } : {}),
    ...(f.from ? { from: f.from } : {}),
    ...(f.to ? { to: f.to } : {}),
    ...(f.after ? { date_from: at(f.after, false) } : {}),
    ...(f.before ? { date_to: at(f.before, true) } : {}),
    // Un type de pièce n'a de sens qu'avec une pièce.
    ...(f.attachment || f.kind ? { has_attachment: true } : {}),
    ...(f.kind ? { attachment_kinds: [f.kind] } : {}),
    ...(f.min ? { size_min: Math.round(Number(f.min) * MB) } : {}),
    ...(f.max ? { size_max: Math.round(Number(f.max) * MB) } : {}),
    ...(f.account ? { accounts: [f.account] } : {}),
    ...(f.archive ? { archives: [f.archive] } : {}),
    ...(f.folder ? { folders: [f.folder] } : {}),
    // Les champs omis prennent leur défaut côté serveur ; le type généré les croit obligatoires.
  } as SearchRequest;
}

/** Les mots à surligner : ceux de la recherche (sans les exclus) et des correspondants. */
export function termsOf(f: Filters): string[] {
  const words = [...(f.q.match(/-?"[^"]*"|\S+/g) ?? []), f.from, f.to];
  return [
    ...new Set(
      words
        .filter((w) => !w.startsWith('-'))
        .map((w) => w.replace(/^"|"$/g, '').replace(/\*$/, '').trim())
        .filter((w) => w.length > 1),
    ),
  ];
}

export type Period = 'any' | 'today' | '7d' | '30d' | 'custom';

export function isoDay(d: Date): string {
  const two = (n: number) => String(n).padStart(2, '0');
  return `${d.getFullYear()}-${two(d.getMonth() + 1)}-${two(d.getDate())}`;
}

function daysAgo(now: Date, n: number) {
  return isoDay(new Date(now.getFullYear(), now.getMonth(), now.getDate() - n));
}

const starts: Record<'today' | '7d' | '30d', number> = { today: 0, '7d': 6, '30d': 29 };

export function periodOf(f: Filters, now: Date): Period {
  if (!f.after && !f.before) return 'any';
  if (!f.before) {
    for (const [name, n] of Object.entries(starts)) if (f.after === daysAgo(now, n)) return name as Period;
  }
  return 'custom';
}

export function withPeriod(f: Filters, period: Period, now: Date): Filters {
  if (period === 'custom') return f;
  if (period === 'any') return { ...f, after: '', before: '' };
  return { ...f, after: daysAgo(now, starts[period]), before: '' };
}
