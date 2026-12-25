// Les routes d'essai de l'administration des clients, des utilisateurs et de la première installation. Elles
// passent avant celles de handlers.ts. `?mock=refused` ajoute un client refusé avec sa sauvegarde et un autre
// sans ; un client restauré laisse des règles à confirmer. `?mock=fresh` : instance sans administrateur, jeton
// `arcb_essai`.
import { http, type RequestHandler } from 'msw';
import type { Role, Schemas, Tenant } from '../types.ts';
import { type Data, NOW } from './data.ts';
import { fail, json, mockData, mockScenario, none, route } from './handlers.ts';

const API = '*/api/v1';
const T = `${API}/tenants/:tenant`;
const DAY = 86_400_000;
const iso = (ms: number) => new Date(ms).toISOString();

export const SETUP_TOKEN = 'arcb_essai';
export const REFUSED_SAVED = 'b1f0c2a4-0000-4000-8000-00000000000a';
export const REFUSED_LOST = 'b1f0c2a4-0000-4000-8000-00000000000b';

type State = {
  installed: boolean;
  refused: Map<string, string>;
  rules: Map<string, string>;
  /** Les essais : la sauvegarde s'est abîmée. */
  damaged: boolean;
  unusable: boolean;
  restored: Map<string, Schemas['TenantRestoreReport']>;
  abandoned: Schemas['AbandonedTenant'][];
};
const states = new WeakMap<Data, State>();

/** L'état suit les données : `resetMock` en fait de neuves, donc un état neuf. */
function state(): State {
  const data = mockData();
  let s = states.get(data);
  if (s) return s;
  s = {
    installed: mockScenario() !== 'fresh',
    refused: new Map(),
    rules: new Map(),
    damaged: false,
    unusable: false,
    restored: new Map(),
    abandoned: [],
  };
  states.set(data, s);
  if (!s.installed) {
    data.users = [];
    data.tenants = [];
    return s;
  }
  s.abandoned.push({
    tenant: 'b1f0c2a4-0000-4000-8000-00000000000c',
    name: 'Ancienne Boulangerie',
    abandoned_at: iso(NOW - 120 * DAY),
    by: 'admin',
    reason: 'le dossier du client manque',
  });
  if (mockScenario() !== 'refused') return s;
  const refused: [string, string, string][] = [
    [
      REFUSED_SAVED,
      'Régie des Tilleuls',
      'la base du client est illisible (database disk image is malformed)',
    ],
    [REFUSED_LOST, 'Garage du Pont', 'le dossier du client manque'],
  ];
  for (const [id, name, reason] of refused) {
    data.tenants.push({ id, name, created_at: '2025-03-01T08:00:00Z' });
    s.refused.set(id, reason);
  }
  return s;
}

export function mockDamagedBackup() {
  state().damaged = true;
}

/** La dernière sauvegarde ne se lit pas : il faut en nommer une autre. */
export function mockUnusableBackup() {
  state().unusable = true;
}

const view = (t: Tenant, readsAll: boolean): Tenant => ({
  ...t,
  // Comme le serveur : ni pour un client refusé, ni pour un utilisateur limité.
  ...(readsAll && !state().refused.has(t.id)
    ? { accounts: mockData().accounts.filter((a) => a.tenant === t.id).length }
    : {}),
  ...(state().refused.has(t.id) ? { refused: state().refused.get(t.id) ?? null } : {}),
  ...(state().rules.has(t.id) ? { rules_unconfirmed: state().rules.get(t.id) ?? null } : {}),
});

const statement = (name: string) =>
  `Abandonner le client « ${name} » (${REFUSED_LOST}), qui ne s'ouvre pas : le dossier du client manque. Sa clé sera détruite et son dossier effacé : rien de ce qu'il contenait ne pourra être relu, même depuis un disque retrouvé. Aucune copie dans <sauvegardes>. RÉTENTION ET GELS JURIDIQUES ILLISIBLES (le dossier du client manque) : rien ne prouve que la loi permette cette suppression.`;

const activeAdmins = () => mockData().users.filter((u) => u.instance_admin && !u.disabled);
const lastAdmin = () => fail(409, 'last_admin', 'dernier administrateur');
const tooShort = () =>
  fail(422, 'invalid_value', 'valeur refusée : le mot de passe doit faire de 12 à 1024 caractères');
const badName = () => fail(422, 'invalid_value', 'confirmer avec le nom exact du client');
const RULES_PRINT = '9f2c4b7a1d3e5f60';

