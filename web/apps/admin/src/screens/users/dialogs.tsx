import { api, type Membership, type Role, type User } from '@arcmail/api';
import { Check, ConfirmDialog, Field, FormDialog, InfoTip } from '@arcmail/ui';
import { useMutation } from '@tanstack/react-query';
import { useState } from 'react';
import { useRefresh, why } from './api.ts';
import { AccountPicks, RoleSelect } from './RoleFields.tsx';
import { s } from './strings.ts';
import css from './Users.module.css';

type Done = { onClose: () => void; onDone: (message: string) => void };

/** Chez un client (`tenant`), ou dans l'instance, sans rôle nulle part. */
export function CreateDialog({ tenant, onClose, onDone }: Done & { tenant: Membership | null }) {
  const refresh = useRefresh();
  const [login, setLogin] = useState('');
  const [password, setPassword] = useState('');
  const [role, setRole] = useState<Role>('user');
  const [accounts, setAccounts] = useState<number[]>([]);
  const [instance, setInstance] = useState(false);
  const create = useMutation({
    mutationFn: async () => {
      const name = login.trim();
      if (tenant) {
        await api('post', '/api/v1/tenants/{tenant}/users', {
          path: { tenant: tenant.id },
          body: { login: name, password, role, accounts: role === 'user' ? accounts : [] },
        });
      } else {
        await api('post', '/api/v1/users', { body: { login: name, password, instance_admin: instance } });
      }
    },
    gcTime: 0,
    onSuccess: async () => {
      await refresh();
      onDone(s.done.created(login.trim()));
    },
  });
  return (
    <FormDialog
      open
      title={s.create}
      submitLabel={s.createSubmit}
      pending={create.isPending}
      canSubmit={login.trim() !== '' && [...password].length >= 10}
      error={create.error ? why(create.error) : null}
      onSubmit={() => create.mutate()}
      onClose={onClose}
    >
      <Field label={s.login} value={login} onChange={setLogin} autoComplete="off" autoFocus isRequired />
      <Field
        label={s.passwordLabel}
        hint={s.passwordHint}
        type="password"
        value={password}
        onChange={setPassword}
        autoComplete="new-password"
        isRequired
      />
      {tenant ? (
        <>
          <RoleSelect role={role} onRole={setRole} />
          {role === 'user' && <AccountPicks tenant={tenant.id} value={accounts} onChange={setAccounts} />}
        </>
      ) : (
        <span className={css.checkLine}>
          <Check label={s.instanceRole} checked={instance} onChange={setInstance} />
          <InfoTip>{s.instanceInfo}</InfoTip>
        </span>
      )}
    </FormDialog>
  );
}

/** Le rôle chez `tenant` : celui qu'il a déjà, ou son entrée chez ce client. */
export function RoleDialog({
  user,
  tenant,
  adding,
  onClose,
  onDone,
}: Done & { user: User; tenant: Membership; adding: boolean }) {
  const refresh = useRefresh();
  const [role, setRole] = useState<Role>(user.role ?? 'user');
  const [accounts, setAccounts] = useState<number[]>(user.accounts);
  const save = useMutation({
    mutationFn: () =>
      api('put', '/api/v1/tenants/{tenant}/users/{user}/role', {
        path: { tenant: tenant.id, user: user.id },
        body: { role, accounts: role === 'user' ? accounts : [] },
      }),
    onSuccess: async () => {
      await refresh();
      onDone(s.done.saved(user.login));
    },
  });
  return (
    <FormDialog
      open
      title={adding ? s.addTitle(user.login, tenant.name) : s.roleTitle(user.login)}
      submitLabel={s.save}
      pending={save.isPending}
      error={save.error ? why(save.error) : null}
      onSubmit={() => save.mutate()}
      onClose={onClose}
    >
      <RoleSelect role={role} onRole={setRole} />
      {role === 'user' && <AccountPicks tenant={tenant.id} value={accounts} onChange={setAccounts} />}
    </FormDialog>
  );
}

export function PasswordDialog({ user, onClose, onDone }: Done & { user: User }) {
  const [password, setPassword] = useState('');
  const change = useMutation({
    mutationFn: () => api('patch', '/api/v1/users/{user}', { path: { user: user.id }, body: { password } }),
    gcTime: 0,
    onSuccess: () => onDone(s.done.password(user.login)),
  });
  return (
    <FormDialog
      open
      title={s.passwordTitle(user.login)}
      intro={s.passwordIntro}
      submitLabel={s.save}
      pending={change.isPending}
      canSubmit={[...password].length >= 10}
      error={change.error ? why(change.error) : null}
      onSubmit={() => change.mutate()}
      onClose={onClose}
    >
      <Field
        label={s.passwordLabel}
        hint={s.passwordHint}
        type="password"
        value={password}
        onChange={setPassword}
        autoComplete="new-password"
        autoFocus
        isRequired
      />
    </FormDialog>
  );
}

export type Confirmed = keyof typeof s.confirm;

export function ConfirmAction({
  kind,
  user,
  tenant,
  onClose,
  onDone,
}: Done & { kind: Confirmed; user: User; tenant: Membership | undefined }) {
  const refresh = useRefresh();
  const [typed, setTyped] = useState('');
  const act = useMutation({
    mutationFn: async () => {
      const path = { user: user.id };
      if (kind === 'remove') await api('delete', '/api/v1/users/{user}', { path });
      else if (kind === 'unrole') {
        if (!tenant) return;
        await api('delete', '/api/v1/tenants/{tenant}/users/{user}/role', {
          path: { tenant: tenant.id, user: user.id },
        });
      } else {
        const body = kind === 'disable' ? { disabled: true } : { instance_admin: kind === 'makeAdmin' };
        await api('patch', '/api/v1/users/{user}', { path, body });
      }
    },
    onSuccess: async () => {
      await refresh();
      onDone(s.done[kind](user.login));
    },
  });
  const c = s.confirm[kind](user.login, tenant?.name ?? '');
  return (
    <ConfirmDialog
      open
      title={c.title}
      body={c.body}
      confirmLabel={c.action}
      pending={act.isPending}
      canConfirm={kind !== 'remove' || typed === user.login}
      error={act.error ? why(act.error) : null}
      onCancel={onClose}
      onConfirm={() => act.mutate()}
    >
      {kind === 'remove' && (
        <Field label={s.typeLogin(user.login)} value={typed} onChange={setTyped} autoComplete="off" />
      )}
    </ConfirmDialog>
  );
}
