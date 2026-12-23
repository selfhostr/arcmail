// La double authentification du faux serveur : le code `123456` est le seul juste, les codes de secours sont
// fixes. L'état intermédiaire se lit dans son jeton, `arcc_<étape>_<identifiant>`.
import { http, type RequestHandler } from 'msw';
import type { Data, MockUser, NOW as Now } from './data.ts';
import type { fail as Fail, json as Json, none as None, route as Route } from './handlers.ts';

export const MOCK_CODE = '123456';
export const MOCK_RECOVERY = Array.from(
  { length: 10 },
  (_, i) => `K7QF-2MZD-R9XW-A${String(i).padStart(3, 'B')}`,
);
const SECRET = 'JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP';

/** Un dessin qui ressemble à un code QR : trois repères et un remplissage fixe. */
function qr(): string[] {
  const side = 33;
  const finder = (x: number, y: number) => {
    const d = Math.max(Math.abs(x - 3), Math.abs(y - 3));
    return d !== 2 && d <= 3;
  };
  return Array.from({ length: side }, (_, y) =>
    Array.from({ length: side }, (_, x) => {
      const fx = x < 8 ? x : x > side - 9 ? x - (side - 7) : null;
      const fy = y < 8 ? y : y > side - 9 ? y - (side - 7) : null;
      const corner = fx !== null && fy !== null && !(x > 8 && y > 8);
      const dark = corner ? finder(fx, fy) : (x * 7 + y * 11 + x * y) % 5 < 2;
      return dark ? '1' : '0';
    }).join(''),
  );
}

const enrollment = (login: string) => ({
  secret: SECRET,
  uri: `otpauth://totp/Arcmail:${login}?secret=${SECRET}&issuer=Arcmail`,
  qr: qr(),
});

export function mustEnroll(data: Data, user: MockUser): boolean {
  const need = data.settings.require_two_factor;
  return (
    !user.two_factor &&
    (need === 'all' || (need === 'admins' && (user.instance_admin || user.role === 'admin')))
  );
}

export function twoFactorHandlers(kit: {
  api: string;
  now: typeof Now;
  data: () => Data;
  route: typeof Route;
  fail: typeof Fail;
  json: typeof Json;
  none: typeof None;
  setSession: (login: string | null) => void;
}): RequestHandler[] {
  const { api, data, route, fail, json, none, setSession } = kit;
  const base = `${api}/auth/second-factor`;
  const session = (user: MockUser) => ({
    user_id: user.id,
    expires_at: new Date(kit.now + 43_200_000).toISOString(),
  });
  const badCode = (status = 422) => fail(status, 'bad_code', 'code refusé');
  const over = () => fail(401, 'challenge_expired', 'étape de connexion expirée');
  /** Une étape sans session : de qui est ce jeton. */
  const step = (path: string, handle: (user: MockUser, code: string) => Response) =>
    http.post(`${base}/${path}`, async ({ request }) => {
      const body = (await request.json()) as { challenge: string; code?: string };
      const login = body.challenge.replace(/^arcc_(code|enroll)_/, '');
      const user = data().users.find((u) => u.login === login && !u.disabled);
      return user ? handle(user, body.code ?? '') : over();
    });
  const wrongPassword = (user: MockUser, password: string) =>
    user.password === password ? null : fail(422, 'invalid_value', 'mot de passe actuel incorrect');

  return [
    step('verify', (user, code) => {
      if (code !== MOCK_CODE && !MOCK_RECOVERY.includes(code.toUpperCase())) return badCode(401);
      setSession(user.login);
      return json(session(user));
    }),
    step('setup', (user) => json(enrollment(user.login))),
    step('setup/confirm', (user, code) => {
      if (code !== MOCK_CODE) return badCode(401);
      user.two_factor = true;
      setSession(user.login);
      return json({ ...session(user), recovery_codes: MOCK_RECOVERY });
    }),
    route('get', base, ({ user }) =>
      json({
        enabled: user.two_factor,
        required: mustEnroll(data(), { ...user, two_factor: false }),
        recovery_codes_left: user.two_factor ? MOCK_RECOVERY.length : 0,
      }),
    ),
    route('post', `${base}/enroll`, async ({ user, body }) => {
      const { password } = await body<{ password: string }>();
      return wrongPassword(user, password) ?? json(enrollment(user.login ?? ''));
    }),
    route('post', `${base}/activate`, async ({ user, body }) => {
      if ((await body<{ code: string }>()).code !== MOCK_CODE) return badCode();
      user.two_factor = true;
      return json({ recovery_codes: MOCK_RECOVERY });
    }),
    route('post', `${base}/disable`, async ({ user, body }) => {
      const { password, code } = await body<{ password: string; code: string }>();
      const wrong = wrongPassword(user, password);
      if (wrong) return wrong;
      if (code !== MOCK_CODE) return badCode();
      user.two_factor = false;
      return none();
    }),
    route('post', `${base}/recovery-codes`, async ({ user, body }) => {
      const { password, code } = await body<{ password: string; code: string }>();
      return (
        wrongPassword(user, password) ??
        (code === MOCK_CODE ? json({ recovery_codes: MOCK_RECOVERY }) : badCode())
      );
    }),
    route('delete', `${api}/users/:user/second-factor`, ({ params }) => {
      const user = data().users.find((u) => u.id === params.user);
      if (!user) return fail(404, 'not_found', 'introuvable');
      user.two_factor = false;
      return none();
    }),
  ];
}
