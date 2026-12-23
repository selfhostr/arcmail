// Ce que la lecture demande au serveur.
import { ApiError, api, NetworkError, url } from '@arcmail/api';
import { useQueries, useQuery } from '@tanstack/react-query';

const MESSAGE = '/api/v1/tenants/{tenant}/messages/{message}';

export const rawUrl = (tenant: string, message: number) => url(`${MESSAGE}/raw`, { tenant, message });
export const zipUrl = (tenant: string, message: number) =>
  url(`${MESSAGE}/attachments.zip`, { tenant, message });
export const attachmentUrl = (tenant: string, message: number, ordinal: number, inline = false) =>
  url(`${MESSAGE}/attachments/{ordinal}`, { tenant, message, ordinal }, { inline: inline ? 1 : undefined });

export type BodyOptions = { theme: 'dark' | 'light'; images?: boolean; invert?: boolean };

export const bodyUrl = (tenant: string, message: number, o: BodyOptions) =>
  url(
    `${MESSAGE}/render`,
    { tenant, message },
    { theme: o.theme, remote_images: o.images ? 1 : 0, invert: o.invert ? 1 : undefined },
  );

/** Un fichier lu par la page, avec la forme d'erreur du serveur. */
export async function fetchFile(href: string, signal?: AbortSignal): Promise<Response> {
  let response: Response;
  try {
    response = await fetch(href, { credentials: 'same-origin', ...(signal ? { signal } : {}) });
  } catch (e) {
    if (signal?.aborted) throw e;
    throw new NetworkError();
  }
  if (response.ok) return response;
  const data = (await response.json().catch(() => null)) as { error?: { code?: string } } | null;
  throw new ApiError(response.status, data?.error?.code ?? 'unknown', '');
}

export function useMessage(tenant: string, message: number) {
  return useQuery({
    queryKey: ['message', tenant, message],
    queryFn: ({ signal }) => api('get', MESSAGE, { path: { tenant, message }, signal }),
  });
}

export function useHeaders(tenant: string, message: number) {
  return useQuery({
    queryKey: ['headers', tenant, message],
    queryFn: ({ signal }) => api('get', `${MESSAGE}/headers`, { path: { tenant, message }, signal }),
  });
}

/** Les noms des archives, comptes et dossiers où un message se trouve. */
export function usePlaces(tenant: string, archives: number[]) {
  const accounts = useQuery({
    queryKey: ['accounts', tenant],
    queryFn: ({ signal }) => api('get', '/api/v1/tenants/{tenant}/accounts', { path: { tenant }, signal }),
  });
  const all = useQuery({
    queryKey: ['archives', tenant],
    queryFn: ({ signal }) => api('get', '/api/v1/tenants/{tenant}/archives', { path: { tenant }, signal }),
  });
  const folders = useQueries({
    queries: [...new Set(archives)].map((archive) => ({
      queryKey: ['folders', tenant, archive],
      queryFn: ({ signal }: { signal: AbortSignal }) =>
        api('get', '/api/v1/tenants/{tenant}/archives/{archive}/folders', {
          path: { tenant, archive },
          signal,
        }),
    })),
  });
  return {
    accounts: accounts.data ?? [],
    archives: all.data ?? [],
    folders: folders.flatMap((q) => q.data ?? []),
  };
}
