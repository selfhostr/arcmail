// Les routes de la consultation. Les adresses sont décrites dans shell/paths.ts. Sous un client, un seul écran reste
// monté d'une liste à l'autre : les routes en dessous ne disent que l'adresse.
import { meQuery } from '@arcmail/api';
import { EmptyState, ErrorView, IconArchive, NotFound } from '@arcmail/ui';
import { AppRoot, LoginRoute, requireSession, validateLoginSearch } from '@arcmail/ui/app';
import type { QueryClient } from '@tanstack/react-query';
import { createRootRoute, createRoute, createRouter, redirect } from '@tanstack/react-router';
import { MailScreen } from './screens/list/MailScreen.tsx';
import { Layout } from './shell/Layout.tsx';
import { scopePath } from './shell/paths.ts';
import { t } from './shell/strings.ts';
import { preferredTenant } from './shell/tenant.ts';

/** Des paramètres en texte simple : `?m=12&q=facture`, sans les guillemets du format du routeur. */
export const parseSearch = (search: string): Record<string, string> =>
  Object.fromEntries(new URLSearchParams(search));

export function stringifySearch(search: Record<string, unknown>): string {
  const query = new URLSearchParams();
  for (const [k, v] of Object.entries(search)) {
    if (v !== undefined && v !== null && v !== '') query.set(k, String(v));
  }
  const text = query.toString();
  return text ? `?${text}` : '';
}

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
    component: () => <LoginRoute />,
  });
  const session = createRoute({
    getParentRoute: () => root,
    id: 'session',
    beforeLoad: requireSession(queryClient),
    component: Layout,
  });
  const home = createRoute({
    getParentRoute: () => session,
    path: '/',
    beforeLoad: async () => {
      const me = await queryClient.ensureQueryData(meQuery);
      const tenant = preferredTenant(me.tenants);
      if (tenant) throw redirect({ to: scopePath(tenant, { kind: 'home' }), replace: true } as never);
    },
    component: () => (
      <div style={{ margin: 'auto' }}>
        <EmptyState level={1} icon={<IconArchive />} title={t.noTenant} description={t.noTenantHint} />
      </div>
    ),
  });
  const tenant = createRoute({ getParentRoute: () => session, path: '/t/$tenant', component: MailScreen });
  const lists = [
    '/',
    'accounts/$account',
    'archives/$archive',
    'archives/$archive/folders/$folder',
    'search',
  ].map((path) => createRoute({ getParentRoute: () => tenant, path, component: () => null }));
  // Une adresse inconnue garde le cadre, comme dans Plimail.
  const unknown = createRoute({ getParentRoute: () => session, path: '$', component: () => <NotFound /> });
  return createRouter({
    routeTree: root.addChildren([login, session.addChildren([home, tenant.addChildren(lists), unknown])]),
    defaultNotFoundComponent: () => <NotFound />,
    parseSearch,
    stringifySearch,
  });
}
