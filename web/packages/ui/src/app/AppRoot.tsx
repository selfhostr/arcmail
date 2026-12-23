// La racine des deux applications : les liens des briques passent par le routeur, et une session qui s'arrête
// ramène à la connexion, puis à la page quittée.
import { meQuery, onUnauthorized } from '@arcmail/api';
import { useQueryClient } from '@tanstack/react-query';
import { Outlet, useRouter } from '@tanstack/react-router';
import { useEffect } from 'react';
import { RouterProvider as AriaRouterProvider } from 'react-aria-components';

export function AppRoot() {
  const router = useRouter();
  const queryClient = useQueryClient();
  useEffect(() => {
    let leaving = false;
    return onUnauthorized(() => {
      // Sans session connue, c'est la garde de route qui renvoie à la connexion.
      if (leaving || !queryClient.getQueryData(meQuery.queryKey)) return;
      leaving = true;
      const redirect = router.state.location.href;
      void router
        .navigate({ to: '/login', search: { redirect, notice: 'expired' }, replace: true } as never)
        // Partir d'abord, oublier ensuite : la page quittée ne doit pas tout redemander.
        .then(() => queryClient.clear())
        .finally(() => {
          leaving = false;
        });
    });
  }, [router, queryClient]);
  return (
    <AriaRouterProvider
      navigate={(to) => void router.navigate({ to } as never)}
      useHref={(href) => router.history.createHref(href)}
    >
      <Outlet />
    </AriaRouterProvider>
  );
}
