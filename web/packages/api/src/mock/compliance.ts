// Conservation, sauvegardes et heure pour le faux serveur : un journal avec les vrais types d'événements, un
// fichier abîmé, une sauvegarde incomplète, un client dont l'heure est à confirmer, des tâches qui avancent.
// Ces routes passent avant celles de handlers.ts et refusent comme le serveur ce que le rôle interdit.
import { HttpResponse, type RequestHandler } from 'msw';
import type { Alert, JournalEntry, Role } from '../types.ts';
import { type Data, NOW } from './data.ts';
import { mockData, mockScenario, route } from './handlers.ts';

const API = '*/api/v1';
const T = `${API}/tenants/:tenant`;
const DAY = 86_400_000;
const HOUR = 3_600_000;
const iso = (ms: number) => new Date(ms).toISOString();

export const DAMAGED_PACK = '7d3a9c41-2b6e-4f0a-9c55-1a2b3c4d5e6f';

const fail = (status: number, code: string, message: string) =>
  HttpResponse.json({ error: { code, message } }, { status });
const json = (body: unknown, status = 200) => HttpResponse.json(body as never, { status });
const none = (status = 204) => new HttpResponse(null, { status });
const forbidden = () => fail(403, 'forbidden', 'droit manquant');
const list = <V>(items: V[]) => (mockScenario() === 'empty' ? [] : items);

type Entry = JournalEntry & { tenant: string };
type State = {
  journal: Entry[];
  behind: Set<string>;
  accepted: Map<string, string>;
  /** Heure de la demande, par tâche. */
  asked: Map<string, number>;
  backupAsked: number | null;
  backupDone: number | null;
  rules: Set<string>;
  resumed: boolean;
  reviewed: boolean;
};

const states = new WeakMap<Data, State>();

function state(): State {
  const data = mockData();
  let found = states.get(data);
  if (!found) {
    found = {
      journal: data.tenants.flatMap((t) => journal(data, t.id)),
      behind: new Set(data.tenants.slice(1).map((t) => t.id)),
      accepted: new Map(),
      asked: new Map(),
      backupAsked: null,
      backupDone: null,
      rules: new Set(),
      resumed: false,
      reviewed: false,
    };
    states.set(data, found);
  }
  return found;
}

/** Les essais : un client en attente de confirmation de ses règles, ou une heure de nouveau à confirmer. */
export function mockRulesUnconfirmed(tenant: string) {
  state().rules.add(tenant);
}

function journal(data: Data, tenant: string): Entry[] {
  const users = data.users.filter((u) => u.tenants.includes(tenant));
  const user = (n: number) => ({ actor_kind: 'user', actor_id: users[n % users.length]?.id ?? null });
  const system = { actor_kind: 'system', actor_id: null };
  const entries: Entry[] = [];
  const add = (
    at: number,
    kind: string,
    who: ReturnType<typeof user> | typeof system,
    body: unknown,
    raw?: number,
  ) => {
    const seq = entries.length + 1;
    entries.push({
      tenant,
      seq,
      at: iso(at),
      kind,
      ...who,
      data: body as never,
      hash: (seq * 2654435761).toString(16).padStart(12, '0').slice(0, 12),
      ...(raw ? { raw_ts: iso(raw) } : {}),
    });
  };
  // Un contrôle par mois, puis un mois d'activité heure par heure.
  for (let month = 9; month >= 1; month -= 1) {
    const at = NOW - month * 31 * DAY;
    add(at, 'scrub', system, {
      report: `${iso(at).slice(0, 10)}-${String(month).padStart(10, '0')}.json`,
      errors: month === 4 ? 2 : 0,
    });
  }
  for (let d = 28; d >= 0; d -= 1) {
    const start = NOW - d * DAY - 7 * HOUR;
    const sealed = iso(start - DAY).slice(0, 10);
    add(start, 'seal', system, { day: sealed, digest: 'a41f' });
    add(start + 60_000, 'anchored', system, { day: sealed, anchor: 'tsa' });
    add(start + HOUR, 'batch_archived', system, {
      archive: 1,
      folder: 1,
      count: 3 + (d % 9),
      digest: '9c2e',
    });
    if (d % 2 === 0)
      add(start + 2 * HOUR, 'connection', user(d), { user: null, success: d % 8 !== 0, ip: '192.0.2.14' });
    if (d % 3 === 0)
      add(start + 3 * HOUR, 'access', user(d + 1), {
        kind: 'search',
        archive: null,
        count: 4 + (d % 5),
        since: 0,
        until: 0,
      });
    if (d === 21) add(start + 4 * HOUR, 'retention_changed', user(1), { years_before: 8, years_after: 10 });
    if (d === 14) add(start + 4 * HOUR, 'hold_placed', user(1), { hold: '1', account: 2, archive: null });
    if (d === 9)
      add(start + 4 * HOUR, 'export', user(2), { archive: 1, format: 'mbox', count: 214, digest: 'be01' });
    if (d === 6)
      add(
        start + 5 * HOUR,
        'clock_advanced',
        system,
        { seconds: 93_600, accepted: false },
        start + 31 * HOUR,
      );
    if (d === 5)
      add(start + 4 * HOUR, 'deletion_refused', user(1), { archive: 2, reason: { code: 'legal_hold' } });
  }
  return entries;
}

