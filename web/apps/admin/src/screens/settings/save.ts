// Chaque réglage s'enregistre au changement. Le serveur écrit certains réglages en entier : les écritures se
// suivent une à une, pour que deux changements rapprochés ne s'écrasent pas.
import { api, errorMessage, type Schemas } from '@arcmail/api';
import { type QueryClient, useQueryClient } from '@tanstack/react-query';
import { useRef, useState } from 'react';
import { type MaintenanceSettings, maintenanceKey, settingsKey } from './queries.ts';

const chains = new WeakMap<QueryClient, Promise<unknown>>();

function enqueue<T>(client: QueryClient, job: () => Promise<T>): Promise<T> {
  const next = (chains.get(client) ?? Promise.resolve()).then(job);
  chains.set(
    client,
    next.catch(() => undefined),
  );
  return next;
}

export function useWrites() {
  const client = useQueryClient();
  return {
    settings: (patch: Schemas['SettingsInput']) =>
      enqueue(client, async () => {
        const next = await api('patch', '/api/v1/settings', { body: patch });
        client.setQueryData(settingsKey, next);
      }),
    /** L'API lit et écrit ces réglages en entier : on repart de la dernière lecture du serveur. */
    maintenance: (change: (current: MaintenanceSettings) => MaintenanceSettings) =>
      enqueue(client, async () => {
        const current = await api('get', '/api/v1/maintenance/settings');
        const next = await api('put', '/api/v1/maintenance/settings', { body: change(current) });
        client.setQueryData(maintenanceKey, next);
        // La destination et la durée de garde changent ce que les sauvegardes disent.
        await client.invalidateQueries({ queryKey: ['admin', 'backup'] });
      }),
  };
}

export type Saving = { state: 'idle' | 'saved' } | { state: 'saving' } | { state: 'failed'; why: string };

/** La valeur choisie reste affichée le temps de l'envoi ; un échec remet l'ancienne et le dit. */
export function useSaving<T>(value: T, save: (next: T) => Promise<unknown>) {
  const [draft, setDraft] = useState<{ value: T } | null>(null);
  const [status, setStatus] = useState<Saving>({ state: 'idle' });
  const last = useRef(0);
  const commit = async (next: T) => {
    const turn = ++last.current;
    setDraft({ value: next });
    setStatus({ state: 'saving' });
    let result: Saving = { state: 'saved' };
    try {
      await save(next);
    } catch (e) {
      result = { state: 'failed', why: errorMessage(e) };
    }
    // Un choix plus récent attend son tour : c'est lui qu'on montre.
    if (turn !== last.current) return;
    setDraft(null);
    setStatus(result);
  };
  const refuse = (why: string) => {
    setDraft(null);
    setStatus({ state: 'failed', why });
  };
  return { shown: draft ? draft.value : value, status, commit, refuse };
}
