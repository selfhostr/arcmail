import { ApiError, api, errorMessage } from '@arcmail/api';
import { showToast } from '@arcmail/ui';
import { queryOptions, useQueryClient } from '@tanstack/react-query';
import { s } from './strings.ts';

/** `null` : tous les utilisateurs de l'instance. */
export const usersQuery = (tenant: string | null) =>
  queryOptions({
    queryKey: ['users', tenant],
    queryFn: ({ signal }) =>
      tenant
        ? api('get', '/api/v1/tenants/{tenant}/users', { path: { tenant }, signal })
        : api('get', '/api/v1/users', { signal }),
  });

/** Les comptes d'un client, lisibles même sans rôle chez lui : de quoi les attribuer. */
export const accountsQuery = (tenant: string) =>
  queryOptions({
    queryKey: ['tenants', tenant, 'account-directory'],
    queryFn: ({ signal }) =>
      api('get', '/api/v1/tenants/{tenant}/account-directory', { path: { tenant }, signal }),
  });

export const tokensQuery = (tenant: string) =>
  queryOptions({
    queryKey: ['tokens', tenant],
    queryFn: ({ signal }) => api('get', '/api/v1/tenants/{tenant}/tokens', { path: { tenant }, signal }),
  });

export function why(error: unknown): string {
  return (error instanceof ApiError && s.errors[error.code]) || errorMessage(error);
}

/** Les listes, et ses propres droits : on peut s'en retirer. */
export function useRefresh() {
  const queryClient = useQueryClient();
  return () =>
    Promise.all([['users'], ['me']].map((queryKey) => queryClient.invalidateQueries({ queryKey })));
}

/** Un avis en bas de l’écran. */
export function notify(text: string, tone: 'info' | 'error' = 'info') {
  showToast({ text, tone, close: { label: 'Fermer' } });
}
