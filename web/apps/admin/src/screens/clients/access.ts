// Cocher et décocher les boîtes d'un utilisateur prend effet tout de suite. Le serveur reçoit la liste entière :
// les envois d'un même utilisateur se suivent un à un, et chacun porte le dernier choix, pour que deux clics
// rapides ne s'écrasent pas. Un échec remet les cases sur ce que le serveur a gardé, et le dit.
import { api, type User } from '@arcmail/api';
import { showToast } from '@arcmail/ui';
import { type QueryClient, useQueryClient } from '@tanstack/react-query';
import { useState, useSyncExternalStore } from 'react';
import { usersQuery, why } from '../users/api.ts';
import { t } from './strings.ts';

type Wanted = { accounts: number[]; saved: number[] };

function createStore(client: QueryClient) {
  const wanted = new Map<string, Wanted>();
  const listeners = new Set<() => void>();
  let version = 0;
  const changed = () => {
    version += 1;
    for (const listen of listeners) listen();
  };

  const send = async (tenant: string, user: User, key: string, entry: Wanted) => {
    const same = (a: number[], b: number[]) => a.length === b.length && a.every((x) => b.includes(x));
    try {
      while (!same(entry.accounts, entry.saved)) {
        const sent = entry.accounts;
        await api('put', '/api/v1/tenants/{tenant}/users/{user}/role', {
          path: { tenant, user: user.id },
          body: { role: 'user', accounts: sent },
        });
        entry.saved = sent;
      }
    } catch (e) {
      showToast({ text: t.accessFailed(user.login, why(e)), tone: 'error', close: { label: 'Fermer' } });
    }
    // La liste relue remplace le choix local, sans repasser par l'ancienne.
    const { queryKey } = usersQuery(tenant);
    await client.cancelQueries({ queryKey });
    client.setQueryData<User[]>(queryKey, (old) =>
      old?.map((u) => (u.id === user.id ? { ...u, accounts: entry.saved } : u)),
    );
    wanted.delete(key);
    changed();
    await client.invalidateQueries({ queryKey: ['users'] });
  };

  return {
    subscribe: (listen: () => void) => {
      listeners.add(listen);
      return () => {
        listeners.delete(listen);
      };
    },
    version: () => version,
    accounts: (tenant: string, user: User) => wanted.get(`${tenant} ${user.id}`)?.accounts ?? user.accounts,
    toggle(tenant: string, user: User, account: number) {
      const key = `${tenant} ${user.id}`;
      const pending = wanted.get(key);
      const now = pending?.accounts ?? user.accounts;
      const accounts = now.includes(account) ? now.filter((a) => a !== account) : [...now, account];
      const entry = pending ?? { accounts, saved: user.accounts };
      entry.accounts = accounts;
      wanted.set(key, entry);
      changed();
      // Un envoi en cours prendra ce choix à sa suite.
      if (!pending) void send(tenant, user, key, entry);
    },
  };
}

// Hors des composants : changer de client pendant un envoi ne doit pas l'oublier.
const stores = new WeakMap<QueryClient, ReturnType<typeof createStore>>();

export function useAccess(tenant: string) {
  const client = useQueryClient();
  const [store] = useState(() => {
    const found = stores.get(client) ?? createStore(client);
    stores.set(client, found);
    return found;
  });
  useSyncExternalStore(store.subscribe, store.version);
  return {
    accounts: (user: User) => store.accounts(tenant, user),
    toggle: (user: User, account: number) => store.toggle(tenant, user, account),
  };
}
