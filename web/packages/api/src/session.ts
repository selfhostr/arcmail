// La session par cookie (docs/web.md) : le JavaScript ne voit jamais de jeton.
import { queryOptions, useQuery, useQueryClient } from '@tanstack/react-query';
import { api } from './client.ts';
import { ApiError } from './errors.ts';
import type { LoginChallenge } from './two-factor.ts';
import type { Me } from './types.ts';

export const meQuery = queryOptions({
  queryKey: ['me'],
  queryFn: ({ signal }) => api('get', '/api/v1/auth/me', { signal }),
  staleTime: 60_000,
});

export function useMe() {
  return useQuery(meQuery);
}

/**
 * Connexion : le serveur pose le cookie, ou demande une seconde étape (aucune session alors). Rejette avec un
 * message court, pareil pour un identifiant inconnu.
 */
export async function login(name: string, password: string): Promise<LoginChallenge | null> {
  try {
    const done = await api('post', '/api/v1/auth/login', { body: { login: name, password } });
    return done && 'challenge' in done ? done : null;
  } catch (e) {
    if (e instanceof ApiError && (e.status === 400 || e.status === 401)) {
      throw new Error('Identifiant ou mot de passe incorrect.');
    }
    throw e;
  }
}

/** Rejette si la session vit peut-être encore ; une session déjà finie est ce qu'on demandait. */
export async function logout(): Promise<void> {
  try {
    await api('post', '/api/v1/auth/logout');
  } catch (e) {
    if (!(e instanceof ApiError && e.status === 401)) throw e;
  }
}

/** Réussi, le serveur ferme toutes les sessions, celle-ci comprise : à l'appelant de revenir à la connexion. */
export async function changePassword(current: string, next: string): Promise<void> {
  try {
    await api('put', '/api/v1/auth/password', { body: { current, new: next } });
  } catch (e) {
    // Pas un 401 : la session reste bonne. Le message dit lequel des deux mots de passe est refusé.
    if (e instanceof ApiError && e.status === 422 && e.detail === 'mot de passe actuel incorrect') {
      throw new Error('Mot de passe actuel incorrect.');
    }
    throw e;
  }
}

/**
 * Déconnexion : le serveur d'abord, puis plus rien de la session ne reste en mémoire. S'il n'a pas répondu, le
 * cookie ouvre toujours : on rejette, sans faire croire à une déconnexion.
 */
export function useSignOut(after: () => void): () => Promise<void> {
  const queryClient = useQueryClient();
  return async () => {
    await logout();
    after();
    queryClient.clear();
  };
}

/** Qui administre : l'instance, ou au moins un client. Le reste n'est pas montré. */
export function isAdmin(me: Me): boolean {
  return me.instance_admin || me.tenants.some((t) => t.role === 'admin');
}
