// Les utilisateurs du client. En choisir un montre ses accès dans le tableau des boîtes et ses actions sous lui.
import { type User, useMe } from '@arcmail/api';
import {
  cx,
  IconPlus,
  KitIconButton,
  kit,
  LoadError,
  type MenuAction,
  RowMenu,
  SkeletonRows,
  TextButton,
} from '@arcmail/ui';
import { useState } from 'react';
import { SecondFactorTag, secondFactorText } from '../users/SecondFactor.tsx';
import { s as users } from '../users/strings.ts';
import css from './Clients.module.css';
import { t } from './strings.ts';

export type UserAsk =
  | 'role'
  | 'add'
  | 'password'
  | 'unfactor'
  | 'enable'
  | 'disable'
  | 'unrole'
  | 'remove'
  | 'makeAdmin'
  | 'removeAdmin';

const MANY = 8;
const fold = (s: string) => s.normalize('NFD').replace(/\p{M}/gu, '').toLowerCase();

export function People({
  users: query,
  access,
  manage,
  instance,
  selected,
  onSelect,
  onCreate,
  onExisting,
  onAsk,
}: {
  users: { data: User[] | undefined; isError: boolean; refetch: () => unknown };
  access: { accounts: (user: User) => number[] };
  manage: boolean;
  instance: boolean;
  selected: string | null;
  onSelect: (id: string | null) => void;
  onCreate: () => void;
  onExisting: () => void;
  onAsk: (ask: UserAsk, user: User) => void;
}) {
  const me = useMe().data;
  const [search, setSearch] = useState('');
  const list = query.data ?? [];
  const wanted = fold(search.trim());
  const shown = list.filter((u) => fold(u.login).includes(wanted));

  const hint = (user: User) => {
    const role = user.role ? users.roles[user.role] : '';
    const sees = user.role === 'user' ? t.seesBoxes(role, access.accounts(user).length) : t.seesAllHint(role);
    return [sees, user.disabled && t.disabled, user.id === me?.id && t.you].filter(Boolean).join(', ');
  };

  const more = (user: User): MenuAction[] => {
    const items: MenuAction[] = [];
    const add = (id: UserAsk, label: string, danger = false) =>
      items.push({ id, label, danger, onAction: () => onAsk(id, user) });
    // La sienne se retire dans son profil, avec un code.
    if (user.two_factor && user.manageable && user.id !== me?.id) add('unfactor', secondFactorText.remove);
    if (user.manageable) {
      if (user.disabled) add('enable', users.enable);
      else add('disable', users.disable);
    }
    if (instance) {
      if (user.instance_admin) add('removeAdmin', users.removeAdmin);
      else add('makeAdmin', users.makeAdmin);
    }
    add('unrole', users.unrole, true);
    if (user.manageable) add('remove', users.remove, true);
    return items;
  };

  return (
    <section className={css.people} aria-label={t.users}>
      <div className={css.peopleHead}>
        <h2>{t.users}</h2>
        {manage && (
          <span>
            <KitIconButton aria-label={t.newUser} icon={<IconPlus />} onPress={onCreate} />
            {instance && (
              <RowMenu
                label={t.userMenu}
                actions={[{ id: 'existing', label: t.addExisting, onAction: onExisting }]}
              />
            )}
          </span>
        )}
      </div>
      {list.length > MANY && (
        <input
          type="search"
          className={cx(kit.input, css.userSearch)}
          aria-label={t.searchUser}
          placeholder={t.searchUser}
          value={search}
          onChange={(e) => setSearch(e.target.value)}
        />
      )}
      <div className={css.peopleScroll}>
        {query.isError ? (
          <LoadError message={t.usersError} onRetry={() => void query.refetch()} />
        ) : !query.data ? (
          <SkeletonRows count={3} />
        ) : shown.length === 0 ? (
          <p className={css.quiet}>{wanted ? t.none : t.noUser}</p>
        ) : (
          <ul aria-label={t.users}>
            {shown.map((user) => (
              <li key={user.id}>
                <button
                  type="button"
                  className={css.person}
                  aria-pressed={selected === user.id}
                  onClick={() => onSelect(selected === user.id ? null : user.id)}
                >
                  <span className={css.avatar} aria-hidden="true">
                    {user.login.charAt(0).toUpperCase()}
                  </span>
                  <span className={css.boxText}>
                    <span className={css.name}>
                      {user.login}
                      {user.two_factor && <SecondFactorTag />}
                    </span>
                    <span className={css.sub}>{hint(user)}</span>
                  </span>
                </button>
                {manage && selected === user.id && (
                  <div className={css.personActions}>
                    {user.manageable && (
                      <TextButton onPress={() => onAsk('password', user)}>{t.password}</TextButton>
                    )}
                    <TextButton onPress={() => onAsk('role', user)}>{t.role}</TextButton>
                    <RowMenu label={t.menuOf(user.login)} actions={more(user)} />
                  </div>
                )}
              </li>
            ))}
          </ul>
        )}
      </div>
    </section>
  );
}
