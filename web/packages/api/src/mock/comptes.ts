// Le faux serveur de la vue d'ensemble et des comptes : synchronisation qui avance, essai de connexion,
// suppression et purge, échecs, écarts de taille, place libre. Les réglages fautifs d'un essai :
// serveur `*.introuvable.*`, port autre que 993 ou 143, serveur `autosigne.*` sans autorité, mot de passe `faux`.
import { HttpResponse, type RequestHandler } from 'msw';
import type { Account, Archive, Job, Role, Schemas, SyncRun } from '../types.ts';
import { onlyCopies } from './cleanup.ts';
import { type Data, type MockAccount, type MockArchive, type MockUser, NOW } from './data.ts';
import { expiryOf } from './expiry.ts';

type Ctx = {
  user: MockUser;
  role: Role | null;
  tenant: string;
  params: Record<string, string>;
  query: URLSearchParams;
  request: Request;
  body: <B>() => Promise<B>;
};
type Method = 'get' | 'post' | 'put' | 'patch' | 'delete';

export type ComptesContext = {
  route: (method: Method, path: string, handle: (c: Ctx) => Response | Promise<Response>) => RequestHandler;
  data: () => Data;
  list: <V>(items: V[]) => V[];
  visibleAccounts: (c: Ctx) => MockAccount[];
  visibleArchives: (c: Ctx) => MockArchive[];
  fail: (status: number, code: string, message: string) => Response;
  json: (body: unknown, status?: number) => Response;
  none: (status?: number) => Response;
};

type State = {
  /** Archive en cours de synchronisation : dossiers faits. */
  running: Map<number, number>;
  passwords: Map<number, string>;
  failures: Schemas['ArchiveFailure'][];
  mismatch: Map<number, number>;
  purges: Map<number, { total: number; removed: number }>;
  nextId: number;
};

const FOLDERS = 14;
const API = '*/api/v1';
const T = `${API}/tenants/:tenant`;

