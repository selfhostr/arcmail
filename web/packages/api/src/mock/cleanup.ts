// Le faux serveur du nettoyage de boîte. Un aperçu ou un passage dure une lecture. Le compte 1 a de vieux
// messages dans trois dossiers ; un réglage à « ne rien garder » en fait partir davantage.
import type { RequestHandler } from 'msw';
import type { Schemas } from '../types.ts';
import type { ComptesContext } from './comptes.ts';
import { type Data, NOW } from './data.ts';

type Status = Schemas['CleanupStatus'];

const T = '*/api/v1/tenants/:tenant/accounts/:account/cleanup';
const iso = (days: number) => new Date(NOW - days * 86_400_000).toISOString();

const states = new WeakMap<Data, Map<number, Status>>();

function statusOf(data: Data, account: number): Status {
  const all = states.get(data) ?? new Map<number, Status>();
  states.set(data, all);
  const found = data.accounts.find((a) => a.id === account);
  let status = all.get(account);
  if (!status) {
    status = {
      rules: null,
      confirmed_at: null,
      held: null,
      blockers: [],
      running: false,
      confirmation: found?.address ?? '',
      backup_at: iso(0.4),
      preview: null,
      last_run: null,
    };
    all.set(account, status);
  }
  const paused = !data.archives.some((a) => a.account === account && a.syncs);
  status.blockers = [
    ...(data.settings.mailbox_cleanup ? [] : ['disabled']),
    ...(found?.server ? [] : ['no_server']),
    ...(paused ? ['no_archive'] : []),
    ...(found?.credentials_refused ? ['credentials_refused'] : []),
  ];
  return status;
}

/** Ce que le nettoyage a déjà retiré du serveur : l'archive en est la seule copie. */
export const onlyCopies = (data: Data, accounts: readonly number[]): number =>
  accounts.reduce((n, id) => n + (states.get(data)?.get(id)?.last_run?.removed ?? 0), 0);

export function preview(rules: Schemas['CleanupRules']): Schemas['CleanupPreview'] {
  const more = rules.keep_days < 92 ? 900 : 0;
  const folders: Schemas['CleanupPreviewFolder'][] = [
    {
      path: ['Envoyés'],
      count: 1840,
      bytes: 512_000_000,
      oldest: iso(2900),
      newest: iso(rules.keep_days + 1),
      kept: { recent: 210 },
    },
    {
      path: ['INBOX'],
      count: 6120 + more,
      bytes: 1_430_000_000,
      oldest: iso(2450),
      newest: iso(rules.keep_days + 1),
      kept: { recent: 640 - more / 2, flagged: rules.keep_flagged ? 12 : 0, failed: 1 },
    },
    {
      path: ['Clients', 'Dupré & Fils'],
      count: 402,
      bytes: 96_000_000,
      oldest: iso(1300),
      newest: iso(rules.keep_days + 3),
      kept: { recent: 31 },
    },
    { path: ['Brouillons'], count: 0, bytes: 0, oldest: null, newest: null, kept: { draft: 4 } },
    { path: ['Public', 'Factures'], count: 0, bytes: 0, oldest: null, newest: null, kept: { shared: 2310 } },
  ];
  return {
    id: crypto.randomUUID(),
    rules,
    state: 'ready',
    at: new Date(NOW).toISOString(),
    count: folders.reduce((n, f) => n + f.count, 0),
    bytes: folders.reduce((n, f) => n + f.bytes, 0),
    waiting: { not_backed_up: 18 },
    folders,
    skipped: [],
    failure: null,
  };
}

export function cleanupHandlers(ctx: ComptesContext): RequestHandler[] {
  const { route, json, none, fail } = ctx;
  type C = Parameters<Parameters<ComptesContext['route']>[2]>[0];
  const guarded = (handle: (status: Status, c: C) => Response | Promise<Response>) => (c: C) => {
    const account = Number(c.params.account);
    if (!ctx.visibleAccounts(c).some((a) => a.id === account)) return fail(404, 'not_found', 'introuvable');
    if (c.role !== 'admin') return fail(403, 'forbidden', 'accès refusé');
    return handle(statusOf(ctx.data(), account), c);
  };
  return [
    route(
      'get',
      T,
      guarded((status) => {
        const seen = json(structuredClone(status));
        if (status.preview?.state === 'running') status.preview = preview(status.preview.rules);
        if (status.running && status.last_run) {
          status.running = false;
          Object.assign(status.last_run, {
            finished_at: new Date(NOW).toISOString(),
            removed: 2000,
            removed_bytes: 498_000_000,
            remaining: 6344,
            kept: { recent: 881, not_backed_up: 18, flagged: 12, draft: 4, failed: 1 },
          });
        }
        return seen;
      }),
    ),
    route(
      'post',
      `${T}/preview`,
      guarded(async (status, c) => {
        const rules = await c.body<Schemas['CleanupRules']>();
        status.preview = {
          ...preview({ keep_flagged: true, exclude_folders: [], ...rules }),
          state: 'running',
        };
        return none(202);
      }),
    ),
    route(
      'put',
      T,
      guarded(async (status, c) => {
        const { preview: id, address } = await c.body<Schemas['CleanupConfirmation']>();
        if (status.preview?.id !== id) return fail(422, 'invalid_value', 'valeur refusée : aperçu à refaire');
        if (address.trim().toLowerCase() !== status.confirmation.toLowerCase()) {
          return fail(422, 'invalid_value', 'valeur refusée : adresse du compte');
        }
        status.rules = status.preview.rules;
        status.confirmed_at = new Date(NOW).toISOString();
        status.held = null;
        status.preview = null;
        return none();
      }),
    ),
    route(
      'delete',
      T,
      guarded((status) => {
        status.rules = null;
        status.held = null;
        status.running = false;
        return none();
      }),
    ),
    route(
      'post',
      `${T}/runs`,
      guarded((status) => {
        if (!status.rules) return fail(422, 'invalid_value', 'valeur refusée : nettoyage désactivé');
        status.running = true;
        status.last_run = {
          id: (status.last_run?.id ?? 0) + 1,
          started_at: new Date(NOW).toISOString(),
          finished_at: null,
          removed: 0,
          removed_bytes: 0,
          remaining: 0,
          kept: {},
          failure: null,
        };
        return none(202);
      }),
    ),
    route(
      'get',
      `${T}/runs`,
      guarded((status) => json(status.last_run ? [status.last_run] : [])),
    ),
  ];
}
