// Le mode « dans Outlook ». Seul l'hôte WebView2 le déclenche : la page annonce qu'elle est prête sur
// `window.chrome.webview` et n'ajoute rien tant que le complément n'a pas répondu. Ni l'adresse ni un
// `window.postMessage` (d'un cadre, d'une autre page) n'y peuvent rien. Aucun droit n'en dépend côté serveur.
import { api, meQuery } from '@arcmail/api';
import type { QueryClient } from '@tanstack/react-query';
import type { AnyRouter } from '@tanstack/react-router';
import { useSyncExternalStore } from 'react';
import { fetchFile, rawUrl } from '../screens/read/api.ts';
import { focusSearch, openFilters } from '../screens/search/focus.ts';
import { href, parsePath, scopePath } from '../shell/paths.ts';
import { preferredTenant } from '../shell/tenant.ts';
import {
  type Action,
  CHUNK,
  type FromHost,
  MAX_MESSAGE,
  MAX_SELECTION,
  type Outcome,
  PROTOCOL,
  type ToHost,
  type View,
} from './protocol.ts';
import { report, waiting } from './report.ts';

type Webview = {
  postMessage: (message: unknown) => void;
  addEventListener: (type: 'message', listener: (event: { data: unknown }) => void) => void;
};

const webview = (): Webview | undefined =>
  (window as unknown as { chrome?: { webview?: Webview } }).chrome?.webview;

let connected = false;
const listeners = new Set<() => void>();
const subscribe = (listener: () => void) => {
  listeners.add(listener);
  return () => void listeners.delete(listener);
};

/** Vrai quand le complément Outlook a répondu. */
export const useOutlook = (): boolean => useSyncExternalStore(subscribe, () => connected);

const post = (message: ToHost) => webview()?.postMessage({ ...message, v: PROTOCOL });

export function sendToOutlook(action: Action, tenant: string, messages: number[]) {
  if (!connected || messages.length === 0) return;
  waiting(action, messages.length);
  post({ type: 'arcmail.action', action, tenant, messages: messages.slice(0, MAX_SELECTION) });
}

/** Les transferts en cours : de quoi les faire avancer ou les arrêter. */
const transfers = new Map<number, (go: boolean) => void>();

function base64(bytes: Uint8Array): string {
  let text = '';
  for (let i = 0; i < bytes.length; i += 0x8000)
    text += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
  return btoa(text);
}

function failure(error: unknown): Outcome {
  const status = (error as { status?: number }).status;
  if (status === 401) return 'unauthorized';
  if (status === 404) return 'not_found';
  return 'failed';
}

/** Lit l'original avec la session de la page et le passe au complément, morceau par morceau. */
async function serve(request: number, tenant: string, message: number) {
  const abort = new AbortController();
  let answer: ((go: boolean) => void) | undefined;
  let alive = true;
  transfers.set(request, (go) => {
    if (!go) {
      alive = false;
      abort.abort();
    }
    answer?.(go);
  });
  try {
    const response = await fetchFile(rawUrl(tenant, message), abort.signal);
    if (Number(response.headers.get('content-length') ?? 0) > MAX_MESSAGE) {
      post({ type: 'arcmail.fail', request, code: 'too_large' });
      return;
    }
    const bytes = new Uint8Array(await response.arrayBuffer());
    if (bytes.length > MAX_MESSAGE) {
      post({ type: 'arcmail.fail', request, code: 'too_large' });
      return;
    }
    for (let at = 0, seq = 0; alive; at += CHUNK, seq += 1) {
      const last = at + CHUNK >= bytes.length;
      const next = new Promise<boolean>((resolve) => {
        answer = resolve;
      });
      post({ type: 'arcmail.chunk', request, seq, data: base64(bytes.subarray(at, at + CHUNK)), last });
      // Le complément écrit un morceau avant de demander le suivant : rien ne s'accumule chez lui.
      if (last || !(await next)) return;
    }
  } catch (e) {
    if (!alive) return;
    const code = failure(e);
    post({ type: 'arcmail.fail', request, code });
    // La route normale : un 401 ramène à la connexion.
    if (code === 'unauthorized') void api('get', '/api/v1/auth/me').catch(() => {});
  } finally {
    transfers.delete(request);
  }
}

/** Ouvre la vue demandée par le ruban ; sans session, après la connexion. */
function navigator(router: AnyRouter, queryClient: QueryClient) {
  let pending: { view: View; q: string } | null = null;
  const go = async (view: View, q: string) => {
    pending = { view, q };
    const me = queryClient.getQueryData(meQuery.queryKey);
    if (!me) return;
    pending = null;
    const here = parsePath(router.state.location.pathname)?.tenant;
    const tenant = me.tenants.find((x) => x.id === here)?.id ?? preferredTenant(me.tenants);
    if (!tenant) return;
    if (view === 'browse') {
      await router.navigate({ to: scopePath(tenant, { kind: 'home' }) } as never);
      return;
    }
    router.history.push(href(scopePath(tenant, { kind: 'search' }), { q }));
    if (view === 'advanced') openFilters();
    else focusSearch();
  };
  queryClient.getQueryCache().subscribe(() => {
    if (pending && queryClient.getQueryData(meQuery.queryKey)) {
      const { view, q } = pending;
      // Après la navigation que la connexion déclenche elle-même.
      setTimeout(() => void go(view, q), 0);
      pending = null;
    }
  });
  return go;
}

export function startOutlook(router: AnyRouter, queryClient: QueryClient) {
  const host = webview();
  if (!host) return;
  const go = navigator(router, queryClient);
  host.addEventListener('message', ({ data }) => {
    const message = data as FromHost & { v?: number };
    if (message?.v !== PROTOCOL) return;
    if (message.type === 'arcmail.hello') {
      connected = true;
      for (const l of listeners) l();
    } else if (message.type === 'arcmail.fetch') {
      void serve(message.request, message.tenant, message.message);
    } else if (message.type === 'arcmail.next') {
      transfers.get(message.request)?.(true);
    } else if (message.type === 'arcmail.cancel') {
      transfers.get(message.request)?.(false);
    } else if (message.type === 'arcmail.result') {
      report(message);
    } else if (message.type === 'arcmail.navigate') {
      void go(message.view, typeof message.q === 'string' ? message.q : '');
    }
  });
  post({ type: 'arcmail.ready' });
}
