// La ligne « Double authentification » des réglages personnels, et ses fenêtres.
import {
  activateSecondFactor,
  disableSecondFactor,
  type Enrollment,
  enrollSecondFactor,
  errorMessage,
  renewRecoveryCodes,
  secondFactorQuery,
} from '@arcmail/api';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { type ReactNode, useRef, useState } from 'react';
import { Dialog, Heading, Modal, ModalOverlay } from 'react-aria-components';
import { isFullCode, trimCode } from '../auth/code.ts';
import { RecoveryCodes, TotpKey } from '../auth/TwoFactor.tsx';
import { cx } from '../Button.tsx';
import { Field, kit, PrimaryButton, Row, RowMenu, Status, TextButton } from '../kit/Kit.tsx';
import { t } from '../strings.ts';

const w = t.twoFactor;

type Step =
  | { kind: 'password' | 'disable' | 'renew' }
  | { kind: 'scan'; enrollment: Enrollment }
  | { kind: 'codes'; codes: string[] };

export function TwoFactorRow() {
  const status = useQuery(secondFactorQuery);
  const client = useQueryClient();
  const [step, setStep] = useState<Step | null>(null);
  const control = useRef<HTMLSpanElement>(null);
  if (!status.data) return null;
  const { enabled, recovery_codes_left: left } = status.data;
  const refresh = () => client.invalidateQueries({ queryKey: secondFactorQuery.queryKey });
  // Le bouton qui a ouvert la fenêtre a pu être remplacé : sans cela le focus tombe sur la page, et Échap ne
  // ferme plus les réglages. Deux images plus tard, pour passer après la restitution de react-aria.
  const close = () => {
    setStep(null);
    requestAnimationFrame(() =>
      requestAnimationFrame(() => control.current?.querySelector('button')?.focus()),
    );
  };
  const codes = (list: string[]) => {
    setStep({ kind: 'codes', codes: list });
    void refresh();
  };
  return (
    <Row label={w.title} {...(enabled ? { hint: w.left(left) } : {})}>
      <Status tone={enabled ? 'ok' : 'muted'}>{enabled ? w.on : w.off}</Status>
      <span ref={control}>
        {enabled ? (
          <RowMenu
            label={w.actions}
            actions={[
              { id: 'renew', label: w.renew, onAction: () => setStep({ kind: 'renew' }) },
              { id: 'disable', label: w.disable, danger: true, onAction: () => setStep({ kind: 'disable' }) },
            ]}
          />
        ) : (
          <TextButton onPress={() => setStep({ kind: 'password' })}>{w.activate}</TextButton>
        )}
      </span>
      {step && (
        <Flow
          step={step}
          onStep={setStep}
          onCodes={codes}
          onClose={close}
          onDisabled={() => {
            close();
            // Obligatoire, les sessions sont fermées : la relecture ramène à la connexion.
            void client.invalidateQueries();
          }}
        />
      )}
    </Row>
  );
}

/**
 * Une seule fenêtre pour tout le parcours, dont le contenu change : des fenêtres qui se remplacent laissaient la
 * page inerte, plus aucun clic n'y passait.
 */