export function comptesHandlers(ctx: ComptesContext): RequestHandler[] {
  const { list, fail, json, none } = ctx;
  const states = new WeakMap<Data, State>();
  const state = (): State => {
    let s = states.get(ctx.data());
    if (!s) {
      s = {
        running: new Map([[4, 5]]),
        passwords: new Map(),
        failures: [
          {
            id: 1,
            folder: 1,
            origin: 'uid 4812 (validité 1)',
            reason: 'Message refusé par le serveur IMAP.',
            attempts: 5,
            permanent: false,
            first_at: '2026-12-03T02:00:00Z',
            last_at: '2026-12-22T08:00:00Z',
          },
        ],
        mismatch: new Map([[1, 2]]),
        purges: new Map(),
        nextId: 2000,
      };
      // L'archive importée (3) n'a jamais été synchronisée.
      ctx.data().syncRuns = ctx.data().syncRuns.filter((r) => r.archive !== 3);
      states.set(ctx.data(), s);
    }
    return s;
  };

  const { route } = ctx;
  const accounts = ctx.visibleAccounts;
  const archives = (c: Ctx) => ctx.visibleArchives(c).filter((a) => a.state !== 'deleting');
  const archiveOf = (c: Ctx) => archives(c).find((a) => a.id === Number(c.params.archive));
  const accountOf = (c: Ctx) => accounts(c).find((a) => a.id === Number(c.params.account));
  const admin = (c: Ctx) => c.role === 'admin';
  const deletes = (c: Ctx) => admin(c) || c.user.instance_admin;
  const denied = () => fail(403, 'forbidden', 'accès refusé');
  const missing = () => fail(404, 'not_found', 'introuvable');
  const badName = () => fail(422, 'invalid_value', 'confirm doit reprendre le nom');

  // Les alertes sont dans les données (lues par compliance.ts) : ce qui est réglé ici en sort.
  const settle = (kind: string, subject: number) => {
    ctx.data().alerts = ctx.data().alerts.filter((a) => a.kind !== kind || a.subject !== String(subject));
  };
  const count = (archive: number) => ctx.data().messages.filter((m) => m.archive === archive).length;
  const held = (account: number, archive?: number) =>
    ctx
      .data()
      .holds.some(
        (h) =>
          !h.released_at &&
          (h.account === account ||
            (archive !== undefined && h.archive === archive) ||
            (h.whole && h.tenant === ctx.data().accounts.find((a) => a.id === account)?.tenant)),
      );
  /** Peuvent être supprimés : l'import Thunderbird, le compte « Atelier » et les archives vides. */
  const check = (targets: Archive[], account: number): Schemas['DeletionCheck'] => {
    const total = targets.reduce((n, a) => n + count(a.id), 0);
    const hold = held(account) || targets.some((a) => held(account, a.id));
    // Une conservation levée ne retient plus rien.
    const tenant = ctx.data().accounts.find((a) => a.id === account)?.tenant ?? '';
    const lifted = ctx.data().retention.get(tenant)?.years === 0;
    const blocked = lifted
      ? 0
      : targets.reduce((n, a) => n + (a.id === 3 || a.id === 8 ? 0 : count(a.id)), 0);
    return {
      total,
      blocked,
      held: hold,
      allowed: !hold && blocked === 0,
      first_possible: blocked ? '2031-12-31T23:59:59Z' : null,
      only_copies: targets.length ? onlyCopies(ctx.data(), [account]) : 0,
    };
  };

  const remove = (c: Ctx, targets: Archive[]) => {
    const data = ctx.data();
    for (const a of targets) {
      state().purges.set(a.id, { total: count(a.id), removed: 0 });
      data.jobs.unshift({
        id: ++state().nextId,
        tenant: c.tenant,
        archive: a.id,
        kind: 'purge',
        state: 'running',
        detail: JSON.stringify({ total: count(a.id), removed: 0 }),
        created_at: new Date(NOW).toISOString(),
        updated_at: new Date(NOW).toISOString(),
      });
    }
    data.archives = data.archives.filter((a) => !targets.some((x) => x.id === a.id));
  };

  const syncState = (a: Archive) => {
    const account = ctx.data().accounts.find((x) => x.id === a.account) as Account | undefined;
    if (!account?.server) return 'no_server';
    if (account.credentials_refused) return 'credentials_refused';
    if (state().running.has(a.id)) return 'running';
    return a.state === 'paused' ? 'paused' : 'idle';
  };
  const lastRun = (archive: number): SyncRun | null => {
    const run = ctx.data().syncRuns.find((r) => r.archive === archive);
    return run ?? null;
  };
  const status = (a: Archive) => {
    const s = syncState(a);
    const done = state().running.get(a.id) ?? 0;
    // Une synchronisation avance d'un dossier à chaque lecture, et s'arrête avant la fin : l'écran reste lisible.
    if (s === 'running') state().running.set(a.id, Math.min(done + 1, FOLDERS - 3));
    const counters = {
      stored: done * 7,
      deduplicated: 1,
      present: done * 31,
      failed: 0,
      bytes: done * 90_000,
      size_mismatches: 0,
    };
    return {
      state: s,
      progress:
        s === 'running'
          ? {
              folders_total: FOLDERS,
              folders_done: done,
              current: [['Clients', 'Dupré & Fils']],
              counters,
              last_retry: null,
            }
          : null,
      last_run: lastRun(a.id),
    };
  };

  /** L'essai de connexion, d'un compte enregistré ou non. */
  const probe = (server: Schemas['ImapServer'], password: string | undefined, refused: boolean) => {
    const { host, port, extra_ca_pem, pinned_sha256 } = server;
    if (host.includes('.introuvable.')) return fail(502, 'imap_dns', 'serveur mail introuvable');
    if (port !== 993 && port !== 143) return fail(502, 'imap_connect', 'connexion impossible');
    if (host.startsWith('autosigne.') && !extra_ca_pem && !pinned_sha256) {
      return fail(502, 'imap_tls', 'certificat refusé');
    }
    if (password === 'faux' || (refused && !password)) {
      return fail(502, 'imap_auth', 'identifiants refusés');
    }
    return json({ capabilities: ['IMAP4rev1'], folders: [['INBOX'], ['Envoyés'], ['Archives']] });
  };

  return [
    route('get', `${T}/archives/:archive/sync`, (c) => {
      const a = archiveOf(c);
      return a ? json(status(a)) : missing();
    }),
    route('get', `${T}/sync`, (c) =>
      json(
        archives(c).map((a) => ({
          archive: a.id,
          sync: status(a),
          failures: a.id === 1 ? state().failures.length : 0,
        })),
      ),
    ),
    route('post', `${T}/archives/:archive/sync`, (c) => {
      const a = archiveOf(c);
      if (!a) return missing();
      if (!admin(c)) return denied();
      if (a.import_only) return fail(422, 'invalid_value', 'valeur refusée : archive d’import seulement');
      state().running.set(a.id, 0);
      return none(202);
    }),
    route('delete', `${T}/archives/:archive/sync`, (c) => {
      if (!admin(c)) return denied();
      return json({ cancelled: state().running.delete(Number(c.params.archive)) });
    }),

    route('post', `${T}/accounts`, async (c) => {
      if (!admin(c)) return denied();
      const { password, ...input } = await c.body<Schemas['AccountInput']>();
      const id = ++state().nextId;
      const now = new Date(NOW).toISOString();
      ctx.data().accounts.push({
        ...input,
        id,
        tenant: c.tenant,
        created_at: now,
        updated_at: now,
        credentials_refused: false,
      });
      if (password) state().passwords.set(id, password);
      return json({ id }, 201);
    }),
    route('put', `${T}/accounts/:account`, async (c) => {
      const a = accountOf(c);
      if (!a) return missing();
      if (!admin(c)) return denied();
      const { password, ...input } = await c.body<Schemas['AccountInput']>();
      Object.assign(a, input);
      if (password) {
        state().passwords.set(a.id, password);
        a.credentials_refused = false;
        settle('credentials_refused', a.id);
      }
      return none();
    }),
    route('post', `${T}/accounts/:account/test`, (c) => {
      const a = accountOf(c);
      if (!a) return missing();
      if (!admin(c)) return denied();
      if (!a.server) return fail(422, 'invalid_value', 'valeur refusée : compte sans serveur');
      return probe(a.server, state().passwords.get(a.id), a.credentials_refused);
    }),
    route('post', `${T}/imap-test`, async (c) => {
      if (!admin(c)) return denied();
      const input = await c.body<Schemas['ImapTestInput']>();
      const a = accounts(c).find((x) => x.id === input.account);
      const password = input.password ?? (a ? state().passwords.get(a.id) : undefined);
      return probe(input.server, password, Boolean(a?.credentials_refused));
    }),

    route('get', `${T}/accounts/:account/deletion-check`, (c) => {
      const a = accountOf(c);
      if (!a) return missing();
      return json(
        check(
          archives(c).filter((x) => x.account === a.id),
          a.id,
        ),
      );
    }),
    route('get', `${T}/archives/:archive/deletion-check`, (c) => {
      const a = archiveOf(c);
      return a ? json(check([a], a.account)) : missing();
    }),
    route('delete', `${T}/accounts/:account`, (c) => {
      const a = accountOf(c);
      if (!a) return missing();
      if (!deletes(c)) return denied();
      if (c.query.get('confirm') !== a.name) return badName();
      const targets = archives(c).filter((x) => x.account === a.id);
      if (!check(targets, a.id).allowed)
        return fail(409, 'retained', 'suppression refusée : rétention ou gel');
      if (Number(c.query.get('only_copies') ?? 0) < onlyCopies(ctx.data(), [a.id]))
        return fail(409, 'only_copies', 'des messages n’existent plus que dans l’archive : à confirmer');
      remove(c, targets);
      ctx.data().accounts = ctx.data().accounts.filter((x) => x.id !== a.id);
      return none(202);
    }),
    route('delete', `${T}/archives/:archive`, (c) => {
      const a = archiveOf(c);
      if (!a) return missing();
      if (!deletes(c)) return denied();
      if (c.query.get('confirm') !== a.name) return badName();
      if (!check([a], a.account).allowed)
        return fail(409, 'retained', 'suppression refusée : rétention ou gel');
      if (Number(c.query.get('only_copies') ?? 0) < onlyCopies(ctx.data(), [a.account]))
        return fail(409, 'only_copies', 'des messages n’existent plus que dans l’archive : à confirmer');
      remove(c, [a]);
      return none(202);
    }),
    route('get', `${T}/jobs`, (c) => {
      const jobs: (Job & { tenant: string })[] = ctx.data().jobs.filter((j) => j.tenant === c.tenant);
      for (const j of jobs) {
        const p = j.archive == null ? undefined : state().purges.get(j.archive);
        if (j.kind !== 'purge' || j.state !== 'running' || !p) continue;
        p.removed = Math.min(p.total, p.removed + Math.ceil(p.total / 2));
        j.detail = JSON.stringify(p);
        if (p.removed >= p.total) j.state = 'done';
      }
      return json(list(jobs));
    }),

    route('get', `${T}/archives/:archive/failures`, (c) =>
      json(list(Number(c.params.archive) === 1 ? state().failures : [])),
    ),
    route('post', `${T}/archives/:archive/failures/:failure/retry`, (c) => (admin(c) ? none() : denied())),
    route('post', `${T}/archives/:archive/size-mismatches/acknowledge`, (c) => {
      if (!admin(c)) return denied();
      state().mismatch.delete(Number(c.params.archive));
      settle('size_mismatch', Number(c.params.archive));
      return none();
    }),
    route('post', `${T}/archives/:archive/import`, async (c) => {
      if (!admin(c)) return denied();
      const years = expiryOf(ctx.data(), c.tenant).years;
      if (years != null && c.query.get('accept_expiry') !== 'true') {
        return HttpResponse.json(
          { error: { code: 'expiry_active', message: 'option active', details: { years } } },
          { status: 409 },
        );
      }
      const progress = {
        bytes: 1_400_000,
        found: 43,
        stored: 40,
        already_present: 2,
        deduplicated: 0,
        failures: 1,
      };
      const job: Job & { tenant: string } = {
        id: ++state().nextId,
        tenant: c.tenant,
        archive: Number(c.params.archive),
        kind: 'import',
        state: 'running',
        detail: '',
        progress,
        created_at: new Date(NOW).toISOString(),
        updated_at: new Date(NOW).toISOString(),
      };
      ctx.data().jobs.unshift(job);
      await new Promise((r) => setTimeout(r, 2500));
      job.state = 'done';
      const name = c.query.get('name') ?? '';
      return HttpResponse.json({
        found: 43,
        stored: 40,
        already_present: 2,
        deduplicated: 0,
        cancelled: false,
        escaped_lines_kept: 0,
        failures: [{ path: `${name} : message 17`, reason: 'En-têtes illisibles.' }],
        warnings: [],
        ignored: [],
      });
    }),

    route('get', `${API}/disk`, (c) => {
      if (!c.user.instance_admin) return denied();
      return json({
        data: { free_bytes: 212e9, total_bytes: 500e9, low: false },
        backup: { free_bytes: 31e9, total_bytes: 1000e9, low: false },
      });
    }),
  ];
}
