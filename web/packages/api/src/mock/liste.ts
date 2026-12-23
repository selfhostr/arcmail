// Ce que la liste et la recherche ajoutent au faux serveur : un export préparé puis pris par jeton, des extraits de
// pièces jointes, le destinataire des résultats, et deux états de démonstration choisis dans l'adresse :
// `?volume=grand` (des milliers de messages, un long arbre de dossiers), `?volume=retard` (index en retard),
// `?volume=` pour revenir.
import { delay, getResponse, HttpResponse, http, type RequestHandler } from 'msw';
import type { SearchRequest, SearchResults } from '../types.ts';
import type { Data } from './data.ts';
import { handlers, mockState } from './handlers.ts';

export type Volume = '' | 'grand' | 'retard';

let volume: Volume = '';
const grown = new WeakSet<Data>();
const KEY = 'arcmail.mock.volume';

const tickets = new Set<string>();
let lastTicket = 0;

export function setVolume(next: Volume) {
  volume = next;
}

export function startVolume() {
  const asked = new URLSearchParams(window.location.search).get('volume');
  if (asked !== null) sessionStorage.setItem(KEY, asked);
  volume = (sessionStorage.getItem(KEY) ?? '') as Volume;
}

const MANY = 2400;
const YEARS = ['2019', '2020', '2021', '2022', '2023', '2024', '2025', '2026'];
const CLIENTS = ['Bachmann', 'Chevalley', 'Dupraz', 'Favre', 'Genoud', 'Jaccard', 'Monnier', 'Rochat'];

/** La réception de la première archive grossie à 2 000 messages et plus, et son arbre allongé sur quatre niveaux. */
function grow(data: Data) {
  if (volume !== 'grand' || grown.has(data)) return;
  grown.add(data);
  const model = data.messages.filter((m) => m.archive === 1);
  const inbox = data.folders.find((f) => f.archive === 1 && f.path[0] === 'INBOX');
  if (!inbox) return;
  for (let i = 0; i < MANY; i += 1) {
    const source = model[i % model.length];
    if (!source) break;
    const id = data.messages.length + 1;
    const date = new Date(Date.parse(source.date) - i * 3_600_000).toISOString();
    data.messages.push({
      ...source,
      id,
      folder: inbox.id,
      date,
      thread_key: `volume-${i}`,
      instances: source.instances.map((x) => ({ ...x, id, folder: inbox.id })),
    });
  }
  const add = (path: string[]) =>
    data.folders.push({ id: data.folders.length + 1, archive: 1, tenant: inbox.tenant, path });
  for (const client of CLIENTS) {
    add(['Dossiers clients', client]);
    for (const year of YEARS.slice(-3)) add(['Dossiers clients', client, year]);
    add(['Dossiers clients', client, '2026', 'Correspondance avec la fiduciaire et les assurances']);
  }
}

const tenantMessages = '*/api/v1/tenants/:tenant/messages';
const fail = (status: number, code: string, message: string) =>
  HttpResponse.json({ error: { code, message } }, { status });

/** Fait grossir les données avant de laisser la route ordinaire répondre. */
const growing = (path: string) =>
  http.get(path, () => {
    grow(mockState().data);
    return undefined;
  });

export const listHandlers: RequestHandler[] = [
  growing(tenantMessages),
  growing('*/api/v1/tenants/:tenant/archives/:archive/folders'),
  growing('*/api/v1/tenants/:tenant/archives/:archive/messages'),
  growing('*/api/v1/tenants/:tenant/stats'),

  http.post('*/api/v1/tenants/:tenant/search', async ({ request }) => {
    grow(mockState().data);
    const query = (await request.clone().json()) as SearchRequest;
    const response = await getResponse(handlers, request);
    if (!response?.ok) return response;
    const body = (await response.json()) as SearchResults;
    const { data } = mockState();
    const words = (query.text ?? '').toLowerCase().split(/\s+/).filter(Boolean);
    const hits = body.hits.map((hit) => {
      const message = data.messages[hit.id - 1];
      const found = message?.attachments.find((a) =>
        words.some((w) => a.filename?.toLowerCase().includes(w)),
      );
      const excerpt = found
        ? {
            attachment: found.ordinal,
            filename: found.filename ?? null,
            segments: [
              { text: '… montant à régler pour la ', highlight: false },
              { text: words[0] ?? '', highlight: true },
              { text: ' du trimestre, payable sous trente jours …', highlight: false },
            ],
          }
        : hit.excerpt;
      return { ...hit, to: message?.to ?? [], excerpt };
    });
    return HttpResponse.json({
      ...body,
      hits,
      ...(volume === 'retard'
        ? { complete: false, warning: 'Index en cours de mise à jour : des résultats manquent peut-être.' }
        : {}),
    });
  }),

  // Le serveur prépare l'export, puis le navigateur le télécharge par un jeton à usage unique.
  http.post('*/api/v1/tenants/:tenant/export', async ({ request }) => {
    const { user, scenario } = mockState();
    if (!user) return fail(401, 'unauthorized', 'session absente');
    if (request.headers.get('x-arcmail-client') !== 'web')
      return fail(403, 'bad_origin', 'origine de la requête refusée');
    if (scenario === 'error') return fail(500, 'internal', 'erreur interne');
    await delay(scenario === 'slow' ? 10_000 : 600);
    const ticket = `jeton-${++lastTicket}`;
    tickets.add(ticket);
    return HttpResponse.json({ ticket, expires_in: 60, size: 12, messages: 1, failures: 0 }, { status: 201 });
  }),
  http.get('*/api/v1/tenants/:tenant/export/:ticket', ({ params }) =>
    tickets.delete(String(params.ticket))
      ? new HttpResponse('export d’essai', { headers: { 'content-type': 'application/zip' } })
      : fail(404, 'not_found', 'introuvable'),
  ),
];
