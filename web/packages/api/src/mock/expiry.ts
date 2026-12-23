// Le faux serveur de la suppression des vieux mails de l'archive (docs/vieux-mails.md). Coupée par défaut.
import type { RequestHandler } from 'msw';
import type { Schemas } from '../types.ts';
import type { ComptesContext } from './comptes.ts';
import { type Data, NOW } from './data.ts';

type Status = Schemas['ExpiryStatus'];

const T = '*/api/v1/tenants/:tenant/expiry';
const iso = (days: number) => new Date(NOW - days * 86_400_000).toISOString();

const states = new WeakMap<Data, Map<string, Status>>();

/** L'état d'un client, que les essais peuvent suspendre. */
export function expiryOf(data: Data, tenant: string): Status {
  const all = states.get(data) ?? new Map<string, Status>();
  states.set(data, all);
  let status = all.get(tenant);
  if (!status) {
    status = {
      years: null,
      confirmed_at: null,
      held: null,
      blockers: [],
      running: false,
      confirmation: data.tenants.find((t) => t.id === tenant)?.name ?? '',
      preview: null,
      last_run: null,
    };
    all.set(tenant, status);
  }
  return status;
}

export function expiryHandlers(ctx: ComptesContext): RequestHandler[] {
  const { route, json, none, fail } = ctx;
  type C = Parameters<Parameters<ComptesContext['route']>[2]>[0];
  const guarded = (handle: (status: Status, c: C) => Response | Promise<Response>) => (c: C) => {
    if (!c.user.instance_admin && c.role !== 'admin') return fail(403, 'forbidden', 'accès refusé');
    return handle(expiryOf(ctx.data(), c.tenant), c);
  };
  return [
    route('get', T, (c) =>
      c.role === 'user' ? fail(403, 'forbidden', 'accès refusé') : json(expiryOf(ctx.data(), c.tenant)),
    ),
    route(
      'post',
      `${T}/preview`,
      guarded(async (status, c) => {
        const { years } = await c.body<{ years: number }>();
        status.preview = {
          id: `apercu-${years}`,
          years,
          // L'heure vraie : un aperçu ne vaut qu'une heure à l'écran.
          at: new Date().toISOString(),
          count: years >= 10 ? 1240 : 8630,
          bytes: years >= 10 ? 214_000_000 : 1_900_000_000,
          oldest: iso(5400),
          newest: iso(years * 365 + 1),
          kept: { legal_hold: 12, missing_date: 3 },
          only_copies: 46,
          notice: 'Les sauvegardes déjà faites gardent ces mails jusqu’à leur expiration (30 jours).',
        };
        return json(status.preview);
      }),
    ),
    route(
      'put',
      T,
      guarded(async (status, c) => {
        const input = await c.body<{ preview: string; name: string }>();
        const shown = status.preview;
        if (!shown || shown.id !== input.preview) return fail(422, 'invalid_value', 'aperçu à refaire');
        if (input.name.trim() !== status.confirmation) return fail(422, 'invalid_value', 'nom du client');
        Object.assign(status, {
          years: shown.years,
          confirmed_at: new Date(NOW).toISOString(),
          held: null,
          preview: null,
        });
        return none();
      }),
    ),
    route(
      'delete',
      T,
      guarded((status) => {
        Object.assign(status, { years: null, confirmed_at: null, held: null });
        return none();
      }),
    ),
  ];
}
