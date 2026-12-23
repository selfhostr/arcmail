import { ApiError, api, errorMessage } from '@arcmail/api';
import { showToast } from '@arcmail/ui';
import { queryOptions, useQueryClient } from '@tanstack/react-query';
import { s } from './strings.ts';

export const tenantsQuery = queryOptions({
  queryKey: ['tenants'],
  queryFn: ({ signal }) => api('get', '/api/v1/tenants', { signal }),
});

export const abandonedQuery = queryOptions({
  queryKey: ['abandoned-tenants'],
  queryFn: ({ signal }) => api('get', '/api/v1/abandoned-tenants', { signal }),
});

export const statsQuery = (tenant: string) =>
  queryOptions({
    queryKey: ['tenants', tenant, 'stats'],
    queryFn: ({ signal }) => api('get', '/api/v1/tenants/{tenant}/stats', { path: { tenant }, signal }),
  });

/** `null` : jamais restauré par l'interface. */
export const reportQuery = (tenant: string) =>
  queryOptions({
    queryKey: ['tenants', tenant, 'restore'],
    queryFn: ({ signal }) => api('get', '/api/v1/tenants/{tenant}/restore', { path: { tenant }, signal }),
  });

/** Ce qui empêche de supprimer un client. */
export const deletionQuery = (tenant: string) =>
  queryOptions({
    queryKey: ['tenants', tenant, 'deletion-check'],
    queryFn: ({ signal }) =>
      api('get', '/api/v1/tenants/{tenant}/deletion-check', { path: { tenant }, signal }),
    // Un gel peut arriver à tout moment : toujours relu à l'ouverture.
    staleTime: 0,
    gcTime: 0,
  });

export function why(error: unknown): string {
  return (error instanceof ApiError && s.errors[error.code]) || errorMessage(error);
}

/** Après un changement de client : la liste, et le choix du client en tête des sections. */
export function useRefresh() {
  const queryClient = useQueryClient();
  // `gone` : un client qui n'existe plus, dont plus rien ne doit être relu.
  return (gone?: string) =>
    Promise.all(
      [['tenants'], ['abandoned-tenants'], ['me']].map((queryKey) =>
        queryClient.invalidateQueries({ queryKey, predicate: (q) => !gone || q.queryKey[1] !== gone }),
      ),
    );
}

/** Un avis en bas de l’écran. */
export function notify(text: string, tone: 'info' | 'error' = 'info') {
  showToast({ text, tone, close: { label: 'Fermer' } });
}
