// Le port de consultation ne sert qu'une liste de routes (crates/api/src/port.rs) : le reste y est
// introuvable. Le faux serveur fait de même pour l'application de consultation, sans quoi un écran qui
// appelle une route d'administration passerait les essais.
import { HttpResponse, http } from 'msw';

let consultation = false;
export const setConsultationPort = (on: boolean) => {
  consultation = on;
};
export const servesConsultation = () => consultation;

const T = '/tenants/[^/]+';
const M = `${T}/messages/[^/]+`;
const SERVED = [
  'POST /auth/(login|logout)',
  'GET /auth/me',
  'PUT /auth/password',
  'GET /auth/second-factor',
  'POST /auth/second-factor/(verify|setup|setup/confirm|enroll|activate|disable|recovery-codes)',
  `GET /tenants(/[^/]+)?`,
  `GET ${T}/(accounts|archives)(/[^/]+)?`,
  `GET ${T}/archives/[^/]+/(folders|messages|stats)`,
  `GET ${T}/messages`,
  `GET ${M}(/(headers|raw|text|render|attachments\\.zip|attachments/[^/]+))?`,
  `POST ${T}/(search|export)`,
  `GET ${T}/export/[^/]+`,
].map((route) => new RegExp(`^${route}$`));

export const portHandlers = [
  http.all('*/api/v1/*', ({ request }) => {
    const path = new URL(request.url).pathname.replace(/^.*?\/api\/v1/, '');
    const method = request.method === 'HEAD' ? 'GET' : request.method;
    if (!consultation || SERVED.some((route) => route.test(`${method} ${path}`))) return undefined;
    return HttpResponse.json({ error: { code: 'not_found', message: 'introuvable' } }, { status: 404 });
  }),
];
