// Le nettoyage d'une boîte : durées proposées, lecture de l'état, comptes par raison.
import { api, type Schemas } from '@arcmail/api';
import { useQuery } from '@tanstack/react-query';
import { t } from './strings.ts';

export type CleanupStatus = Schemas['CleanupStatus'];
export type CleanupRules = Schemas['CleanupRules'];
export type CleanupPreview = Schemas['CleanupPreview'];
export type CleanupRun = Schemas['CleanupRun'];

export const CUSTOM = -1;
export const MAX_DAYS = 36_500;

export const durations = [
  // Les plus longs mois possibles : « 3 mois » n'en garde jamais moins.
  { value: 31, label: t.months(1) },
  { value: 92, label: t.months(3) },
  { value: 184, label: t.months(6) },
  { value: 366, label: t.months(12) },
  { value: 731, label: t.months(24) },
  { value: 0, label: t.nothing },
  { value: CUSTOM, label: t.custom },
];

export const listed = (days: number) => durations.find((d) => d.value === days && d.value !== CUSTOM);
export const durationLabel = (days: number): string => listed(days)?.label ?? t.days(days);

export const cleanupPoll = { ms: 1500 };

export const cleanupQuery = (tenant: string, account: number) => ({
  queryKey: ['tenant', tenant, 'cleanup', account] as const,
  queryFn: ({ signal }: { signal: AbortSignal }) =>
    api('get', '/api/v1/tenants/{tenant}/accounts/{account}/cleanup', { path: { tenant, account }, signal }),
});

export const useCleanup = (tenant: string, account: number) =>
  useQuery({
    ...cleanupQuery(tenant, account),
    staleTime: 0,
    refetchInterval: (q) => {
      const status = q.state.data;
      return status?.running || status?.preview?.state === 'running' ? cleanupPoll.ms : 30_000;
    },
  });

export const total = (counts: Record<string, number>): number =>
  Object.values(counts).reduce((sum, n) => sum + n, 0);

/** Les raisons de garder des messages, de la plus fréquente à la plus rare. */
export const reasons = (counts: Record<string, number>): [label: string, count: number][] =>
  Object.entries(counts)
    .filter(([, n]) => n > 0)
    .sort(([, a], [, b]) => b - a)
    .map(([code, n]) => [t.reasons[code] ?? code, n]);

/** Ce que l'aperçu garde, tous dossiers confondus. */
export function keptByPreview(preview: CleanupPreview): Record<string, number> {
  const all: Record<string, number> = {};
  for (const folder of preview.folders) {
    for (const [code, n] of Object.entries(folder.kept)) all[code] = (all[code] ?? 0) + n;
  }
  return all;
}

/** Les dossiers laissés de côté parce que rien ne dit qu'ils sont à la personne. */
export const sharedFolders = (preview: CleanupPreview): string[][] =>
  preview.folders.filter((f) => (f.kept.shared ?? 0) > 0).map((f) => f.path);
