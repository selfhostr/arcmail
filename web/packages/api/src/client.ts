// La seule porte vers le serveur : chemins, paramètres, corps et réponses viennent de docs/openapi.json.
// Le cookie de session part tout seul ; toute requête qui modifie porte `X-Arcmail-Client: web`.
import { ApiError, NetworkError } from './errors.ts';
import type { paths } from './schema.ts';

export type Method = 'get' | 'post' | 'put' | 'patch' | 'delete';

export type Path<M extends Method> = {
  [P in keyof paths]: paths[P][M] extends { responses: unknown } ? P : never;
}[keyof paths];

type Op<P extends keyof paths, M extends Method> = NonNullable<paths[P][M]>;
type Params<O> = O extends { parameters: infer P } ? P : never;
type PathParams<O> = Params<O> extends { path?: infer P } ? NonNullable<P> : never;
type Query<O> = Params<O> extends { query?: infer Q } ? NonNullable<Q> : never;
type Body<O> = O extends { requestBody?: { content: { 'application/json': infer B } } } ? B : never;
type Json<R> = R extends { content: { 'application/json': infer B } } ? B : undefined;
export type Result<P extends keyof paths, M extends Method> =
  Op<P, M> extends { responses: infer R } ? Json<R[keyof R & (200 | 201 | 202 | 204)]> : undefined;

type Needs<K extends string, V> = [V] extends [never] ? { [key in K]?: never } : { [key in K]: V };
type Maybe<K extends string, V> = [V] extends [never] ? { [key in K]?: never } : { [key in K]?: V };

export type Options<P extends keyof paths, M extends Method> = Needs<'path', PathParams<Op<P, M>>> &
  Maybe<'query', Query<Op<P, M>>> &
  Maybe<'body', Body<Op<P, M>>> & {
    /** Un corps qui n'est pas du JSON (import d'un fichier). */
    raw?: Blob;
    signal?: AbortSignal | undefined;
  };

type Args<P extends keyof paths, M extends Method> = [PathParams<Op<P, M>>] extends [never]
  ? [options?: Options<P, M>]
  : [options: Options<P, M>];

type Loose = {
  path?: Record<string, string | number>;
  query?: Record<string, unknown>;
  body?: unknown;
  raw?: Blob;
  signal?: AbortSignal | undefined;
};

/** L'adresse d'une route, paramètres remplis : pour un lien de téléchargement ou un cadre. */
export function url(path: string, params: Loose['path'] = {}, query: Loose['query'] = {}): string {
  const filled = path.replace(/\{(\w+)\}/g, (_, name: string) => {
    const v = params[name];
    if (v === undefined) throw new Error(`paramètre manquant : ${name}`);
    return encodeURIComponent(String(v));
  });
  const search = new URLSearchParams();
  for (const [k, v] of Object.entries(query)) {
    if (v !== undefined && v !== null) search.set(k, String(v));
  }
  const q = search.toString();
  return q ? `${filled}?${q}` : filled;
}

const unauthorized = new Set<() => void>();

/** Appelé quand une session s'arrête (401 hors de la connexion). */
export function onUnauthorized(listener: () => void): () => void {
  unauthorized.add(listener);
  return () => unauthorized.delete(listener);
}

async function send(method: Method, path: string, options: Loose): Promise<Response> {
  const headers: Record<string, string> = { accept: 'application/json' };
  if (method !== 'get') headers['x-arcmail-client'] = 'web';
  let body: BodyInit | undefined;
  if (options.raw) {
    body = options.raw;
    headers['content-type'] = 'application/octet-stream';
  } else if (options.body !== undefined) {
    body = JSON.stringify(options.body);
    headers['content-type'] = 'application/json';
  }
  let response: Response;
  try {
    response = await fetch(url(path, options.path, options.query), {
      method: method.toUpperCase(),
      headers,
      credentials: 'same-origin',
      ...(body === undefined ? {} : { body }),
      ...(options.signal ? { signal: options.signal } : {}),
    });
  } catch (e) {
    if (e instanceof DOMException && e.name === 'AbortError') throw e;
    throw new NetworkError();
  }
  if (!response.ok) {
    const data = (await response.json().catch(() => null)) as {
      error?: { code?: string; message?: string; details?: Record<string, unknown> };
    } | null;
    // La connexion répond 401 à un mauvais mot de passe ou code : c'est l'erreur du formulaire, pas une session
    // finie.
    const signingIn = /\/auth\/(login|second-factor\/(verify|setup(\/confirm)?))$/.test(path);
    if (response.status === 401 && !signingIn) for (const l of [...unauthorized]) l();
    const error = data?.error;
    throw new ApiError(response.status, error?.code ?? 'unknown', error?.message ?? '', error?.details);
  }
  return response;
}

/** `api('get', '/api/v1/tenants/{tenant}/accounts', { path: { tenant } })` */
export async function api<M extends Method, P extends Path<M>>(
  method: M,
  path: P,
  ...[options]: Args<P, M>
): Promise<Result<P, M>> {
  const response = await send(method, path as string, (options ?? {}) as Loose);
  const type = response.headers.get('content-type') ?? '';
  if (response.status === 204 || !type.includes('json')) return undefined as Result<P, M>;
  return (await response.json()) as Result<P, M>;
}

/** Une réponse qui est un fichier (export) : le contenu et le nom proposé par le serveur. */
export async function download<M extends Method, P extends Path<M>>(
  method: M,
  path: P,
  ...[options]: Args<P, M>
): Promise<{ blob: Blob; name: string | null }> {
  const response = await send(method, path as string, (options ?? {}) as Loose);
  const disposition = response.headers.get('content-disposition') ?? '';
  return { blob: await response.blob(), name: /filename="([^"]+)"/.exec(disposition)?.[1] ?? null };
}

/** Le corps d'un mail, nettoyé par le serveur, pour un cadre `sandbox` sans script. */
export function renderUrl(
  tenant: string,
  message: number,
  theme: 'dark' | 'light',
  remoteImages = false,
): string {
  return url(
    '/api/v1/tenants/{tenant}/messages/{message}/render',
    { tenant, message },
    { theme, remote_images: remoteImages ? 1 : 0 },
  );
}
