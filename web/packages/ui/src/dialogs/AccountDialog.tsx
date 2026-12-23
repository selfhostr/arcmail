// Les réglages personnels : le thème, et le mot de passe qui se change dans sa propre fenêtre, comme dans Plimail.
import { type ReactNode, useState } from 'react';
import { Segmented } from '../kit/Controls.tsx';
import { Field, FormDialog, kit, Row, TextButton } from '../kit/Kit.tsx';
import { t } from '../strings.ts';
import { type Theme, useTheme } from '../theme.ts';
import { Window } from './Window.tsx';

const themes: readonly Theme[] = ['dark', 'light', 'system'];

export function AccountDialog({
  open,
  onClose,
  onChangePassword,
  security,
}: {
  /** D'autres lignes sous le mot de passe. */
  security?: ReactNode;
  open: boolean;
  onClose: () => void;
  /** Rejette avec une `Error` au message court. Réussi, l'appelant ramène à la connexion. */
  onChangePassword: (current: string, next: string) => Promise<unknown>;
}) {
  const [theme, setTheme] = useTheme();
  const [changing, setChanging] = useState(false);
  return (
    <Window open={open} title={t.settings} onClose={onClose}>
      <div className={kit.card}>
        <Row label={t.theme}>
          <Segmented<Theme>
            legend={t.theme}
            value={theme}
            options={themes.map((value) => ({ value, label: t[value] }))}
            onChange={setTheme}
          />
        </Row>
        <Row label={t.password}>
          <TextButton onPress={() => setChanging(true)}>{t.changePassword}</TextButton>
        </Row>
        {security}
      </div>
      {changing && (
        <PasswordDialog
          onChangePassword={onChangePassword}
          onClose={() => setChanging(false)}
          onDone={() => setChanging(false)}
        />
      )}
    </Window>
  );
}

function PasswordDialog({
  onChangePassword,
  onClose,
  onDone,
}: {
  onChangePassword: (current: string, next: string) => Promise<unknown>;
  onClose: () => void;
  onDone: () => void;
}) {
  const [current, setCurrent] = useState('');
  const [next, setNext] = useState('');
  const [again, setAgain] = useState('');
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const submit = async () => {
    if (next.length < 12) return setError(t.passwordShort);
    if (next !== again) return setError(t.passwordMismatch);
    setError(null);
    setBusy(true);
    try {
      await onChangePassword(current, next);
      onDone();
    } catch (e) {
      setError(e instanceof Error ? e.message : t.offline);
      setBusy(false);
    }
  };
  return (
    <FormDialog
      open
      title={t.password}
      submitLabel={t.changePassword}
      pending={busy}
      canSubmit={current !== '' && next !== '' && again !== ''}
      error={error}
      onSubmit={() => void submit()}
      onClose={onClose}
    >
      <Field
        label={t.currentPassword}
        type="password"
        autoComplete="current-password"
        value={current}
        onChange={setCurrent}
        autoFocus
      />
      <Field
        label={t.newPassword}
        type="password"
        autoComplete="new-password"
        value={next}
        onChange={setNext}
      />
      <Field
        label={t.confirmPassword}
        type="password"
        autoComplete="new-password"
        value={again}
        onChange={setAgain}
      />
    </FormDialog>
  );
}
