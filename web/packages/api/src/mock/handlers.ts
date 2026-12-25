// Le faux serveur : les routes de docs/openapi.json sur les données de data.ts, session comprise. Un état de
// démonstration se choisit dans l'adresse : `?mock=empty`, `?mock=error`, `?mock=slow` (`?mock=` pour revenir).
import { delay, HttpResponse, http, type RequestHandler } from 'msw';
import type { Me, Role, SearchHit, SearchRequest, Stats } from '../types.ts';
import { cleanupHandlers } from './cleanup.ts';
import { type ComptesContext, comptesHandlers } from './comptes.ts';
import { buildData, type Data, type MockArchive, type MockMessage, type MockUser, NOW } from './data.ts';
import { expiryHandlers } from './expiry.ts';
import { servesConsultation } from './port.ts';
import { mustEnroll, twoFactorHandlers } from './two-factor.ts';

export type Scenario = '' | 'empty' | 'error' | 'slow' | 'fresh' | 'refused' | 'restored';

let data: Data = buildData();
let sessionUser: string | null = null;
// Des données de plus, ajoutées par un écran (voir reading.ts), reprises à chaque remise à zéro.
let extend: (d: Data) => void = () => {};

export function extendData(more: (d: Data) => void) {
  extend = more;
  data = buildData();
  extend(data);
}
let scenario: Scenario = '';
const SESSION_KEY = 'arcmail.mock.session';

/** Les essais : repartir de données neuves, éventuellement déjà connecté. */
export function resetMock(options: { user?: string | null; scenario?: Scenario } = {}) {
  data = buildData();
  extend(data);
  setSession(options.user ?? null);
  scenario = options.scenario ?? '';
}

/** Les routes d'à côté (liste.ts) : les données et la session en cours. */
export const mockState = () => ({ data, user: currentUser(), scenario });
/** Les autres fichiers de routes : les données courantes et l'état de démonstration. */
export const mockData = () => data;
export const mockScenario = () => scenario;

export function setScenario(next: Scenario) {
  scenario = next;
}

// Dans le navigateur, la session tient dans l'onglet : un rechargement ne déconnecte pas.
function setSession(login: string | null) {
  sessionUser = login;
  try {
    if (login) globalThis.sessionStorage?.setItem(SESSION_KEY, login);
    else globalThis.sessionStorage?.removeItem(SESSION_KEY);
  } catch {}
}
function currentUser(): MockUser | undefined {
  let login = sessionUser;
  try {
    login ??= globalThis.sessionStorage?.getItem(SESSION_KEY) ?? null;
  } catch {}
  return data.users.find((u) => u.login === login && !u.disabled);
}

const API = '*/api/v1';
const T = `${API}/tenants/:tenant`;

export const fail = (status: number, code: string, message: string) =>
  HttpResponse.json({ error: { code, message } }, { status });
const notFound = () => fail(404, 'not_found', 'introuvable');
export const none = (status = 204) => new HttpResponse(null, { status });
export const json = (body: unknown, status = 200) => HttpResponse.json(body as never, { status });

type Ctx = {
  user: MockUser;
  role: Role | null;
  tenant: string;
  params: Record<string, string>;
  query: URLSearchParams;
  request: Request;
  body: <B>() => Promise<B>;
};
type Handle = (ctx: Ctx) => Response | Promise<Response>;

/** Une route sous session : contrôle l'en-tête, la session et l'appartenance au client. */
export function route(
  method: 'get' | 'post' | 'put' | 'patch' | 'delete',
  path: string,
  handle: Handle,
): RequestHandler {
  return http[method](path, async ({ request, params }) => {
    if (method !== 'get' && request.headers.get('x-arcmail-client') !== 'web') {
      return fail(403, 'bad_origin', 'origine de la requête refusée');
    }
    const user = currentUser();
    if (!user) return fail(401, 'unauthorized', 'session absente');
    if (scenario === 'slow') await delay(2500);
    if (scenario === 'error' && !path.endsWith('/auth/me') && !path.endsWith('/tenants')) {
      return fail(500, 'internal', 'erreur interne');
    }
    const tenant = String(params.tenant ?? '');
    if (tenant && !user.instance_admin && !user.tenants.includes(tenant)) return notFound();
    return handle({
      user,
      role: user.instance_admin ? 'admin' : (user.role ?? null),
      tenant,
      params: params as Record<string, string>,
      query: new URL(request.url).searchParams,
      request,
      body: <B>() => request.json() as Promise<B>,
    });
  });
}

