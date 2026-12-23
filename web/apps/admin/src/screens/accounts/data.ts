// Ce que la vue d'ensemble et les comptes lisent chez un client, et l'état qui s'en déduit.
import {
  type Account,
  type Archive,
  api,
  type Membership,
  type Schemas,
  type Stats,
  type SyncStatus,
  useMe,
} from '@arcmail/api';
import type { Tone } from '@arcmail/ui';
import { type QueryClient, useQueries, useQuery } from '@tanstack/react-query';
import { t } from './strings.ts';

export type ArchiveFailure = Schemas['ArchiveFailure'];

export const keys = {
  tenant: (tenant: string) => ['tenant', tenant] as const,
  accounts: (tenant: string) => ['tenant', tenant, 'accounts'] as const,
  archives: (tenant: string) => ['tenant', tenant, 'archives'] as const,
  stats: (tenant: string, archive: number) => ['tenant', tenant, 'stats', archive] as const,
  sync: (tenant: string, archive: number) => ['tenant', tenant, 'sync', archive] as const,
  syncAll: (tenant: string) => ['tenant', tenant, 'sync-all'] as const,
  runs: (tenant: string, archive: number) => ['tenant', tenant, 'runs', archive] as const,
  failures: (tenant: string, archive: number) => ['tenant', tenant, 'failures', archive] as const,
  alerts: (tenant: string) => ['tenant', tenant, 'alerts'] as const,
  jobs: (tenant: string) => ['tenant', tenant, 'jobs'] as const,
};

/** Ce que le rôle permet chez ce client (crates/control/src/access.rs). */
export function useRights(tenant: Membership | undefined) {
  const me = useMe().data;
  const role = tenant?.role;
  return {
    instance: me?.instance_admin ?? false,
    read: role === 'admin' || role === 'auditor',
    manage: role === 'admin',
  };
}

export const useAccounts = (tenant: string) =>
  useQuery({
    queryKey: keys.accounts(tenant),
    queryFn: ({ signal }) => api('get', '/api/v1/tenants/{tenant}/accounts', { path: { tenant }, signal }),
  });

export const useArchives = (tenant: string) =>
  useQuery({
    queryKey: keys.archives(tenant),
    queryFn: ({ signal }) => api('get', '/api/v1/tenants/{tenant}/archives', { path: { tenant }, signal }),
  });

export const useTenantAlerts = (tenant: string) =>
  useQuery({
    queryKey: keys.alerts(tenant),
    queryFn: ({ signal }) => api('get', '/api/v1/tenants/{tenant}/alerts', { path: { tenant }, signal }),
    refetchInterval: 30_000,
  });

export const useJobs = (tenant: string) =>
  useQuery({
    queryKey: keys.jobs(tenant),
    queryFn: ({ signal }) =>
      api('get', '/api/v1/tenants/{tenant}/jobs', { path: { tenant }, query: { limit: 100 }, signal }),
    refetchInterval: (q) => (q.state.data?.some((j) => j.state === 'running') ? 2000 : 30_000),
  });

const active = (s: SyncStatus | undefined) => s?.state === 'running' || s?.state === 'queued';

/** L'état et les échecs de toutes les archives du client, en un appel. */
export const useTenantSync = (tenant: string, enabled = true) =>
  useQuery({
    queryKey: keys.syncAll(tenant),
    queryFn: ({ signal }) => api('get', '/api/v1/tenants/{tenant}/sync', { path: { tenant }, signal }),
    enabled,
    refetchInterval: (q) => (q.state.data?.some((a) => active(a.sync)) ? 2000 : 15_000),
  });

/** L'état de synchronisation de chaque archive : relu vite tant que l'une d'elles avance. */
export function useSyncStatuses(tenant: string, archives: readonly Archive[]) {
  return useQueries({
    queries: archives.map((a) => ({
      queryKey: keys.sync(tenant, a.id),
      queryFn: ({ signal }: { signal: AbortSignal }) =>
        api('get', '/api/v1/tenants/{tenant}/archives/{archive}/sync', {
          path: { tenant, archive: a.id },
          signal,
        }),
      refetchInterval: (q: { state: { data?: SyncStatus } }) => (active(q.state.data) ? 2000 : 15_000),
    })),
  });
}

