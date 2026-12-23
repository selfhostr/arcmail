// L'état des tâches d'entretien d'un client, relu tant que l'une d'elles attend ou tourne.
import { api, type Schemas } from '@arcmail/api';
import type { Tone } from '@arcmail/ui';
import { useQuery } from '@tanstack/react-query';

export type Task = Schemas['MaintenanceTaskStatus'];

export const active = (task: Task | undefined) => !!task && (!!task.running_since || task.requested);

export function taskState(task: Task): { tone: Tone; label: string } {
  if (task.running_since) return { tone: 'busy', label: 'En cours' };
  if (task.requested) return { tone: 'busy', label: 'En attente' };
  if (task.outcome === 'failed') return { tone: 'bad', label: 'Échec' };
  if (task.outcome === 'partial') return { tone: 'warn', label: 'Inachevée, reprendra' };
  if (task.outcome === 'done') return { tone: 'ok', label: 'Réussie' };
  return { tone: 'muted', label: 'Pas encore faite' };
}

export function useTasks(tenant: string | undefined, enabled: boolean) {
  return useQuery({
    queryKey: ['admin', tenant, 'maintenance'],
    queryFn: ({ signal }) =>
      api('get', '/api/v1/tenants/{tenant}/maintenance', { path: { tenant: tenant as string }, signal }),
    enabled: enabled && !!tenant,
    refetchInterval: (q) => (q.state.data?.some(active) ? 2000 : false),
  });
}
