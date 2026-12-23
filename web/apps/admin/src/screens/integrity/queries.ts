// Les lectures du journal et de la preuve, toutes sous la clé ['admin', client, …].
import { api, type JournalEntry } from '@arcmail/api';
import { useQuery } from '@tanstack/react-query';
import { useCallback } from 'react';
import { t } from './strings.ts';

const tenantQuery = { retry: false } as const;

export function useAccounts(tenant: string, enabled = true) {
  return useQuery({
    ...tenantQuery,
    enabled,
    queryKey: ['admin', tenant, 'accounts'],
    queryFn: ({ signal }) => api('get', '/api/v1/tenants/{tenant}/accounts', { path: { tenant }, signal }),
  });
}

export function useArchives(tenant: string, enabled = true) {
  return useQuery({
    ...tenantQuery,
    enabled,
    queryKey: ['admin', tenant, 'archives'],
    queryFn: ({ signal }) => api('get', '/api/v1/tenants/{tenant}/archives', { path: { tenant }, signal }),
  });
}

/** Les noms des comptes et archives ; un objet supprimé depuis garde son numéro. */
export function useNames(tenant: string) {
  const accounts = useAccounts(tenant).data;
  const archives = useArchives(tenant).data;
  const account = useCallback(
    (id: number) => accounts?.find((a) => a.id === id)?.name ?? t.unknownAccount(id),
    [accounts],
  );
  const archive = useCallback(
    (id: number) => archives?.find((a) => a.id === id)?.name ?? t.unknownArchive(id),
    [archives],
  );
  return { account, archive };
}

type Filters = { kind?: string; actor?: string; since?: string; until?: string };

/** Toutes les entrées qui passent ces filtres : le serveur les rend par pages, dans l'ordre du journal. */
export async function journalAll(
  tenant: string,
  filters: Filters,
  signal?: AbortSignal,
): Promise<JournalEntry[]> {
  const entries: JournalEntry[] = [];
  let from: number | null | undefined = 0;
  while (from !== null && from !== undefined) {
    const page: { entries: JournalEntry[]; next?: number | null } = await api(
      'get',
      '/api/v1/tenants/{tenant}/journal',
      { path: { tenant }, query: { ...filters, from, limit: 1000 }, signal },
    );
    entries.push(...page.entries);
    from = page.next;
  }
  return entries;
}

export function useAlerts(tenant: string) {
  return useQuery({
    queryKey: ['admin', tenant, 'alerts'],
    queryFn: ({ signal }) => api('get', '/api/v1/tenants/{tenant}/alerts', { path: { tenant }, signal }),
  });
}