/** Une réponse vide passe la demande au gestionnaire suivant. */
const next = () => undefined as unknown as Response;

export const adminHandlers: RequestHandler[] = [
  http.get(`${API}/setup`, () => json({ needed: !state().installed })),
  http.post(`${API}/setup`, async ({ request }) => {
    const s = state();
    const { token, login, password } = (await request.json()) as Schemas['SetupRequest'];
    if (password.length < 12) return tooShort();
    // Une instance installée n'a plus de jeton : le même refus qu'un jeton faux.
    if (s.installed || token !== SETUP_TOKEN) return fail(401, 'bad_credentials', 'identifiants refusés');
    s.installed = true;
    mockData().users.push({
      id: 'u-0000-first',
      login,
      password,
      role: null,
      accounts: [],
      tenants: [],
      instance_admin: true,
      disabled: false,
      two_factor: false,
      created_at: new Date().toISOString(),
    });
    return json({ id: 'u-0000-first' }, 201);
  }),

  route('get', `${API}/tenants`, ({ user }) => {
    state();
    if (mockScenario() === 'empty') return json([]);
    const mine = mockData().tenants.filter((t) => user.instance_admin || user.tenants.includes(t.id));
    const readsAll = user.instance_admin || user.role === 'admin' || user.role === 'auditor';
    return json(mine.map((t) => view(t, readsAll)));
  }),
  // Les volumes viennent des autres gestionnaires : ici, seul un client refusé n'en a pas.
  route('get', `${T}/stats`, (c) =>
    state().refused.has(c.tenant) ? fail(500, 'damaged', 'client refusé') : next(),
  ),
  route('get', `${T}/deletion-check`, (c) => {
    if (!c.user.instance_admin) return fail(403, 'forbidden', 'accès refusé');
    const data = mockData();
    const total = data.messages.filter((m) => m.tenant === c.tenant).length;
    const blocked = data.retention.get(c.tenant)?.years === 0 ? 0 : total;
    const held = data.holds.some((h) => h.tenant === c.tenant && !h.released_at);
    const rules = state().rules.has(c.tenant);
    return json({
      allowed: !held && !rules && blocked === 0,
      total,
      blocked,
      held,
      first_possible: blocked ? '2031-12-31T23:59:59Z' : null,
      rules_unconfirmed: rules,
      clock_unconfirmed: false,
      only_copies: 0,
    });
  }),
  route('delete', T, (c) => {
    const data = mockData();
    const tenant = data.tenants.find((t) => t.id === c.tenant);
    if (!tenant) return fail(404, 'not_found', 'introuvable');
    if (!c.user.instance_admin) return fail(403, 'forbidden', 'accès refusé');
    if (c.query.get('confirm') !== tenant.name) {
      return fail(422, 'invalid_value', 'confirm doit reprendre le nom du client');
    }
    if (data.holds.some((h) => h.tenant === c.tenant && !h.released_at)) {
      return fail(409, 'legal_hold', 'un gel juridique est actif');
    }
    if (data.retention.get(c.tenant)?.years !== 0 && data.messages.some((m) => m.tenant === c.tenant)) {
      return fail(409, 'retained', 'rétention en cours');
    }
    if (state().rules.has(c.tenant)) return fail(409, 'rules_unconfirmed', 'règles à confirmer');
    data.tenants = data.tenants.filter((t) => t.id !== c.tenant);
    return none();
  }),

  route('get', `${T}/loss`, (c) => {
    if (c.tenant !== REFUSED_LOST) {
      return fail(409, 'conflict', 'une sauvegarde contient ce client : le remettre');
    }
    return json({
      tenant: c.tenant,
      name: 'Garage du Pont',
      reason: 'le dossier du client manque',
      rules_unreadable: 'le dossier du client manque',
      statement: statement('Garage du Pont'),
      confirmation: 'e3b0c44298fc1c149afbf4c8996fb924',
    });
  }),
  route('post', `${T}/abandon`, async (c) => {
    const s = state();
    const data = mockData();
    const tenant = data.tenants.find((t) => t.id === c.tenant);
    const body = await c.body<Schemas['Abandonment']>();
    if (!tenant || body.confirm !== tenant.name) return badName();
    data.tenants = data.tenants.filter((t) => t.id !== c.tenant);
    s.refused.delete(c.tenant);
    const done = {
      tenant: c.tenant,
      name: tenant.name,
      abandoned_at: new Date().toISOString(),
      by: c.user.login,
      reason: 'le dossier du client manque',
    };
    s.abandoned.unshift(done);
    return json(done);
  }),
  route('get', `${API}/abandoned-tenants`, () => json(mockScenario() === 'empty' ? [] : state().abandoned)),
  route('post', `${T}/restore`, async (c) => {
    const s = state();
    if (c.tenant === REFUSED_LOST)
      return fail(409, 'backup_failed', 'aucune sauvegarde ne contient ce client');
    const { accept_damage, snapshot } = await c.body<{ accept_damage?: boolean; snapshot?: string | null }>();
    const older = '20261220T020000Z';
    if (s.unusable && !snapshot)
      return json(
        { error: { code: 'backup_unusable', message: 'sauvegarde inutilisable', details: { other: older } } },
        409,
      );
    if (s.damaged && !accept_damage) return fail(409, 'backup_failed', 'pack modifié');
    s.refused.delete(c.tenant);
    s.rules.set(c.tenant, "l'ancienne base ne disait plus ses gels ni sa rétention");
    const report = {
      restored_at: new Date().toISOString(),
      tenant: c.tenant,
      snapshot: '2026-12-21T020000Z',
      created_at: iso(NOW - 31 * 3_600_000),
      messages: 1284,
      packs: 6,
      verdict:
        s.damaged || s.unusable
          ? {
              outcome: 'incomplete',
              label: 'INCOMPLÈTE',
              reasons: [`client ${c.tenant} : 1 dégât(s) accepté(s), 3 message(s) touché(s)`],
            }
          : { outcome: 'faithful', label: 'fidèle', reasons: [] },
      problems: [],
      damaged_message_count: 0,
      set_aside: `tenants/replaced/${c.tenant}-2026-12-22`,
      warnings: [
        'Archive « Messagerie actuelle » revenue : supprimée après cette sauvegarde.',
        'Gels juridiques et rétention à refaire s’ils ont changé depuis cette sauvegarde.',
      ],
    };
    s.restored.set(c.tenant, report);
    return json(report);
  }),
  route('get', `${T}/restore`, (c) => {
    const report = state().restored.get(c.tenant);
    return json(report ?? null);
  }),
  // Un client sans règles en attente ici : les routes du faux serveur de la conservation répondent.
  route('get', `${T}/rules`, (c) => {
    const why = state().rules.get(c.tenant);
    return why ? json({ unconfirmed: why, confirmation: RULES_PRINT }) : next();
  }),
  route('post', `${T}/rules/confirm`, async (c) => {
    if (!state().rules.has(c.tenant)) return next();
    const tenant = mockData().tenants.find((t) => t.id === c.tenant);
    const body = await c.body<Schemas['RulesConfirmation']>();
    if (body.confirm !== tenant?.name) return badName();
    if (body.confirmation !== RULES_PRINT) return fail(409, 'conflict', 'la situation a changé, à relire');
    state().rules.delete(c.tenant);
    return none();
  }),

  // Utilisateurs : le dernier administrateur est intouchable, comme au serveur.
  route('patch', `${API}/users/:user`, async (c) => {
    const u = mockData().users.find((x) => x.id === c.params.user);
    if (!u) return fail(404, 'not_found', 'introuvable');
    const patch = await c.body<{ password?: string; disabled?: boolean; instance_admin?: boolean }>();
    if (patch.password !== undefined && patch.password.length < 12) return tooShort();
    const leaves = patch.disabled === true || patch.instance_admin === false;
    if (leaves && u.instance_admin && !u.disabled && activeAdmins().length === 1) return lastAdmin();
    Object.assign(u, patch);
    return none();
  }),
  route('delete', `${API}/users/:user`, (c) => {
    const data = mockData();
    const u = data.users.find((x) => x.id === c.params.user);
    if (u?.instance_admin && !u.disabled && activeAdmins().length === 1) return lastAdmin();
    data.users = data.users.filter((x) => x !== u);
    return none();
  }),
  route('put', `${T}/users/:user/role`, async (c) => {
    const u = mockData().users.find((x) => x.id === c.params.user);
    if (!u) return fail(404, 'not_found', 'introuvable');
    const body = await c.body<{ role: Role; accounts?: number[] }>();
    u.role = body.role;
    u.accounts = body.accounts ?? [];
    if (!u.tenants.includes(c.tenant)) u.tenants.push(c.tenant);
    return none();
  }),
];
