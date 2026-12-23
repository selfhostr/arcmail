// Les utilisateurs de l'instance, tous clients confondus : ce qu'on ne fait pas depuis un client.
import { api, type User, useMe } from '@arcmail/api';
import {
  cx,
  formatDate,
  kit,
  LoadError,
  type MenuAction,
  RowMenu,
  SkeletonRows,
  TextButton,
  Window,
} from '@arcmail/ui';
import { useMutation, useQuery } from '@tanstack/react-query';
import { useState } from 'react';
import { notify, useRefresh, usersQuery, why } from '../users/api.ts';
import { ConfirmAction, type Confirmed, CreateDialog, PasswordDialog } from '../users/dialogs.tsx';
import { RemoveSecondFactorDialog, SecondFactorTag, secondFactorText } from '../users/SecondFactor.tsx';
import { s } from '../users/strings.ts';
import css from './Settings.module.css';
import { t } from './strings.ts';

type Asked = { kind: 'create' } | { kind: 'password' | 'unfactor' | Confirmed; user: User };

const MANY = 8;

export function InstanceUsers({ onClose }: { onClose: () => void }) {
  const me = useMe().data;
  const list = useQuery(usersQuery(null));
  const refresh = useRefresh();
  const [asked, setAsked] = useState<Asked | null>(null);
  const [search, setSearch] = useState('');
  const close = () => setAsked(null);
  const done = (message: string) => {
    close();
    notify(message);
  };
  const enable = useMutation({
    mutationFn: (user: User) =>
      api('patch', '/api/v1/users/{user}', { path: { user: user.id }, body: { disabled: false } }),
    onSuccess: async (_, user) => {
      await refresh();
      notify(s.done.enable(user.login));
    },
    onError: (e) => notify(why(e), 'error'),
  });

  const actions = (user: User) => {
    const items: MenuAction[] = [];
    const add = (id: 'password' | 'unfactor' | Confirmed, label: string, danger = false) =>
      items.push({ id, label, danger, onAction: () => setAsked({ kind: id, user }) });
    if (user.manageable) {
      add('password', s.password);
      if (user.two_factor && user.id !== me?.id) add('unfactor', secondFactorText.remove);
      if (user.disabled) items.push({ id: 'enable', label: s.enable, onAction: () => enable.mutate(user) });
      else add('disable', s.disable);
    }
    if (user.instance_admin) add('removeAdmin', s.removeAdmin);
    else add('makeAdmin', s.makeAdmin);
    if (user.manageable) add('remove', s.remove, true);
    return items;
  };

  const users = list.data ?? [];
  const shown = users.filter((u) => u.login.toLowerCase().includes(search.trim().toLowerCase()));
  return (
    <Window open title={t.usersTitle} onClose={onClose}>
      <div className={css.users}>
        <div className={css.usersHead}>
          {users.length > MANY && (
            <input
              type="search"
              className={cx(kit.input, css.usersSearch)}
              aria-label={s.title}
              placeholder={s.title}
              value={search}
              onChange={(e) => setSearch(e.target.value)}
            />
          )}
          <TextButton onPress={() => setAsked({ kind: 'create' })}>{s.create}</TextButton>
        </div>
        {list.isPending ? (
          <SkeletonRows count={3} />
        ) : list.isError ? (
          <LoadError message={s.loadError} onRetry={() => void list.refetch()} />
        ) : (
          <ul aria-label={s.listInstance}>
            {shown.map((user) => (
              <li key={user.id} className={css.line}>
                <span className={css.user}>
                  <span>
                    {user.login}
                    {user.id === me?.id && <span className={css.tag}>{s.you}</span>}
                    {user.instance_admin && <span className={css.tag}>{s.instanceTag}</span>}
                    {user.disabled && <span className={css.tag}>{s.disabled}</span>}
                    {user.two_factor && <SecondFactorTag />}
                  </span>
                  <span className={css.sub}>{s.createdOn(formatDate(user.created_at))}</span>
                </span>
                <RowMenu label={s.actions(user.login)} actions={actions(user)} />
              </li>
            ))}
          </ul>
        )}
      </div>
      {asked?.kind === 'create' && <CreateDialog tenant={null} onClose={close} onDone={done} />}
      {asked?.kind === 'password' && <PasswordDialog user={asked.user} onClose={close} onDone={done} />}
      {asked?.kind === 'unfactor' && (
        <RemoveSecondFactorDialog user={asked.user} onClose={close} onDone={done} />
      )}
      {asked && asked.kind !== 'create' && asked.kind !== 'password' && asked.kind !== 'unfactor' && (
        <ConfirmAction kind={asked.kind} user={asked.user} tenant={undefined} onClose={close} onDone={done} />
      )}
    </Window>
  );
}
