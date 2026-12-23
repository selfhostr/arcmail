import {
  ApiError,
  challengeIsOver,
  confirmSecondFactor,
  type LoginChallenge,
  login,
  meQuery,
  setupSecondFactor,
  verifySecondFactor,
} from '@arcmail/api';
import { type QueryClient, useQueryClient } from '@tanstack/react-query';
import { redirect, useRouter, useRouterState } from '@tanstack/react-router';
import { useEffect, useState } from 'react';
import { LoginScreen } from '../auth/LoginScreen.tsx';
import { CodeScreen, EnrollScreen } from '../auth/SecondStep.tsx';

type LoginNotice = 'expired' | 'signedOut' | 'passwordChanged' | 'stepExpired';

export type LoginSearch = { redirect?: string; notice?: LoginNotice };

export function validateLoginSearch(search: Record<string, unknown>): LoginSearch {
  const out: LoginSearch = {};
  if (typeof search.redirect === 'string' && search.redirect !== '') out.redirect = search.redirect;
  const notices: readonly unknown[] = ['expired', 'signedOut', 'passwordChanged', 'stepExpired'];
  if (notices.includes(search.notice)) out.notice = search.notice as LoginNotice;
  return out;
}

/** La page à ouvrir après la connexion : un chemin de l'application, jamais une autre origine. */
export function safeRedirect(target: unknown): string {
  if (typeof target !== 'string' || !target.startsWith('/') || target.startsWith('//')) return '/';
  // Une contre-oblique ou un caractère de contrôle peut changer d'hôte une fois l'adresse lue.
  if ([...target].some((c) => c === '\\' || c.charCodeAt(0) < 0x20 || c.charCodeAt(0) === 0x7f)) return '/';
  const base = 'http://arcmail.invalid';
  const url = new URL(target, base);
  if (url.origin !== base || url.pathname === '/login') return '/';
  return url.pathname + url.search + url.hash;
}

/** `beforeLoad` des routes sous session. Un serveur injoignable remonte à la page d'erreur. */
export function requireSession(queryClient: QueryClient) {
  return async ({ location }: { location: { href: string } }) => {
    try {
      await queryClient.ensureQueryData(meQuery);
    } catch (e) {
      if (e instanceof ApiError && e.status === 401) {
        throw redirect({ to: '/login', search: { redirect: location.href } } as never);
      }
      throw e;
    }
  };
}

export function useTitle(page: string, brand = 'Arcmail') {
  useEffect(() => {
    document.title = `${page} — ${brand}`;
  }, [page, brand]);
}

/** La page `/login`. */
export function LoginRoute({ brand }: { brand?: string }) {
  const router = useRouter();
  const queryClient = useQueryClient();
  const search = useRouterState({ select: (s) => validateLoginSearch(s.location.search) });
  useTitle('Connexion', brand);
  const [challenge, setChallenge] = useState<LoginChallenge | null>(null);
  const [expired, setExpired] = useState(false);
  const enter = () => {
    queryClient.clear();
    router.history.push(safeRedirect(search.redirect));
  };
  const restart = (over: boolean) => {
    setExpired(over);
    setChallenge(null);
  };
  // Une étape close ramène au mot de passe ; le reste est l'erreur du formulaire.
  const step = async <T,>(call: Promise<T>): Promise<T> => {
    try {
      return await call;
    } catch (e) {
      if (challengeIsOver(e)) restart(true);
      throw e;
    }
  };
  if (challenge?.step === 'enroll') {
    const id = challenge.challenge;
    return (
      <EnrollScreen
        key={id}
        load={() => step(setupSecondFactor(id))}
        onSubmit={(code) => step(confirmSecondFactor(id, code))}
        onDone={enter}
        onBack={() => restart(false)}
      />
    );
  }
  if (challenge) {
    return (
      <CodeScreen
        onSubmit={async (code) => {
          await step(verifySecondFactor(challenge.challenge, code));
          enter();
        }}
        onBack={() => restart(false)}
      />
    );
  }
  return (
    <LoginScreen
      notice={expired ? 'stepExpired' : search.notice}
      onSubmit={async (name, password) => {
        const next = await login(name, password);
        setExpired(false);
        if (next) setChallenge(next);
        else enter();
      }}
    />
  );
}