function Flow({
  step,
  onStep,
  onCodes,
  onClose,
  onDisabled,
}: {
  step: Step;
  onStep: (next: Step) => void;
  onCodes: (codes: string[]) => void;
  onClose: () => void;
  onDisabled: () => void;
}) {
  const [busy, setBusy] = useState(false);
  // Les codes ne se retrouvent pas : ni Échap ni un clic à côté ne les ferment.
  const kept = step.kind === 'codes';
  const title = step.kind === 'codes' ? w.codesTitle : step.kind === 'disable' ? w.disable : w.title;
  const form = { onClose, onBusy: setBusy };
  return (
    <ModalOverlay
      className={kit.overlay}
      isOpen
      isDismissable={!kept && !busy}
      isKeyboardDismissDisabled={kept || busy}
      onOpenChange={(isOpen) => {
        if (!isOpen) onClose();
      }}
    >
      <Modal className={cx(kit.modal, kit.modalWide)}>
        <Dialog role={kept ? 'alertdialog' : 'dialog'} className={kit.dialog}>
          <Heading slot="title" className={kit.dialogTitle}>
            {step.kind === 'renew' ? w.renew : title}
          </Heading>
          {step.kind === 'password' && (
            <Ask
              key="password"
              {...form}
              submitLabel={w.next}
              password
              onSubmit={async (password) =>
                onStep({ kind: 'scan', enrollment: await enrollSecondFactor(password) })
              }
            />
          )}
          {step.kind === 'scan' && (
            <Ask
              key="scan"
              {...form}
              intro={w.scan}
              submitLabel={w.activate}
              code
              onSubmit={async (_, code) => onCodes(await activateSecondFactor(code))}
            >
              <TotpKey enrollment={step.enrollment} />
            </Ask>
          )}
          {step.kind === 'renew' && (
            <Ask
              key="renew"
              {...form}
              submitLabel={w.renewSubmit}
              password
              code
              onSubmit={async (password, code) => onCodes(await renewRecoveryCodes(password, code))}
            />
          )}
          {step.kind === 'disable' && (
            <Ask
              key="disable"
              {...form}
              submitLabel={w.disable}
              password
              code
              onSubmit={async (password, code) => {
                await disableSecondFactor(password, code);
                onDisabled();
              }}
            />
          )}
          {step.kind === 'codes' && (
            <>
              <p className={kit.dialogText}>{w.codesBody}</p>
              <RecoveryCodes codes={step.codes} />
              <div className={kit.formActions}>
                <PrimaryButton onPress={onClose} autoFocus>
                  {w.done}
                </PrimaryButton>
              </div>
            </>
          )}
        </Dialog>
      </Modal>
    </ModalOverlay>
  );
}

/** Le mot de passe, le code, ou les deux ; envoi aux six chiffres quand rien d'autre ne manque. */
function Ask({
  intro,
  submitLabel,
  password: asksPassword = false,
  code: asksCode = false,
  onSubmit,
  onClose,
  onBusy,
  children,
}: {
  intro?: string;
  submitLabel: string;
  password?: boolean;
  code?: boolean;
  onSubmit: (password: string, code: string) => Promise<unknown>;
  onClose: () => void;
  onBusy: (busy: boolean) => void;
  children?: ReactNode;
}) {
  const [password, setPassword] = useState('');
  const [code, setCode] = useState('');
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const sending = useRef(false);
  const ready = (value: string) => (!asksPassword || password !== '') && (!asksCode || value.trim() !== '');
  const mark = (value: boolean) => {
    sending.current = value;
    setBusy(value);
    onBusy(value);
  };
  const submit = async (value: string) => {
    if (sending.current || !ready(value)) return;
    mark(true);
    setError(null);
    try {
      await onSubmit(password, trimCode(value));
    } catch (e) {
      setError(errorMessage(e));
      setCode('');
    } finally {
      mark(false);
    }
  };
  return (
    <form
      className={kit.form}
      noValidate
      onSubmit={(e) => {
        e.preventDefault();
        void submit(code);
      }}
    >
      {intro && <p className={kit.dialogText}>{intro}</p>}
      {children}
      {asksPassword && (
        <Field
          label={t.currentPassword}
          type="password"
          autoComplete="current-password"
          value={password}
          onChange={setPassword}
          autoFocus
        />
      )}
      {asksCode && (
        <Field
          label={w.code}
          autoComplete="one-time-code"
          inputMode="numeric"
          value={code}
          onChange={(value) => {
            setCode(value);
            if (isFullCode(value)) void submit(value);
          }}
          autoFocus={!asksPassword}
        />
      )}
      {error && (
        <p role="alert" className={kit.error}>
          {error}
        </p>
      )}
      <div className={kit.formActions}>
        <span className={kit.spacer} />
        <TextButton onPress={onClose} isDisabled={busy}>
          {w.cancel}
        </TextButton>
        <PrimaryButton type="submit" isDisabled={busy || !ready(code)}>
          {busy ? w.pending : submitLabel}
        </PrimaryButton>
      </div>
    </form>
  );
}
