// La double authentification : la seconde étape de la connexion (sans session, avec l'état rendu par la
// connexion) et la gestion depuis le profil.
import { queryOptions } from '@tanstack/react-query';
import { api } from './client.ts';
import { ApiError } from './errors.ts';
import type { Schemas } from './types.ts';

export type LoginChallenge = Schemas['LoginChallenge'];
export type SecondFactor = Schemas['SecondFactor'];
export type Enrollment = Schemas['Enrollment'];

/** L'état intermédiaire ne vaut plus rien : reprendre au mot de passe. */
export const challengeIsOver = (e: unknown) => e instanceof ApiError && e.code === 'challenge_expired';

export async function verifySecondFactor(challenge: string, code: string): Promise<void> {
  await api('post', '/api/v1/auth/second-factor/verify', { body: { challenge, code } });
}

export function setupSecondFactor(challenge: string) {
  return api('post', '/api/v1/auth/second-factor/setup', { body: { challenge } });
}

/** Active, ouvre la session et rend les codes de secours. */
export async function confirmSecondFactor(challenge: string, code: string): Promise<string[]> {
  const done = await api('post', '/api/v1/auth/second-factor/setup/confirm', { body: { challenge, code } });
  return done.recovery_codes;
}

export const secondFactorQuery = queryOptions({
  queryKey: ['second-factor'],
  queryFn: ({ signal }) => api('get', '/api/v1/auth/second-factor', { signal }),
});

export function enrollSecondFactor(password: string) {
  return api('post', '/api/v1/auth/second-factor/enroll', { body: { password } });
}

export async function activateSecondFactor(code: string): Promise<string[]> {
  return (await api('post', '/api/v1/auth/second-factor/activate', { body: { code } })).recovery_codes;
}

export async function disableSecondFactor(password: string, code: string): Promise<void> {
  await api('post', '/api/v1/auth/second-factor/disable', { body: { password, code } });
}

export async function renewRecoveryCodes(password: string, code: string): Promise<string[]> {
  const made = await api('post', '/api/v1/auth/second-factor/recovery-codes', { body: { password, code } });
  return made.recovery_codes;
}