export function useArchiveStats(tenant: string, archives: readonly Archive[]) {
  return useQueries({
    queries: archives.map((a) => ({
      queryKey: keys.stats(tenant, a.id),
      queryFn: ({ signal }: { signal: AbortSignal }): Promise<Stats> =>
        api('get', '/api/v1/tenants/{tenant}/archives/{archive}/stats', {
          path: { tenant, archive: a.id },
          signal,
        }),
      refetchInterval: 30_000,
    })),
  });
}

export function useFailures(tenant: string, archives: readonly Archive[]) {
  return useQueries({
    queries: archives.map((a) => ({
      queryKey: keys.failures(tenant, a.id),
      queryFn: ({ signal }: { signal: AbortSignal }) =>
        api('get', '/api/v1/tenants/{tenant}/archives/{archive}/failures', {
          path: { tenant, archive: a.id },
          query: { limit: 100 },
          signal,
        }),
    })),
  });
}

export type ArchiveState = { tone: Tone; label: string; detail?: string };

export function archiveState(archive: Archive, sync: SyncStatus | undefined): ArchiveState {
  if (!sync) return { tone: 'muted', label: t.state.unknown };
  if (sync.state === 'running') return { tone: 'busy', label: t.state.running };
  if (sync.state === 'queued') return { tone: 'busy', label: t.state.queued };
  if (sync.state === 'credentials_refused') return { tone: 'bad', label: t.state.refused };
  if (sync.state === 'no_server') return { tone: 'muted', label: t.state.noServer };
  if (sync.state === 'paused' || archive.state === 'paused') return { tone: 'muted', label: t.state.paused };
  const failure = sync.last_run?.failure;
  if (failure && failure.kind !== 'cancelled') {
    const detail = t.failure[failure.kind] ?? t.failure.other ?? '';
    return failure.kind === 'partial'
      ? { tone: 'warn', label: t.state.partial, detail }
      : { tone: 'bad', label: t.state.failed, detail };
  }
  return sync.last_run ? { tone: 'ok', label: t.state.ok } : { tone: 'muted', label: t.state.never };
}

/** Alimentée par import seulement : ni état, ni bouton de synchronisation, ni pause. La pause d'une archive
 * synchronisée, elle, se dit. */
export const importOnly = (archive: Archive) =>
  archive.import_only || (!archive.syncs && archive.state !== 'paused');

export function lastSync(sync: SyncStatus | undefined): string | null {
  return sync?.last_run?.finished_at ?? null;
}

export function progressPercent(sync: SyncStatus): number {
  const p = sync.progress;
  return p?.folders_total ? Math.round((100 * p.folders_done) / p.folders_total) : 0;
}

/** Retire de l'écran ce qui vient d'être supprimé, sans attendre la relecture. */
export function forget(
  client: QueryClient,
  tenant: string,
  target: { account?: number; archives: readonly number[] },
) {
  client.setQueryData<Archive[]>(keys.archives(tenant), (old) =>
    old?.filter((a) => !target.archives.includes(a.id)),
  );
  if (target.account !== undefined) {
    client.setQueryData<Account[]>(keys.accounts(tenant), (old) =>
      old?.filter((a) => a.id !== target.account),
    );
  }
  client.setQueryData<Schemas['ArchiveSync'][]>(keys.syncAll(tenant), (old) =>
    old?.filter((a) => !target.archives.includes(a.archive)),
  );
  // L'annuaire sert d'écran à l'administrateur sans rôle, et la fiche du client porte le nombre de boîtes.
  void client.invalidateQueries({ queryKey: ['tenants', tenant, 'account-directory'] });
  void client.invalidateQueries({ queryKey: ['tenants'], exact: true });
  for (const id of target.archives) {
    // Les chiffres restent au cache jusqu'à son ménage : retirés ici, un écran pas encore redessiné les
    // redemanderait, et le serveur répondrait 404.
    for (const key of [keys.sync, keys.failures, keys.runs]) {
      client.removeQueries({ queryKey: key(tenant, id) });
    }
  }
}
