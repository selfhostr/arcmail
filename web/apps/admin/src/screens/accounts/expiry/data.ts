import { api, type Schemas } from '@arcmail/api';
import { queryOptions } from '@tanstack/react-query';

export type ExpiryStatus = Schemas['ExpiryStatus'];
export type ExpiryPreview = Schemas['ExpiryPreview'];

export const expiryQuery = (tenant: string) =>
  queryOptions({
    queryKey: ['tenant', tenant, 'expiry'],
    queryFn: ({ signal }) => api('get', '/api/v1/tenants/{tenant}/expiry', { path: { tenant }, signal }),
    refetchInterval: (q) => (q.state.data?.running ? 3000 : 60_000),
  });

/** Un aperçu vaut une heure. */
export const fresh = (preview: ExpiryPreview) => Date.now() - Date.parse(preview.at) < 3_600_000;