function alerts(tenant: string | null): Alert[] {
  const data = mockData();
  const first = data.tenants[0]?.id;
  const base = { detail: '', count: 1, first_at: iso(NOW - 2 * DAY), last_at: iso(NOW - 3 * HOUR) };
  const extra: Alert[] = [];
  if (mockScenario() === 'restored' && !state().reviewed) {
    extra.push({
      ...base,
      tenant: null,
      severity: 'warning',
      kind: 'access_restored',
      subject: '',
      message: 'Accès à vérifier après une restauration.',
      detail: `${data.users.length} utilisateur(s) à relire, 1 jeton(s) d'API suspendu(s)`,
    });
  }
  if (held()) {
    extra.push({
      ...base,
      tenant: null,
      severity: 'warning',
      kind: 'backup_held',
      subject: '',
      message: 'Sauvegardes arrêtées : dossier à confirmer.',
    });
  } else {
    extra.push({
      ...base,
      tenant: null,
      severity: 'warning',
      kind: 'backup_failed',
      subject: '',
      message: 'La dernière sauvegarde est incomplète.',
    });
  }
  if (first && !state().accepted.has(DAMAGED_PACK)) {
    extra.push({
      ...base,
      tenant: first,
      severity: 'critical',
      kind: 'pack_damaged',
      subject: DAMAGED_PACK,
      message: 'Fichier d’archive abîmé.',
    });
  }
  // Comme le serveur : les alertes de l'instance ne reprennent pas celles des clients.
  return list([...data.alerts, ...extra].filter((a) => (a.tenant ?? null) === tenant));
}

const reads = (role: Role | null) => role === 'admin' || role === 'auditor';

function clockOf(tenant: string) {
  const behind = state().behind.has(tenant);
  return {
    now: new Date().toISOString(),
    status: behind ? 'behind' : 'sound',
    gap_seconds: behind ? 9 * 86_400 + 5400 : 0,
    message: null,
  };
}

function task(name: string, hoursAgo: number, key: string, outcome: 'done' | 'partial' | null) {
  const asked = state().asked.get(key);
  const age = asked === undefined ? null : Date.now() - asked;
  const running = age !== null && age >= 1000 && age < 6000;
  const finished = age !== null && age >= 6000;
  const at = finished
    ? new Date((asked as number) + 6000).toISOString()
    : outcome
      ? iso(NOW - hoursAgo * HOUR)
      : null;
  return {
    task: name,
    outcome: finished ? 'done' : outcome,
    detail: !finished && outcome === 'partial' ? 'Fenêtre close avant la fin.' : null,
    failures: 0,
    requested: age !== null && age < 1000,
    running_since: running ? new Date((asked as number) + 1000).toISOString() : null,
    last_started_at: at,
    last_finished_at: at,
    last_success_at: finished || outcome === 'done' ? at : null,
    last_duration_ms: at ? 42_000 : 0,
    next_at: iso(NOW + 16 * HOUR),
  };
}

const copies = (repaired: number) => ({
  checked: 212,
  oldest_check: iso(NOW - 26 * 24 * HOUR),
  repaired,
  last_repair: repaired ? iso(NOW - 56.5 * HOUR) : null,
  damaged: 0,
  damaged_snapshots: [],
});

/** L'instance vient d'une restauration : ses sauvegardes attendent une décision. */
const held = () =>
  mockScenario() === 'restored' && !state().resumed
    ? { reason: 'restored', destination: '/sauvegardes/arcmail' }
    : null;