const list = <V>(items: V[]) => (scenario === 'empty' ? [] : items);

const visibleAccounts = (c: Ctx) =>
  data.accounts.filter((a) => a.tenant === c.tenant && (c.role !== 'user' || c.user.accounts.includes(a.id)));

/** Comme le serveur : ni en pause, ni pour un compte alimenté par import seulement. */
const withSyncs = (a: MockArchive) => ({
  ...a,
  syncs: a.state === 'active' && !a.import_only && !!data.accounts.find((x) => x.id === a.account)?.server,
});

/** Le serveur et l'identifiant IMAP ne regardent que les administrateurs. */
const redacted = <A extends { server?: unknown }>(c: Ctx, account: A) => {
  const shown = !servesConsultation() && (c.role === 'admin' || c.user.instance_admin);
  return { ...account, imap: Boolean(account.server), server: shown ? account.server : null };
};

const visibleArchives = (c: Ctx) => {
  const ids = new Set(visibleAccounts(c).map((a) => a.id));
  return data.archives.filter((a) => a.tenant === c.tenant && ids.has(a.account));
};

function archiveOf(c: Ctx) {
  return visibleArchives(c).find((a) => a.id === Number(c.params.archive));
}

function messageOf(c: Ctx): MockMessage | undefined {
  const m = data.messages[Number(c.params.message) - 1];
  return m && m.tenant === c.tenant && visibleAccounts(c).some((a) => a.id === m.account) ? m : undefined;
}

const newestFirst = (a: MockMessage, b: MockMessage) =>
  a.date < b.date ? 1 : a.date > b.date ? -1 : b.id - a.id;

const summary = (m: MockMessage) => ({
  id: m.id,
  instance: m.id,
  archive: m.archive,
  folder: m.folder,
  date: m.date,
  sent_at: m.sent_at ?? null,
  subject: m.subject,
  from: m.from,
  to: m.to,
  thread_key: m.thread_key,
  thread_count: data.messages.filter((x) => x.thread_key === m.thread_key).length,
  size: m.size,
  flags: m.flags,
  has_attachments: m.attachments.length > 0,
});

function page(c: Ctx, messages: MockMessage[]) {
  const all = messages.sort(newestFirst);
  const start = Number(c.query.get('cursor') ?? 0);
  const limit = Math.min(Number(c.query.get('limit') ?? 50), 200);
  const next = start + limit < all.length ? String(start + limit) : null;
  return json({ items: all.slice(start, start + limit).map(summary), next });
}

function stats(messages: MockMessage[]): Stats {
  const original = messages.reduce((n, m) => n + m.size, 0);
  return { messages: messages.length, original_bytes: original, stored_bytes: Math.round(original * 0.38) };
}

const fold = (s: string) => s.normalize('NFD').replace(/\p{M}/gu, '').toLowerCase();
const addresses = (list: { name?: string | null; address: string }[]) =>
  list.map((a) => `${a.name ?? ''} ${a.address}`).join(' ');

