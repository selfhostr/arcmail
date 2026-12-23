// Après le bon mot de passe : le code, ou l'activation quand l'instance l'impose. Aucune session tant que ce
// n'est pas fini.
import type { Enrollment } from '@arcmail/api';
import { useQuery } from '@tanstack/react-query';
import { useId, useRef, useState } from 'react';
import { Button } from '../Button.tsx';
import { t } from '../strings.ts';
import {
  AuthForm,
  AuthLine,
  AuthPage,
  AuthSubmit,
  authStyles,
  FormAlert,
  QuietButton,
} from './AuthLayout.tsx';
import { isFullCode, trimCode } from './code.ts';
import { RecoveryCodes, TotpKey } from './TwoFactor.tsx';

const w = t.twoFactor;

/** Un champ et son bouton ; l'envoi part tout seul aux six chiffres. */
function CodeForm({
  recovery = false,
  submitLabel,
  onSubmit,
}: {
  recovery?: boolean;
  submitLabel: string;
  onSubmit: (code: string) => Promise<unknown>;
}) {
  const [code, setCode] = useState('');
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const field = useRef<HTMLInputElement>(null);
  // La saisie automatique et Entrée peuvent arriver ensemble : un code ne sert qu'une fois.
  const sending = useRef(false);
  const submit = async (value: string) => {
    const given = recovery ? value.trim() : trimCode(value);
    if (given === '' || sending.current) return;
    sending.current = true;
    setBusy(true);
    setError(null);
    try {
      await onSubmit(given);
    } catch (e) {
      setError(e instanceof Error ? e.message : t.offline);
      setCode('');
      field.current?.focus();
    } finally {
      sending.current = false;
      setBusy(false);
    }
  };
  return (
    <AuthForm onSubmit={() => void submit(code)}>
      <AuthLine
        ref={field}
        label={recovery ? w.recoveryCode : w.code}
        placeholder={recovery ? w.recoveryCode : w.sixDigits}
        name="code"
        value={code}
        onChange={(e) => {
          setCode(e.target.value);
          if (!recovery && isFullCode(e.target.value)) void submit(e.target.value);
        }}
        autoComplete={recovery ? 'off' : 'one-time-code'}
        inputMode={recovery ? 'text' : 'numeric'}
        autoCapitalize="characters"
        spellCheck={false}
        autoFocus
        invalid={!!error}
      />
      <AuthSubmit busy={busy}>{submitLabel}</AuthSubmit>
      <div className={authStyles.under}>
        <FormAlert message={error} />
      </div>
    </AuthForm>
  );
}

export function CodeScreen({
  onSubmit,
  onBack,
}: {
  onSubmit: (code: string) => Promise<unknown>;
  onBack: () => void;
}) {
  const [recovery, setRecovery] = useState(false);
  return (
    <AuthPage title={w.title} signIn>
      <CodeForm key={String(recovery)} recovery={recovery} submitLabel={w.verify} onSubmit={onSubmit} />
      <div className={authStyles.links}>
        <QuietButton onClick={() => setRecovery((r) => !r)}>
          {recovery ? w.useApp : w.useRecovery}
        </QuietButton>
        <QuietButton onClick={onBack}>{w.back}</QuietButton>
      </div>
    </AuthPage>
  );
}

export function EnrollScreen({
  load,
  onSubmit,
  onDone,
  onBack,
}: {
  load: () => Promise<Enrollment>;
  /** Rend les codes de secours ; la session est ouverte. */
  onSubmit: (code: string) => Promise<string[]>;
  onDone: () => void;
  onBack: () => void;
}) {
  const [codes, setCodes] = useState<string[] | null>(null);
  // Une seule clé par passage : un second appel en ferait une autre que celle affichée.
  const id = useId();
  const key = useQuery({
    queryKey: ['second-factor-setup', id],
    queryFn: load,
    // L'état est consommé une fois les codes rendus : le cache vidé à l'entrée ne doit pas redemander la clé.
    enabled: codes === null,
    staleTime: Number.POSITIVE_INFINITY,
    gcTime: 0,
    retry: false,
  });
  if (codes) {
    return (
      <AuthPage title={w.codesTitle} hint={w.codesBody}>
        <RecoveryCodes codes={codes} />
        <Button variant="primary" className={authStyles.submit} onPress={onDone}>
          {w.next}
        </Button>
      </AuthPage>
    );
  }
  return (
    <AuthPage title={w.title} hint={`${w.required} ${w.scan}`}>
      {key.data && (
        <>
          <TotpKey enrollment={key.data} />
          <CodeForm submitLabel={w.activate} onSubmit={async (code) => setCodes(await onSubmit(code))} />
        </>
      )}
      <FormAlert message={key.error ? key.error.message : null} />
      <div className={authStyles.links}>
        <QuietButton onClick={onBack}>{w.back}</QuietButton>
      </div>
    </AuthPage>
  );
}