function backup() {
  const s = state();
  if (mockScenario() === 'empty')
    return { ...task('backup', 0, 'backup', null), missing: [], copies: copies(0) };
  const age = s.backupAsked === null ? null : Date.now() - s.backupAsked;
  if (age !== null && age >= 6000) s.backupDone = (s.backupAsked as number) + 6000;
  // Chaque nuit à 02:00, heure de Zurich des essais : le faux réglage et la sauvegarde concordent.
  const view = { ...task('backup', 8.5, 'backup', 'done'), next_at: iso(NOW + 15.5 * HOUR) };
  const data = mockData();
  const missing = s.backupDone ? [] : data.tenants.slice(1).map((t) => ({ tenant: t.id, name: t.name }));
  return {
    ...view,
    detail: missing.length ? 'Un client ne s’ouvre pas.' : null,
    missing,
    copies: copies(1),
    held: held(),
  };
}

const loss = () => ({
  pack: DAMAGED_PACK,
  problems: ['bloc 3 illisible'],
  contents: 14,
  messages: 12,
  archives: [
    { archive: 1, messages: 9 },
    { archive: 2, messages: 3 },
  ],
  confirmation: 'perte-7d3a',
});

export const complianceHandlers: RequestHandler[] = [
  route('get', `${API}/alerts`, (c) => (c.user.instance_admin ? json(alerts(null)) : forbidden())),
  route('get', `${T}/alerts`, (c) => (c.role === 'user' ? forbidden() : json(alerts(c.tenant)))),

  route('put', `${T}/retention`, async (c) => {
    if (c.role !== 'admin') return forbidden();
    mockData().retention.set(c.tenant, await c.body());
    return none();
  }),
  route('post', `${T}/holds`, async (c) => {
    if (c.role !== 'admin') return forbidden();
    const input = await c.body<{ reason: string; account?: number; archive?: number; tenant?: boolean }>();
    const holds = mockData().holds;
    const id = holds.length + 1;
    holds.push({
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
    if (c.role !== 'admin') return forbidden();
    const hold = mockData().holds.find((h) => h.id === Number(c.params.hold));
    if (hold) hold.released_at = new Date().toISOString();
    return none();
  }),

  route('get', `${T}/journal`, (c) => {
    if (!reads(c.role)) return forbidden();
    const desc = c.query.get('order') === 'desc';
    const from = Number(c.query.get('from') ?? (desc ? Number.MAX_SAFE_INTEGER : 0));
    const limit = Math.min(Number(c.query.get('limit') ?? 100), 1000);
    const kinds = c.query.get('kind')?.split(',');
    const actor = c.query.get('actor');
    const since = c.query.get('since');
    const until = c.query.get('until');
    const all = list(state().journal).filter(
      (e) =>
        e.tenant === c.tenant &&
        (desc ? e.seq <= from : e.seq >= from) &&
        (!kinds || kinds.includes(e.kind)) &&
        (!actor || e.actor_id === actor) &&
        (!since || e.at >= since) &&
        (!until || e.at <= until),
    );
    if (desc) all.sort((a, b) => b.seq - a.seq);
    return json({ entries: all.slice(0, limit).map(({ tenant, ...e }) => e), next: all[limit]?.seq ?? null });
  }),
  route('post', `${T}/verify/journal`, (c) =>
    reads(c.role)
      ? json({
          clean: true,
          anomalies: [],
          entries: 18_420,
          seals: 1038,
          last_seq: 18_420,
          head: '8c1f0a77d2b4',
          replaced: [],
        })
      : forbidden(),
  ),
  route('post', `${T}/verify/database`, (c) =>
    c.role === 'admin' ? json({ clean: true, problems: [] }) : forbidden(),
  ),
  route('get', `${T}/scrub-reports/:name`, (c) =>
    reads(c.role)
      ? new HttpResponse('{"packs":128,"errors":0}', {
          headers: {
            'content-type': 'application/json',
            'content-disposition': `attachment; filename="${c.params.name}"`,
          },
        })
      : forbidden(),
  ),

  route('get', `${T}/maintenance`, (c) =>
    c.role === 'admin'
      ? json(
          list([
            task('seal', 8, `${c.tenant}:seal`, 'done'),
            task('scrub', 30, `${c.tenant}:scrub`, 'done'),
            task('compact', 55, `${c.tenant}:compact`, 'partial'),
            task('recompress', 0, `${c.tenant}:recompress`, null),
          ]),
        )
      : forbidden(),
  ),
  route('post', `${T}/maintenance/:task`, (c) => {
    if (c.role !== 'admin') return forbidden();
    state().asked.set(`${c.tenant}:${c.params.task}`, Date.now());
    return none(202);
  }),

  route('get', `${API}/backup`, (c) => (c.user.instance_admin ? json(backup()) : forbidden())),
  route('get', `${API}/restored-access`, (c) => {
    if (!c.user.instance_admin) return forbidden();
    if (mockScenario() !== 'restored' || state().reviewed) return json(null);
    const data = mockData();
    const nameOf = (id: string) => data.tenants.find((t) => t.id === id)?.name ?? '';
    return json({
      backed_up_at: iso(NOW - 8.5 * HOUR),
      restored_at: iso(NOW - HOUR),
      users: data.users
        .filter((u) => !u.disabled)
        .map((u) => ({
          id: u.id,
          login: u.login,
          instance_admin: u.instance_admin,
          tenants: u.tenants.map(nameOf),
        })),
      tokens: data.tokens
        .filter((t) => !t.revoked_at)
        .map((t) => ({
          id: t.id,
          name: t.name,
          role: t.role,
          tenant: t.tenant,
          tenant_name: nameOf(t.tenant),
          last_used_at: t.last_used_at ?? null,
        })),
    });
  }),
  route('post', `${API}/restored-access`, async (c) => {
    if (!c.user.instance_admin) return forbidden();
    const { keep } = await c.body<{ keep: string[] }>();
    const left = mockData().tokens.filter((t) => !t.revoked_at && !keep.includes(t.id));
    for (const t of left) t.revoked_at = new Date().toISOString();
    state().reviewed = true;
    return json({ kept: keep.length, revoked: left.length });
  }),
  route('post', `${API}/backup/resume`, (c) => {
    if (!c.user.instance_admin) return forbidden();
    state().resumed = true;
    return none();
  }),
  route('post', `${API}/backup`, (c) => {
    if (!c.user.instance_admin) return forbidden();
    state().backupAsked = Date.now();
    state().asked.set('backup', Date.now());
    return none(202);
  }),

  route('get', `${API}/clock`, (c) =>
    c.user.instance_admin
      ? json(
          list(
            mockData().tenants.map((t) => ({
              tenant: t.id,
              name: t.name,
              clock: clockOf(t.id),
              error: null,
            })),
          ),
        )
      : forbidden(),
  ),
  route('get', `${T}/clock`, (c) => (c.user.instance_admin ? json(clockOf(c.tenant)) : forbidden())),
  route('post', `${T}/clock/accept`, (c) => {
    if (!c.user.instance_admin) return forbidden();
    state().behind.delete(c.tenant);
    return json({ corrected: 0 });
  }),
  route('post', `${API}/clock/accept`, (c) => {
    if (!c.user.instance_admin) return forbidden();
    const results = mockData().tenants.map((t) => ({
      tenant: t.id,
      name: t.name,
      outcome: state().behind.has(t.id) ? 'accepted' : 'sound',
      corrected: 0,
      error: null,
    }));
    state().behind.clear();
    return json(results);
  }),

  route('get', `${T}/packs/:pack/loss`, (c) => (c.user.instance_admin ? json(loss()) : forbidden())),
  route('post', `${T}/packs/:pack/loss/accept`, (c) => {
    if (!c.user.instance_admin) return forbidden();
    state().accepted.set(DAMAGED_PACK, c.tenant);
    const { confirmation, problems, ...rest } = loss();
    return json({ ...rest, accepted_at: new Date().toISOString() });
  }),
  route('get', `${T}/accepted-losses`, (c) => {
    if (!c.user.instance_admin) return forbidden();
    const { confirmation, problems, ...rest } = loss();
    return json(state().accepted.get(DAMAGED_PACK) === c.tenant ? [{ ...rest, accepted_at: iso(NOW) }] : []);
  }),

  route('get', `${T}/rules`, (c) =>
    json(
      state().rules.has(c.tenant)
        ? { unconfirmed: 'Restauré sans que les gels aient pu être relus.', confirmation: 'regles-1' }
        : { unconfirmed: null, confirmation: null },
    ),
  ),
  route('post', `${T}/rules/confirm`, (c) => {
    if (!c.user.instance_admin) return forbidden();
    state().rules.delete(c.tenant);
    return none();
  }),
];
