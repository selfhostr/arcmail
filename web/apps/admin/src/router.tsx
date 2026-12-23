// Les routes de l'administration : trois pages. L'adresse de la page Clients porte le client ouvert.
import { ErrorView, NotFound } from '@arcmail/ui';
import { AppRoot, requireSession, validateLoginSearch } from '@arcmail/ui/app';
import type { QueryClient } from '@tanstack/react-query';
import { createRootRoute, createRoute, createRouter, redirect } from '@tanstack/react-router';
import { ClientsScreen } from './screens/clients/ClientsScreen.tsx';
import { ServerScreen } from './screens/server/ServerScreen.tsx';
import { SettingsScreen } from './screens/settings/SettingsScreen.tsx';
import { AdminLogin } from './screens/setup/AdminLogin.tsx';
import { SetupScreen } from './screens/setup/SetupScreen.tsx';
import { Layout } from './shell/Layout.tsx';

export function makeRouter(queryClient: QueryClient) {
  const root = createRootRoute({
    component: AppRoot,
    notFoundComponent: () => <NotFound />,
    errorComponent: ({ error }) => <ErrorView error={error} />,
  });
  const login = createRoute({
    getParentRoute: () => root,
    path: '/login',
    validateSearch: validateLoginSearch,
    component: AdminLogin,
  });
  const setup = createRoute({ getParentRoute: () => root, path: '/setup', component: SetupScreen });
  const session = createRoute({
    getParentRoute: () => root,
    id: 'session',
    beforeLoad: requireSession(queryClient),
    component: Layout,
  });
  const page = <P extends string>(path: P, component: () => React.ReactNode) =>
    createRoute({ getParentRoute: () => session, path, component });
  const home = createRoute({
    getParentRoute: () => session,
    path: '/',
    beforeLoad: () => {
      throw redirect({ to: '/clients' } as never);
    },
  });
  const pages = [
    home,
    page('/clients', ClientsScreen),
    page('/clients/$tenant', ClientsScreen),
    page('/server', ServerScreen),
    page('/settings', SettingsScreen),
    // Une adresse inconnue garde le cadre, comme dans Plimail.
    page('$', () => <NotFound />),
  ];
  return createRouter({
    routeTree: root.addChildren([login, setup, session.addChildren(pages)]),
    defaultNotFoundComponent: () => <NotFound />,
  });
}
