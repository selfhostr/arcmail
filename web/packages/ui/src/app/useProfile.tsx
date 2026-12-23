// Le menu du profil commun : Réglages (thème, mot de passe), puis Se déconnecter.
import { changePassword, errorMessage, useMe, useSignOut } from '@arcmail/api';
import { useQueryClient } from '@tanstack/react-query';
import { useRouter } from '@tanstack/react-router';
import { useState } from 'react';
import { AccountDialog } from '../dialogs/AccountDialog.tsx';
import { IconLogout, IconSettings } from '../icons.tsx';
import type { ProfileItem } from '../shell/ProfileMenu.tsx';
import { t } from '../strings.ts';
import { showToast } from '../toast/store.ts';
import { TwoFactorRow } from './TwoFactorRow.tsx';

/** Se déconnecter ; si le serveur ne l'a pas fait, on le dit : la session ouvre toujours. */
export function useSignOutOrTell(after: () => void): () => void {
  const signOut = useSignOut(after);
  return () =>
    void signOut().catch((e) => {
      showToast({
        slot: 'sign-out',
        tone: 'error',
        text: `${t.signOutFailed} ${errorMessage(e)}`,
        close: { label: t.close },
      });
    });
}

export function useProfile(extra: readonly ProfileItem[] = []) {
  const router = useRouter();
  const queryClient = useQueryClient();
  const me = useMe().data;
  const [open, setOpen] = useState(false);
  const toLogin = (notice: 'signedOut' | 'passwordChanged') =>
    router.navigate({ to: '/login', search: { notice }, replace: true } as never);
  const signOut = useSignOutOrTell(() => void toLogin('signedOut'));
  // Le serveur a fermé cette session aussi : partir d'abord, oublier ensuite.
  const change = async (current: string, next: string) => {
    await changePassword(current, next);
    await toLogin('passwordChanged');
    queryClient.clear();
  };
  const items: ProfileItem[] = [
    { id: 'settings', label: t.settings, icon: <IconSettings />, onAction: () => setOpen(true) },
    ...extra,
    { id: 'logout', label: t.logout, icon: <IconLogout />, danger: true, onAction: signOut },
  ];
  const name = me ? (me.login ?? t.account) : '';
  return {
    profile: { name, items },
    dialog: (
      <AccountDialog
        open={open}
        onClose={() => setOpen(false)}
        onChangePassword={change}
        security={<TwoFactorRow />}
      />
    ),
  };
}
