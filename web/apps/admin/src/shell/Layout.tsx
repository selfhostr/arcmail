// Le cadre de l'administration : une barre en haut (les trois pages, ce qui attend, le profil) et la page dessous.
// Un compte sans droit d'administration n'y voit rien.
import { useMe } from '@arcmail/api';
import { Announcer, Button, cx, EmptyState, IconShield, Logo, menuStyles, ToastRegion } from '@arcmail/ui';
import { useProfile, useSignOutOrTell } from '@arcmail/ui/app';
import { Link, Outlet, useRouter, useRouterState } from '@tanstack/react-router';
import { Button as AriaButton, Menu, MenuItem, MenuTrigger, Popover } from 'react-aria-components';
import { useAttention } from '../attention.ts';
import { KeyReminder } from '../screens/setup/KeyReminder.tsx';
import { canEnter } from './access.ts';
import css from './Layout.module.css';
import { pages, t } from './strings.ts';

export function Layout() {
  const me = useMe().data;
  if (!me) return null;
  return canEnter(me) ? <Frame instance={me.instance_admin} /> : <Denied />;
}

function Frame({ instance }: { instance: boolean }) {
  const path = useRouterState({ select: (s) => s.location.pathname });
  const { profile, dialog } = useProfile();
  const sections = instance
    ? ([
        ['/clients', pages.clients],
        ['/server', pages.server],
        ['/settings', pages.settings],
      ] as const)
    : ([['/clients', pages.clients]] as const);
  return (
    <div className={css.app}>
      <a className="skip" href="#main">
        {t.skip}
      </a>
      <header className={css.bar}>
        <span className={css.brand}>
          <Logo size={24} />
          <span>{t.product}</span>
        </span>
        <nav aria-label={t.nav} className={css.nav}>
          {sections.map(([to, label]) => (
            <Link
              key={to}
              to={to as never}
              className={css.tab}
              aria-current={path.startsWith(to) ? 'page' : undefined}
            >
              {label}
            </Link>
          ))}
        </nav>
        <div className={css.end}>
          <Pending />
          <MenuTrigger>
            <AriaButton className={css.profile} aria-label={t.profile(profile.name)}>
              {profile.name.charAt(0).toUpperCase()}
            </AriaButton>
            <Popover placement="bottom end" offset={4} className={menuStyles.popover}>
              <Menu
                aria-label={t.account}
                className={menuStyles.menu}
                onAction={(key) => profile.items.find((i) => i.id === key)?.onAction()}
              >
                {profile.items.map((i) => (
                  <MenuItem
                    key={i.id}
                    id={i.id}
                    textValue={i.label}
                    className={cx(menuStyles.item, i.danger && menuStyles.itemDanger)}
                  >
                    {i.icon}
                    {i.id === 'settings' ? t.account : i.label}
                  </MenuItem>
                ))}
              </Menu>
            </Popover>
          </MenuTrigger>
        </div>
      </header>
      <main id="main" className={css.main} tabIndex={-1}>
        <Outlet />
        <ToastRegion />
      </main>
      {dialog}
      <KeyReminder />
      <Announcer />
    </div>
  );
}

/** « 2 à traiter », d'où que l'on soit ; rien quand rien n'attend. */
function Pending() {
  const attention = useAttention();
  const count = attention.items.length;
  // Rien tant que tout n'est pas lu : un compte partiel changerait sous les yeux.
  if (attention.pending || (count === 0 && !attention.failed)) return null;
  return (
    <Link
      to={'/server' as never}
      className={css.pending}
      data-tone={attention.items.some((i) => i.tone === 'bad') ? 'bad' : 'warn'}
    >
      {count ? t.todo(count) : t.todoPartial}
    </Link>
  );
}

function Denied() {
  const router = useRouter();
  const signOut = useSignOutOrTell(() => void router.navigate({ to: '/login' } as never));
  // Sans le cadre, l'avis d'une déconnexion en échec n'aurait nulle part où s'afficher.
  return (
    <>
      <EmptyState
        level={1}
        icon={<IconShield />}
        title={t.denied}
        action={<Button onPress={signOut}>{t.logout}</Button>}
      />
      <ToastRegion />
    </>
  );
}
