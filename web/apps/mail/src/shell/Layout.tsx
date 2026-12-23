// Le cadre de la consultation : « Rechercher », la colonne des comptes et le profil.
import { useMe } from '@arcmail/api';
import { IconSearch, Shell } from '@arcmail/ui';
import { useProfile } from '@arcmail/ui/app';
import { Outlet, useRouter, useRouterState } from '@tanstack/react-router';
import { focusSearch } from '../screens/search/focus.ts';
import { Nav } from './Nav.tsx';
import { parsePath, scopePath } from './paths.ts';
import { t } from './strings.ts';
import { preferredTenant } from './tenant.ts';

export function Layout() {
  const router = useRouter();
  const pathname = useRouterState({ select: (s) => s.location.pathname });
  const tenants = useMe().data?.tenants ?? [];
  const found = parsePath(pathname);
  const tenant = tenants.find((x) => x.id === found?.tenant)?.id ?? preferredTenant(tenants);
  const { profile, dialog } = useProfile();
  return (
    <Shell
      pathKey={pathname}
      primary={{
        label: t.search,
        icon: <IconSearch />,
        // Le champ est déjà au-dessus de la liste ; ailleurs (page introuvable), on y va.
        onPress: () => {
          if ((!found || found.scope.kind === 'home') && tenant)
            router.history.push(scopePath(tenant, { kind: 'search' }));
          focusSearch();
        },
      }}
      nav={(compact) => tenant && <Nav tenant={tenant} scope={found?.scope ?? null} compact={compact} />}
      profile={profile}
    >
      <Outlet />
      {dialog}
    </Shell>
  );
}