/** Un extrait autour du premier mot trouvé, les mots marqués. */
function excerpt(text: string, words: string[]) {
  const plain = text.replace(/\s+/g, ' ');
  const folded = fold(plain);
  const at = Math.max(
    0,
    Math.min(...words.map((w) => folded.indexOf(w)).filter((i) => i >= 0), plain.length),
  );
  const part = plain.slice(Math.max(0, at - 50), at + 110);
  const marks = words.map((w) => w.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')).join('|');
  const segments = part
    .split(new RegExp(`(${marks})`, 'i'))
    .filter(Boolean)
    .map((t) => ({ text: t, highlight: words.includes(fold(t)) }));
  return { segments };
}

function search(c: Ctx, q: SearchRequest) {
  const accounts = new Set(visibleAccounts(c).map((a) => a.id));
  const words = fold(q.text ?? '')
    .split(/\s+/)
    .filter(Boolean);
  const found = data.messages.filter((m) => {
    if (m.tenant !== c.tenant || !accounts.has(m.account)) return false;
    if (q.accounts?.length && !q.accounts.includes(m.account)) return false;
    if (q.archives?.length && !q.archives.includes(m.archive)) return false;
    if (q.folders?.length && !q.folders.includes(m.folder)) return false;
    if (q.from && !fold(addresses(m.from)).includes(fold(q.from))) return false;
    if (q.to && !fold(addresses([...m.to, ...m.cc])).includes(fold(q.to))) return false;
    if (q.date_from && m.date < q.date_from) return false;
    if (q.date_to && m.date.slice(0, q.date_to.length) > q.date_to) return false;
    if (q.size_min && m.size < q.size_min) return false;
    if (q.size_max && m.size > q.size_max) return false;
    if (q.has_attachment !== null && q.has_attachment !== undefined) {
      if (m.attachments.length > 0 !== q.has_attachment) return false;
    }
    if (
      q.attachment_kinds?.length &&
      !m.attachments.some((a) => q.attachment_kinds?.includes(a.kind as never))
    ) {
      return false;
    }
    if (words.length === 0) return true;
    const hay = fold(
      `${m.subject} ${addresses(m.from)} ${m.text} ${m.attachments.map((a) => a.filename).join(' ')}`,
    );
    return words.every((w) => hay.includes(w));
  });
  found.sort(q.sort === 'oldest' ? (a, b) => -newestFirst(a, b) : newestFirst);
  const start = Number(q.cursor ?? 0);
  const limit = Math.min(q.limit ?? 50, 200);
  const hits: SearchHit[] = found.slice(start, start + limit).map((m) => ({
    id: m.id,
    date: m.date,
    subject: m.subject,
    from: m.from,
    to: m.to,
    size: m.size,
    has_attachments: m.attachments.length > 0,
    instances: m.instances,
    score: 1,
    excerpt: words.length ? excerpt(m.text, words) : null,
  }));
  const next = start + limit < found.length ? String(start + limit) : null;
  return { complete: true, total: found.length, hits, next };
}

function eml(m: MockMessage): string {
  const show = (list: MockMessage['from']) => list.map((a) => `"${a.name}" <${a.address}>`).join(', ');
  return [
    `Message-ID: ${m.message_id}`,
    `Date: ${new Date(m.date).toUTCString()}`,
    `From: ${show(m.from)}`,
    `To: ${show(m.to)}`,
    `Subject: ${m.subject}`,
    'MIME-Version: 1.0',
    'Content-Type: text/plain; charset=utf-8',
    '',
    m.text,
  ].join('\r\n');
}

const escapeHtml = (s: string) => s.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;');

/** La page d'un corps de mail, comme le serveur la rend : sans script, images distantes bloquées. */
/** Inter, à l'adresse fixe que l'application livre pour la page de rendu. */
export const INTER_FACE =
  '@font-face{font-family:"Inter Variable";font-weight:100 900;font-display:swap;src:url(/fonts/inter-latin-wght-normal.woff2) format("woff2")}';

function renderPage(m: MockMessage, query: URLSearchParams) {
  const images = query.get('remote_images') === '1';
  const lightOnly = m.html !== null && m.id % 17 === 0;
  const dark = query.get('theme') !== 'light' && (!lightOnly || query.get('invert') === '1');
  const remote = /<img [^>]*src="https?:[^>]*>/g;
  let body = m.html ?? `<pre>${escapeHtml(m.text)}</pre>`;
  const blocked = images ? 0 : (body.match(remote)?.length ?? 0);
  if (!images) body = body.replace(remote, '');
  const meta = { 'remote-images': String(blocked), 'light-only': lightOnly ? '1' : '0', truncated: '0' };
  const metas = Object.entries(meta)
    .map(([k, v]) => `<meta name="arcmail-${k}" content="${v}">`)
    .join('');
  const csp = `default-src 'none'; style-src 'unsafe-inline'; img-src data:${images ? ' https:' : ''}`;
  const ground = lightOnly && !dark ? '#ffffff' : 'transparent';
  const ink = dark ? '#d4d7dc' : '#1c1f23';
  const style = `${INTER_FACE}html{color-scheme:${dark ? 'dark' : 'light'}}body{margin:0;background:${ground};color:${ink};font:14px/1.55 "Inter Variable",system-ui,sans-serif;overflow-wrap:anywhere}p{margin:0 0 12px}pre{margin:0;font:inherit;white-space:pre-wrap}`;
  return HttpResponse.html(
    `<!doctype html><html lang="fr"><head><meta charset="utf-8"><meta http-equiv="Content-Security-Policy" content="${csp}">${metas}<style>${style}</style></head><body>${body}</body></html>`,
    { headers: Object.fromEntries(Object.entries(meta).map(([k, v]) => [`arcmail-${k}`, v])) },
  );
}

const PDF = `%PDF-1.4\n1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj\n2 0 obj<</Type/Pages/Kids[3 0 R]/Count 1>>endobj\n3 0 obj<</Type/Page/Parent 2 0 R/MediaBox[0 0 595 842]>>endobj\ntrailer<</Root 1 0 R>>\n%%EOF\n`;
const PNG =
  'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkaPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==';

function file(name: string, type: string, content: BlobPart) {
  return new HttpResponse(new Blob([content], { type }), {
    headers: { 'content-type': type, 'content-disposition': `attachment; filename="${name}"` },
  });
}

let nextId = 1000;

const shared: ComptesContext = {
  route,
  data: () => data,
  list,
  visibleAccounts,
  visibleArchives,
  fail,
  json,
  none,
};

export const handlers: RequestHandler[] = [
  // La vue d'ensemble et les comptes de l'administration (comptes.ts) passent avant les réponses de base.
  ...cleanupHandlers(shared),
  ...comptesHandlers(shared),
  ...expiryHandlers(shared),
  http.get('*/healthz', () => json({ status: 'ok' })),
  http.get('*/readyz', () => json({ status: 'ready' })),

  // Session
  http.post(`${API}/auth/login`, async ({ request }) => {
    const { login, password } = (await request.json()) as { login: string; password: string };
    const user = data.users.find((u) => u.login === login && !u.disabled);
    if (!user || user.password !== password) return fail(401, 'bad_credentials', 'identifiants refusés');
    const step = user.two_factor ? 'code' : mustEnroll(data, user) ? 'enroll' : null;
    if (step) {
      const expires = new Date(Date.now() + 300_000).toISOString();
      return json({ step, challenge: `arcc_${step}_${user.login}`, expires_at: expires }, 202);
    }
    setSession(user.login);
    const session = { user_id: user.id, expires_at: new Date(NOW + 43_200_000).toISOString() };
    // Avec l'en-tête des interfaces, le jeton reste dans le cookie.
    return json(request.headers.get('x-arcmail-client') === 'web' ? session : { ...session, token: 'jeton' });
  }),
  ...twoFactorHandlers({ api: API, now: NOW, data: () => data, route, fail, json, none, setSession }),
  route('post', `${API}/auth/logout`, () => {
    setSession(null);
    return none();
  }),
  route('get', `${API}/auth/me`, ({ user }) => {
    const me: Me = {
      id: user.id,
      kind: 'user',
      login: user.login,
      instance_admin: user.instance_admin,
      tenants: data.tenants
        .filter((t) => user.instance_admin || user.tenants.includes(t.id))
        .map((t) => ({ id: t.id, name: t.name, role: user.role ?? null })),
    };
    return json(me);
  }),
  route('put', `${API}/auth/password`, async ({ user, body }) => {
    const change = await body<{ current: string; new: string }>();
    // Comme le serveur : le nouveau d'abord, puis l'actuel (422, la session reste bonne) ; réussi, toutes les
    // sessions tombent, celle-ci comprise.
    const length = [...change.new].length;
    if (length < 12 || length > 1024) {
      return fail(
        422,
        'invalid_value',
        'valeur refusée : le mot de passe doit faire de 12 à 1024 caractères',
      );
    }
    if (change.current !== user.password) return fail(422, 'invalid_value', 'mot de passe actuel incorrect');
    user.password = change.new;
    setSession(null);
    return none();
  }),

  // Consultation
  route('get', `${API}/tenants`, ({ user }) =>
    json(data.tenants.filter((t) => user.instance_admin || user.tenants.includes(t.id))),
  ),
  route('get', T, (c) => {
    const t = data.tenants.find((x) => x.id === c.tenant);
    return t ? json(t) : notFound();
  }),
  route('get', `${T}/accounts`, (c) => json(list(visibleAccounts(c).map((a) => redacted(c, a))))),
  route('get', `${T}/account-directory`, (c) => {
    if (c.role === 'user') return fail(403, 'forbidden', 'accès refusé');
    const own = data.accounts.filter((a) => a.tenant === c.tenant);
    const archivesOf = (account: number) =>
      data.archives.filter((a) => a.account === account).map(({ id, name }) => ({ id, name }));
    return json(list(own.map(({ id, name, address }) => ({ id, name, address, archives: archivesOf(id) }))));
  }),
  route('get', `${T}/accounts/:account`, (c) => {
    const a = visibleAccounts(c).find((x) => x.id === Number(c.params.account));
    return a ? json(redacted(c, a)) : notFound();
  }),
  route('get', `${T}/archives`, (c) => {
    const account = c.query.get('account');
    const own = visibleArchives(c).filter((a) => !account || a.account === Number(account));
    return json(list(own.map(withSyncs)));
  }),
  route('get', `${T}/archives/:archive`, (c) => {
    const a = archiveOf(c);
    return a ? json(withSyncs(a)) : notFound();
  }),
  route('get', `${T}/archives/:archive/folders`, (c) => {
    const a = archiveOf(c);
    if (!a) return notFound();
    const count = (folder: number) => data.messages.filter((m) => m.folder === folder).length;
    return json(
      list(data.folders.filter((f) => f.archive === a.id).map((f) => ({ ...f, messages: count(f.id) }))),
    );
  }),
  route('get', `${T}/archives/:archive/messages`, (c) => {
    const a = archiveOf(c);
    if (!a) return notFound();
    const folder = c.query.get('folder');
    const thread = c.query.get('thread');
    return page(
      c,
      list(data.messages)
        .filter((m) => m.archive === a.id)
        .filter((m) => !folder || m.folder === Number(folder))
        .filter((m) => !thread || m.thread_key === thread),
    );
  }),
  route('get', `${T}/messages`, (c) => {
    const accounts = new Set(visibleAccounts(c).map((a) => a.id));
    const account = c.query.get('account');
    return page(
      c,
      list(data.messages).filter(
        (m) =>
          m.tenant === c.tenant && accounts.has(m.account) && (!account || m.account === Number(account)),
      ),
    );
  }),
  route('get', `${T}/messages/:message`, (c) => {
    const m = messageOf(c);
    if (!m) return notFound();
    const { tenant, account, archive, folder, date, flags, text, html, ...message } = m;
    return json(message);
  }),
  route('get', `${T}/messages/:message/text`, (c) => {
    const m = messageOf(c);
    return m ? json({ text: m.text }) : notFound();
  }),
  route('get', `${T}/messages/:message/render`, (c) => {
    const m = messageOf(c);
    return m ? renderPage(m, c.query) : notFound();
  }),
  route('get', `${T}/messages/:message/headers`, (c) => {
    const m = messageOf(c);
    if (!m) return notFound();
    const headers = eml(m)
      .split('\r\n\r\n')[0]
      ?.split('\r\n')
      .map((line) => {
        const at = line.indexOf(':');
        return { name: line.slice(0, at), value: line.slice(at + 1).trim() };
      });
    return json({ headers, truncated: false });
  }),
  route('get', `${T}/messages/:message/attachments.zip`, (c) => {
    const m = messageOf(c);
    return m?.attachments.length
      ? file(`pieces-${m.id}.zip`, 'application/zip', 'archive d’essai')
      : notFound();
  }),
  route('get', `${T}/messages/:message/raw`, (c) => {
    const m = messageOf(c);
    return m ? file(`message-${m.id}.eml`, 'message/rfc822', eml(m)) : notFound();
  }),
  route('get', `${T}/messages/:message/attachments/:ordinal`, (c) => {
    const a = messageOf(c)?.attachments[Number(c.params.ordinal)];
    if (!a) return notFound();
    const name = a.filename ?? 'piece';
    // En ligne : images, PDF et texte, avec un contenu lisible par le navigateur.
    if (a.kind === 'image')
      return file(
        name,
        'image/png',
        Uint8Array.from(atob(PNG), (x) => x.charCodeAt(0)),
      );
    if (a.kind === 'pdf') return file(name, a.content_type, PDF);
    return file(name, a.content_type, `Contenu d'essai : ${a.filename}\n`);
  }),
  route('post', `${T}/search`, async (c) => {
    const q = await c.body<SearchRequest>();
    return json(scenario === 'empty' ? { complete: true, total: 0, hits: [], next: null } : search(c, q));
  }),
  route('post', `${T}/export`, () => file('export.zip', 'application/zip', 'export d’essai')),

  // Statistiques, alertes, activité
  route('get', `${T}/stats`, (c) => json(stats(data.messages.filter((m) => m.tenant === c.tenant)))),
  route('get', `${T}/accounts/:account/stats`, (c) =>
    json(stats(data.messages.filter((m) => m.tenant === c.tenant && m.account === Number(c.params.account)))),
  ),
  route('get', `${T}/archives/:archive/stats`, (c) =>
    json(stats(data.messages.filter((m) => m.tenant === c.tenant && m.archive === Number(c.params.archive)))),
  ),
  route('get', `${T}/backlog`, () => json({ extraction: 0, index: 12, journal: 0 })),
  route('get', `${T}/jobs`, (c) => json(list(data.jobs.filter((j) => j.tenant === c.tenant)))),
  route('get', `${T}/journal`, (c) => {
    const from = Number(c.query.get('from') ?? 0);
    const limit = Math.min(Number(c.query.get('limit') ?? 50), 500);
    const kind = c.query.get('kind');
    const actor = c.query.get('actor');
    const all = list(data.journal).filter(
      (e) =>
        e.tenant === c.tenant &&
        e.seq >= from &&
        (!kind || e.kind === kind) &&
        (!actor || e.actor_id === actor),
    );
    return json({ entries: all.slice(0, limit), next: all[limit]?.seq ?? null });
  }),
  route('get', `${T}/extraction-failures`, () => json([])),

  // Synchronisation, imports
  route('get', `${T}/archives/:archive/sync`, (c) => {
    const a = archiveOf(c);
    if (!a) return notFound();
    const state = a.state === 'paused' ? 'paused' : a.account === 4 ? 'credentials_refused' : 'idle';
    return json({ state, progress: null, last_run: data.syncRuns.find((r) => r.archive === a.id) ?? null });
  }),
  route('get', `${T}/archives/:archive/sync/runs`, (c) =>
    json(list(data.syncRuns.filter((r) => r.archive === Number(c.params.archive)))),
  ),
  route('post', `${T}/archives/:archive/sync`, () => none(202)),
  route('delete', `${T}/archives/:archive/sync`, () => json({ cancelled: true })),
  route('put', `${T}/archives/:archive/paused`, async (c) => {
    const a = archiveOf(c);
    if (!a) return notFound();
    a.state = (await c.body<{ paused: boolean }>()).paused ? 'paused' : 'active';
    return none();
  }),
  route('get', `${T}/archives/:archive/failures`, (c) =>
    json(
      list(
        Number(c.params.archive) === 1
          ? [
              {
                id: 1,
                folder: 1,
                origin: 'UID 4812',
                reason: 'Message refusé par le serveur IMAP.',
                attempts: 5,
                permanent: false,
                first_at: '2026-12-03T02:00:00Z',
                last_at: '2026-12-22T08:00:00Z',
              },
            ]
          : [],
      ),
    ),
  ),
  route('post', `${T}/archives/:archive/failures/:failure/retry`, () => none()),
  route('post', `${T}/archives/:archive/size-mismatches/acknowledge`, () => none()),
  route('post', `${T}/archives/:archive/import`, () =>
    json({
      found: 42,
      stored: 40,
      already_present: 2,
      deduplicated: 0,
      cancelled: false,
      escaped_lines_kept: 0,
      failures: [],
      warnings: [],
      ignored: [],
    }),
  ),
  route('post', `${T}/accounts/:account/test`, () =>
    json({ capabilities: ['IMAP4rev1', 'UIDPLUS'], folders: [['INBOX'], ['Envoyés']] }),
  ),

  // Comptes, archives, clients
  route('post', `${API}/tenants`, async (c) => {
    const { name } = await c.body<{ name: string }>();
    const id = `t-${++nextId}`;
    data.tenants.push({ id, name, created_at: new Date().toISOString() });
    return json({ id }, 201);
  }),
  route('patch', T, async (c) => {
    const t = data.tenants.find((x) => x.id === c.tenant);
    if (t) t.name = (await c.body<{ name: string }>()).name;
    return none();
  }),
  route('delete', T, (c) => {
    data.tenants = data.tenants.filter((x) => x.id !== c.tenant);
    return none();
  }),
  route('post', `${T}/accounts`, async (c) => {
    const input = await c.body<{ name: string; address: string }>();
    const id = ++nextId;
    const now = new Date().toISOString();
    data.accounts.push({
      ...input,
      id,
      tenant: c.tenant,
      created_at: now,
      updated_at: now,
      credentials_refused: false,
    });
    return json({ id }, 201);
  }),
  route('put', `${T}/accounts/:account`, async (c) => {
    const a = visibleAccounts(c).find((x) => x.id === Number(c.params.account));
    if (!a) return notFound();
    const { password, ...input } = await c.body<Record<string, unknown>>();
    Object.assign(a, input);
    return none();
  }),
  route('get', `${T}/accounts/:account/deletion-check`, (c) => {
    const account = Number(c.params.account);
    const total = data.messages.filter((m) => m.account === account).length;
    const held = data.holds.some(
      (h) => !h.released_at && h.tenant === c.tenant && (h.whole || h.account === account),
    );
    return json({
      total,
      blocked: total,
      held,
      allowed: false,
      first_possible: '2031-12-31T23:59:59Z',
      only_copies: 0,
    });
  }),
  route('get', `${T}/archives/:archive/deletion-check`, (c) => {
    const total = data.messages.filter((m) => m.archive === Number(c.params.archive)).length;
    const imported = Number(c.params.archive) === 3;
    return json({
      total,
      blocked: imported ? 0 : total,
      held: false,
      allowed: imported,
      first_possible: imported ? null : '2031-12-31T23:59:59Z',
      only_copies: 0,
    });
  }),
  route('delete', `${T}/accounts/:account`, () => none(202)),
  route('delete', `${T}/archives/:archive`, () => none(202)),
  route('post', `${T}/accounts/:account/archives`, async (c) => {
    const input = await c.body<{ name: string; import_only?: boolean }>();
    const id = ++nextId;
    const server = Boolean(data.accounts.find((a) => a.id === Number(c.params.account))?.server);
    const importOnly = input.import_only ?? data.archives.some((a) => a.account === Number(c.params.account));
    data.archives.push({
      ...input,
      id,
      account: Number(c.params.account),
      tenant: c.tenant,
      state: 'active',
      import_only: importOnly,
      syncs: server && !importOnly,
      include_folders: [],
      exclude_folders: [],
      created_at: new Date().toISOString(),
    });
    return json({ id }, 201);
  }),
  route('put', `${T}/archives/:archive`, async (c) => {
    const a = archiveOf(c);
    if (!a) return notFound();
    Object.assign(a, await c.body<object>());
    return none();
  }),

  // Utilisateurs et jetons
  route('get', `${API}/users`, (c) => json(list(data.users.map((u) => publicUser(c.user, u))))),
  route('post', `${API}/users`, async (c) => addUser(await c.body(), [])),
  route('patch', `${API}/users/:user`, async (c) => {
    const u = data.users.find((x) => x.id === c.params.user);
    if (u) Object.assign(u, await c.body<object>());
    return none();
  }),
  route('delete', `${API}/users/:user`, (c) => {
    data.users = data.users.filter((x) => x.id !== c.params.user);
    return none();
  }),
  route('get', `${T}/users`, (c) =>
    json(list(data.users.filter((u) => u.tenants.includes(c.tenant)).map((u) => publicUser(c.user, u)))),
  ),
  route('post', `${T}/users`, async (c) => addUser(await c.body(), [c.tenant])),
  route('put', `${T}/users/:user/role`, async (c) => {
    const u = data.users.find((x) => x.id === c.params.user);
    if (u) Object.assign(u, await c.body<object>());
    return none();
  }),
  route('delete', `${T}/users/:user/role`, (c) => {
    const u = data.users.find((x) => x.id === c.params.user);
    if (u) u.tenants = u.tenants.filter((t) => t !== c.tenant);
    return none();
  }),
  route('get', `${T}/tokens`, (c) => json(list(data.tokens.filter((t) => t.tenant === c.tenant)))),
  route('post', `${T}/tokens`, async (c) => {
    const input = await c.body<{ name: string; role: Role }>();
    const id = `tok-${++nextId}`;
    data.tokens.push({
      ...input,
      id,
      tenant: c.tenant,
      accounts: [],
      suspended: false,
      created_by: c.user.login,
      created_at: new Date().toISOString(),
    });
    return json({ id, token: `arc_essai_${id}_9f2c4b7a1d` }, 201);
  }),
  route('delete', `${T}/tokens/:token`, (c) => {
    const t = data.tokens.find((x) => x.id === c.params.token);
    if (t) t.revoked_at = new Date().toISOString();
    return none();
  }),

  // Conservation, contrôles
  route('get', `${T}/retention`, (c) =>
    json(data.retention.get(c.tenant) ?? { years: 10, fiscal_end_month: 12 }),
  ),
  route('put', `${T}/retention`, async (c) => {
    data.retention.set(c.tenant, await c.body());
    return none();
  }),
  route('get', `${T}/holds`, (c) =>
    json(
      list(
        data.holds
          .filter((h) => h.tenant === c.tenant)
          .map(({ tenant, whole, ...h }) => ({ ...h, tenant: Boolean(whole) })),
      ),
    ),
  ),
  route('post', `${T}/holds`, async (c) => {
    const input = await c.body<{ reason: string; account?: number; archive?: number; tenant?: boolean }>();
    const id = ++nextId;
    data.holds.push({
      id,
      reason: input.reason,
      account: input.account ?? null,
      archive: input.archive ?? null,
      whole: Boolean(input.tenant),
      tenant: c.tenant,
      created_at: new Date().toISOString(),
    });
    return json({ id }, 201);
  }),
  route('delete', `${T}/holds/:hold`, (c) => {
    const h = data.holds.find((x) => x.id === Number(c.params.hold));
    if (h) h.released_at = new Date().toISOString();
    return none();
  }),
  route('get', `${T}/rules`, () => json({ unconfirmed: null, confirmation: null })),
  route('post', `${T}/rules/confirm`, () => none()),
  route('get', `${T}/clock`, () => json({ status: 'ok', gap_seconds: 0, now: new Date().toISOString() })),
  route('get', `${API}/clock`, () => json([])),
  route('post', `${T}/verify/database`, () => json({ clean: true, problems: [] })),
  route('post', `${T}/verify/journal`, () =>
    json({
      clean: true,
      anomalies: [],
      entries: 120,
      seals: 31,
      last_seq: 120,
      head: '8c1f0a77d2b4',
      replaced: [],
    }),
  ),
  route('get', `${T}/accepted-losses`, () => json([])),
  route('get', `${API}/abandoned-tenants`, () => json([])),

  // Entretien, réglages
  route('get', `${T}/maintenance`, () =>
    json([
      task('seal', 'done', 8),
      task('scrub', 'done', 30),
      task('compact', 'partial', 55),
      task('recompress', null, 0),
    ]),
  ),
  route('post', `${T}/maintenance/:task`, () => none(202)),
  route('get', `${API}/maintenance/settings`, () => json(maintenance)),
  route('put', `${API}/maintenance/settings`, async (c) => {
    maintenance = await c.body();
    return json(maintenance);
  }),
  route('get', `${API}/settings`, () => json(data.settings)),
  route('patch', `${API}/settings`, async (c) => {
    Object.assign(data.settings, await c.body<object>());
    return json(data.settings);
  }),
  route('put', `${API}/settings/timestamp-password`, () => none()),
  http.post(`${API}/setup`, () => fail(401, 'bad_credentials', 'identifiants refusés')),
];

let maintenance = {
  enabled: true,
  load_percent: 50,
  window_hours: 4,
  backup: { destination: '/sauvegardes/arcmail', keep_days: 30 },
  anchors: { export_dir: '/sauvegardes/ancres', timestamp_user: null },
  compaction: { dead_percent: 20, max_dead_days: 90, min_small_packs: 4 },
  recompression: { enabled: false, level: 19, long_distance: true, block_size: 4_194_304 },
  scrub: { period_days: 30, sample_messages: 500 },
};

function task(name: string, outcome: string | null, hoursAgo: number) {
  const at = outcome ? new Date(NOW - hoursAgo * 3_600_000).toISOString() : null;
  return {
    task: name,
    outcome,
    detail: outcome === 'partial' ? 'Fenêtre close avant la fin.' : null,
    failures: 0,
    requested: false,
    running_since: null,
    last_started_at: at,
    last_finished_at: at,
    last_success_at: outcome === 'done' ? at : null,
    last_duration_ms: outcome ? 42_000 : 0,
    next_at: new Date(NOW + 16 * 3_600_000).toISOString(),
  };
}

function publicUser(caller: MockUser, { password, tenants, ...user }: MockUser) {
  // La règle du serveur : un administrateur de client n'agit que sur qui n'est que chez lui.
  const only = tenants.length === 1 ? tenants[0] : undefined;
  const manageable =
    caller.instance_admin ||
    (caller.role === 'admin' && !user.instance_admin && !!only && caller.tenants.includes(only));
  return { ...user, manageable };
}

function addUser(input: unknown, tenants: string[]) {
  const u = input as { login: string; password: string; role?: Role; accounts?: number[] };
  if (data.users.some((x) => x.login === u.login))
    return fail(409, 'login_taken', 'identifiant déjà utilisé');
  const id = `u-0000-${++nextId}`;
  data.users.push({
    id,
    login: u.login,
    password: u.password,
    role: u.role ?? null,
    accounts: u.accounts ?? [],
    tenants,
    instance_admin: false,
    disabled: false,
    two_factor: false,
    created_at: new Date().toISOString(),
  });
  return json({ id }, 201);
}
