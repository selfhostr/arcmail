// La page de connexion des deux applications.
import { useRef, useState } from 'react';
import { t } from '../strings.ts';
import { AuthForm, AuthLine, AuthPage, AuthSubmit, authStyles, FormAlert } from './AuthLayout.tsx';

export function LoginScreen({
  notice,
  onSubmit,
}: {
  notice?: 'expired' | 'signedOut' | 'passwordChanged' | 'stepExpired' | undefined;
  /** Rejette avec une `Error` dont le message, court et en français, s'affiche sous le bouton. */
  onSubmit: (login: string, password: string) => Promise<unknown>;
}) {
  const [login, setLogin] = useState('');
  const [password, setPassword] = useState('');
  const [error, setError] = useState<string | null>(null);
  const [invalid, setInvalid] = useState(false);
  const [busy, setBusy] = useState(false);
  const passwordRef = useRef<HTMLInputElement>(null);

  const submit = async () => {
    if (login.trim() === '' || password === '') {
      setInvalid(true);
      setError(t.login.required);
      return;
    }
    setError(null);
    setInvalid(false);
    setBusy(true);
    try {
      await onSubmit(login.trim(), password);
    } catch (e) {
      setError(e instanceof Error ? e.message : t.offline);
      setInvalid(true);
      setPassword('');
      passwordRef.current?.focus();
    } finally {
      setBusy(false);
    }
  };

  return (
    <AuthPage title={t.login.title} signIn>
      <AuthForm onSubmit={() => void submit()}>
        <AuthLine
          label={t.login.login}
          name="username"
          value={login}
          onChange={(e) => setLogin(e.target.value)}
          autoComplete="username"
          autoCapitalize="none"
          spellCheck={false}
          autoFocus
          invalid={invalid}
        />
        <AuthLine
          ref={passwordRef}
          label={t.login.password}
          name="password"
          type="password"
          value={password}
          onChange={(e) => setPassword(e.target.value)}
          autoComplete="current-password"
          invalid={invalid}
        />
        <AuthSubmit busy={busy}>{t.login.submit}</AuthSubmit>
        <div className={authStyles.under}>
          <FormAlert message={error} />
          {notice && !error ? (
            <p role="status" className={authStyles.note}>
              {t.login[notice]}
            </p>
          ) : null}
        </div>
      </AuthForm>
    </AuthPage>
  );
}
