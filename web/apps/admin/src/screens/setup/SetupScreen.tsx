// La première installation, sur le cadre de la page de connexion : jeton, administrateur, premier client.
import { ApiError, api, errorMessage, login } from '@arcmail/api';
import { AuthField, AuthForm, AuthPage, authStyles, Button, CopyBox, FormAlert, Notice } from '@arcmail/ui';
import { useTitle } from '@arcmail/ui/app';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { Navigate, useRouter } from '@tanstack/react-router';
import { useState } from 'react';
import { KEY_REMINDER, setupQuery } from './api.ts';
import css from './Setup.module.css';
import { s } from './strings.ts';

export function SetupScreen() {
  useTitle(s.title, s.brand);
  const router = useRouter();
  const queryClient = useQueryClient();
  const needed = useQuery(setupQuery).data?.needed;
  const [token, setToken] = useState('');
  const [name, setName] = useState('');
  const [password, setPassword] = useState('');
  const [again, setAgain] = useState('');
  const [tenant, setTenant] = useState('');
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  // Le jeton ne sert qu'une fois : après un échec plus loin, on ne recommence pas cette étape.
  const [adminDone, setAdminDone] = useState(false);
  const [tenantId, setTenantId] = useState<string | null>(null);

  if (needed === false && !adminDone) return <Navigate to={'/login' as never} replace />;

  const check = () => {
    if (!adminDone) {
      if (!token.trim() || !name.trim() || !password) return s.required;
      if ([...password].length < 10) return s.short;
      if (password !== again) return s.differ;
    }
    return tenant.trim() ? null : s.required;
  };

  const submit = async () => {
    const problem = check();
    if (problem) return setError(problem);
    setError(null);
    setBusy(true);
    let created = adminDone;
    try {
      if (!created) {
        await api('post', '/api/v1/setup', { body: { token: token.trim(), login: name.trim(), password } });
        created = true;
        setAdminDone(true);
        localStorage.setItem(KEY_REMINDER, '1');
      }
      await login(name.trim(), password);
      let id = tenantId;
      if (!id) {
        id = (await api('post', '/api/v1/tenants', { body: { name: tenant.trim() } }))?.id ?? null;
        setTenantId(id);
      }
      // Sans rôle chez le client, l'administrateur de l'instance ne peut pas y ajouter de compte.
      const me = await api('get', '/api/v1/auth/me');
      if (id && me.id) {
        await api('put', '/api/v1/tenants/{tenant}/users/{user}/role', {
          path: { tenant: id, user: me.id },
          body: { role: 'admin' },
        });
      }
      queryClient.clear();
      router.history.push('/');
    } catch (e) {
      const refused = !created && e instanceof ApiError && e.status === 401;
      setError(refused ? s.badToken : errorMessage(e));
      setBusy(false);
    }
  };

  return (
    <AuthPage title={s.title} hint={adminDone ? undefined : s.where}>
      {adminDone ? (
        <Notice>{s.adminDone}</Notice>
      ) : (
        <div className={css.command}>
          <CopyBox text={s.whereCommand} label={s.whereLabel} />
        </div>
      )}
      <AuthForm onSubmit={() => void submit()}>
        {!adminDone && (
          <>
            <AuthField
              label={s.token}
              value={token}
              onChange={(e) => setToken(e.target.value)}
              autoComplete="off"
              spellCheck={false}
              autoFocus
            />
            <AuthField
              label={s.login}
              name="username"
              value={name}
              onChange={(e) => setName(e.target.value)}
              autoComplete="username"
              autoCapitalize="none"
              spellCheck={false}
            />
            <AuthField
              label={s.password}
              hint={s.passwordHint}
              type="password"
              value={password}
              onChange={(e) => setPassword(e.target.value)}
              autoComplete="new-password"
            />
            <AuthField
              label={s.again}
              type="password"
              value={again}
              onChange={(e) => setAgain(e.target.value)}
              autoComplete="new-password"
            />
          </>
        )}
        <AuthField
          label={s.tenant}
          hint={s.tenantHint}
          value={tenant}
          onChange={(e) => setTenant(e.target.value)}
          autoComplete="organization"
        />
        <FormAlert message={error} />
        <Button type="submit" variant="primary" className={authStyles.submit} isDisabled={busy}>
          {busy ? s.pending : s.submit}
        </Button>
      </AuthForm>
    </AuthPage>
  );
}
