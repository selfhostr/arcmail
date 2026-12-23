// Ce que la colonne, la liste et la recherche lisent en commun.
import { api } from '@arcmail/api';
import { queryOptions } from '@tanstack/react-query';

export const accountsQuery = (tenant: string) =>
  queryOptions({
    queryKey: ['accounts', tenant],
    queryFn: ({ signal }) => api('get', '/api/v1/tenants/{tenant}/accounts', { path: { tenant }, signal }),
  });

export const archivesQuery = (tenant: string) =>
  queryOptions({
    queryKey: ['archives', tenant],
    queryFn: ({ signal }) => api('get', '/api/v1/tenants/{tenant}/archives', { path: { tenant }, signal }),
  });

export const foldersQuery = (tenant: string, archive: number) =>
  queryOptions({
    queryKey: ['folders', tenant, archive],
    queryFn: ({ signal }) =>
      api('get', '/api/v1/tenants/{tenant}/archives/{archive}/folders', {
        path: { tenant, archive },
        signal,
      }),
  });
