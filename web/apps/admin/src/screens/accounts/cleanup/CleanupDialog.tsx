// « Nettoyage de la boîte » : supprimer du serveur mail ce qui est archivé et sauvegardé. Désactivé tant qu'un
// aperçu n'a pas été montré et l'adresse du compte retapée. Une fenêtre autonome : un client, un compte.
import { api, errorMessage } from '@arcmail/api';
import {
  AreaField,
  ago,
  ConfirmDialog,
  ControlRow,
  ErrorText,
  Field,
  FormDialog,
  formatDate,
  formatNumber,
  formatSize,
  List,
  Loading,
  Panel,
  Row,
  Select,
  Status,
  TextButton,
  Toggle,
  type Tone,
} from '@arcmail/ui';
import { useMutation } from '@tanstack/react-query';
import { useState } from 'react';
import s from './Cleanup.module.css';
import {
  type CleanupPreview,
  type CleanupRules,
  type CleanupRun,
  type CleanupStatus,
  CUSTOM,
  durationLabel,
  durations,
  keptByPreview,
  listed,
  MAX_DAYS,
  reasons,
  sharedFolders,
  total,
  useCleanup,
} from './data.ts';
import { t } from './strings.ts';

type Path = { tenant: string; account: number };

const DEFAULTS: CleanupRules = { keep_days: 92, keep_flagged: true, exclude_folders: [] };

const day = (iso: string) => formatDate(iso, { day: 'numeric', month: 'short', year: 'numeric' });
const folderName = (path: readonly string[]) =>
  path.length === 1 && path[0] === 'INBOX' ? t.inbox : path.join('/');

export function CleanupDialog({
  tenant,
  account,
  name,
  onClose,
}: Path & { /** Le nom du compte, pour le titre. */ name: string; onClose: () => void }) {
  const status = useCleanup(tenant, account);
  const [step, setStep] = useState<'state' | 'rules' | 'confirm'>('state');
  const path = { tenant, account };
  const data = status.data;
  const back = async () => {
    await status.refetch();
    setStep('state');
  };

  if (step === 'rules' && data) {
    const current = data.rules ?? data.preview?.rules ?? DEFAULTS;
    return <RulesForm path={path} current={current} onClose={() => setStep('state')} onDone={back} />;
  }
  if (step === 'confirm' && data?.preview) {
    return (
      <Confirm
        path={path}
        preview={data.preview}
        address={data.confirmation}
        onClose={() => setStep('state')}
        onDone={back}
      />
    );
  }
  return (
    <Panel open title={t.title(name)} onClose={onClose}>
      {status.isPending ? (
        <Loading />
      ) : !data ? (
        <ErrorText>{errorMessage(status.error)}</ErrorText>
      ) : (
        <>
          <State path={path} status={data} onChanged={() => void status.refetch()} />
          <Row label={t.keep} info={t.info}>
            <span className={s.value}>{data.rules ? durationLabel(data.rules.keep_days) : t.notSet}</span>
            <TextButton
              // Sans sauvegarde, l'aperçu reste possible : il montre ce qu'on y gagnerait.
              isDisabled={
                data.running ||
                data.preview?.state === 'running' ||
                data.blockers.some((b) => b !== 'no_backup')
              }
              onPress={() => setStep('rules')}
            >
              {t.preview}
            </TextButton>
          </Row>
          {data.preview && (
            <Preview
              preview={data.preview}
              action={data.rules ? t.confirm : t.enable}
              blocked={data.blockers.length > 0}
              onConfirm={() => setStep('confirm')}
            />
          )}
          {data.last_run && <LastRun run={data.last_run} running={data.running} />}
        </>
      )}
    </Panel>
  );
}

function current(status: CleanupStatus): { tone: Tone; label: string } {
  if (!status.rules) return { tone: 'muted', label: t.off };
  if (status.held) return { tone: 'bad', label: t.held };
  if (status.blockers.length > 0) return { tone: 'warn', label: t.waiting };
  return status.running ? { tone: 'busy', label: t.running } : { tone: 'ok', label: t.on };
}

function State({ path, status, onChanged }: { path: Path; status: CleanupStatus; onChanged: () => void }) {
  const { tone, label } = current(status);
  const options = { onSettled: onChanged };
  const run = useMutation({
    mutationFn: () => api('post', '/api/v1/tenants/{tenant}/accounts/{account}/cleanup/runs', { path }),
    ...options,
  });
  const disable = useMutation({
    mutationFn: () => api('delete', '/api/v1/tenants/{tenant}/accounts/{account}/cleanup', { path }),
    ...options,
  });
  const failed = disable.error ?? run.error;
  const why = status.held && (t.failures[status.held.kind] ?? status.held.message);
  return (
    <>
      <Row label={t.state} hint={why}>
        <Status tone={tone} text>
          {label}
        </Status>
        {status.rules && (
          <>
            <TextButton
              isDisabled={!!status.held || status.blockers.length > 0 || status.running || run.isPending}
              onPress={() => run.mutate()}
            >
              {t.run}
            </TextButton>
            {/* Toujours possible, même en plein passage. */}
            <TextButton danger isDisabled={disable.isPending} onPress={() => disable.mutate()}>
              {t.disable}
            </TextButton>
          </>
        )}
      </Row>
      {status.blockers.map((b) => (
        <Row key={b} label={t.blockers[b] ?? b}>
          <Status tone="warn">{t.blocked}</Status>
        </Row>
      ))}
      {failed && <ErrorText>{errorMessage(failed)}</ErrorText>}
    </>
  );
}

function Figures({ count, bytes }: { count: number; bytes?: number }) {
  return (
    <>
      <span className={s.count}>{t.mails(count)}</span>
      <span className={s.size}>{bytes === undefined ? '' : formatSize(bytes)}</span>
    </>
  );
}

/** Ce qui reste sur le serveur, et pourquoi. */
function Kept({ counts }: { counts: Record<string, number> }) {
  const list = reasons(counts);
  if (list.length === 0) return null;
  return (
    <Row
      label={t.kept}
      hint={
        <span className={s.reasons}>
          {list.map(([label, n]) => (
            <span key={label}>{`${label} : ${formatNumber(n)}`}</span>
          ))}
        </span>
      }
    >
      <Figures count={total(counts)} />
    </Row>
  );
}

function Preview({
  preview,
  action,
  blocked,
  onConfirm,
}: {
  preview: CleanupPreview;
  action: string;
  blocked: boolean;
  onConfirm: () => void;
}) {
  if (preview.state !== 'ready') {
    const failure = preview.failure;
    return (
      <Row label={t.previewTitle} hint={failure && (t.failures[failure.kind] ?? failure.message)}>
        <Status tone={failure ? 'bad' : 'busy'} live>
          {failure ? t.failed : t.counting}
        </Status>
      </Row>
    );
  }
  const waiting = total(preview.waiting);
  const shared = sharedFolders(preview);
  return (
    <>
      <Row
        label={t.previewTitle}
        info={t.previewInfo}
        hint={`${durationLabel(preview.rules.keep_days)}, ${ago(preview.at)}`}
      >
        <TextButton isDisabled={blocked} onPress={onConfirm}>
          {action}
        </TextButton>
      </Row>
      <Row label={t.toRemove}>
        <Figures count={preview.count} bytes={preview.bytes} />
      </Row>
      <List label={t.folders}>
        {preview.folders
          .filter((f) => f.count > 0)
          .map((f) => (
            <li key={f.path.join('\u0000')}>
              <Row
                label={folderName(f.path)}
                hint={f.oldest && f.newest && t.between(day(f.oldest), day(f.newest))}
              >
                <Figures count={f.count} bytes={f.bytes} />
              </Row>
            </li>
          ))}
      </List>
      {/* La liste des dossiers n'a pas de trait sous sa dernière ligne : il est au-dessus de la suite. */}
      <div className={s.after}>
        {preview.skipped.length > 0 && (
          <Row label={t.skipped} hint={preview.skipped.map(folderName).join(', ')} />
        )}
        {waiting > 0 && (
          <Row label={t.later} info={t.laterInfo}>
            <Figures count={waiting} />
          </Row>
        )}
        {shared.length > 0 && (
          <Row label={t.shared} info={t.sharedInfo} hint={shared.map(folderName).join(', ')} />
        )}
        <Kept counts={keptByPreview(preview)} />
      </div>
    </>
  );
}

function LastRun({ run, running }: { run: CleanupRun; running: boolean }) {
  const failure = running ? null : run.failure;
  const stopped = failure?.kind === 'stopped';
  const tone: Tone = running ? 'busy' : stopped ? 'muted' : failure ? 'bad' : 'ok';
  return (
    <>
      <Row
        label={t.lastRun}
        hint={[
          ago(run.finished_at ?? run.started_at),
          failure && (t.failures[failure.kind] ?? failure.message),
        ]
          .filter(Boolean)
          .join(', ')}
      >
        <Status tone={tone} text>
          {running ? t.running : stopped ? t.stopped : failure ? t.failed : t.done}
        </Status>
      </Row>
      <Row label={t.removed}>
        <Figures count={run.removed} bytes={run.removed_bytes} />
      </Row>
      {run.remaining > 0 && (
        <Row label={t.remaining}>
          <Figures count={run.remaining} />
        </Row>
      )}
      <Kept counts={run.kept} />
    </>
  );
}

function RulesForm({
  path,
  current,
  onClose,
  onDone,
}: {
  path: Path;
  current: CleanupRules;
  onClose: () => void;
  onDone: () => Promise<void>;
}) {
  const known = listed(current.keep_days);
  const [choice, setChoice] = useState(known?.value ?? CUSTOM);
  const [days, setDays] = useState(known ? '' : String(current.keep_days));
  const [flagged, setFlagged] = useState(current.keep_flagged ?? true);
  const [excluded, setExcluded] = useState((current.exclude_folders ?? []).join('\n'));
  // « 0 jour » se choisit en toutes lettres : « Ne rien garder ».
  const valid =
    choice !== CUSTOM || (/^\d+$/.test(days.trim()) && Number(days) >= 1 && Number(days) <= MAX_DAYS);
  const start = useMutation({
    mutationFn: () =>
      api('post', '/api/v1/tenants/{tenant}/accounts/{account}/cleanup/preview', {
        path,
        body: {
          keep_days: choice === CUSTOM ? Number(days) : choice,
          keep_flagged: flagged,
          exclude_folders: excluded
            .split('\n')
            .map((line) => line.trim())
            .filter(Boolean),
        },
      }),
    onSuccess: onDone,
  });
  return (
    <FormDialog
      open
      title={t.previewTitle}
      intro={t.previewInfo}
      submitLabel={t.count}
      pending={start.isPending}
      canSubmit={valid}
      error={start.isError ? errorMessage(start.error) : null}
      onSubmit={() => start.mutate()}
      onClose={onClose}
    >
      <div>
        <ControlRow label={t.keep} info={t.keepInfo}>
          {(aria) => <Select {...aria} value={choice} options={durations} onChange={setChoice} />}
        </ControlRow>
        <ControlRow label={t.flagged}>
          {(aria) => <Toggle {...aria} checked={flagged} onChange={setFlagged} />}
        </ControlRow>
      </div>
      {choice === CUSTOM && (
        <Field
          label={t.customDays}
          inputMode="numeric"
          value={days}
          onChange={setDays}
          error={valid || days === '' ? null : t.badDays(MAX_DAYS)}
          autoFocus
        />
      )}
      <AreaField label={t.excluded} info={t.excludedInfo} value={excluded} onChange={setExcluded} rows={3} />
    </FormDialog>
  );
}

function Confirm({
  path,
  preview,
  address,
  onClose,
  onDone,
}: {
  path: Path;
  preview: CleanupPreview;
  address: string;
  onClose: () => void;
  onDone: () => Promise<void>;
}) {
  const [typed, setTyped] = useState('');
  const enable = useMutation({
    mutationFn: () =>
      api('put', '/api/v1/tenants/{tenant}/accounts/{account}/cleanup', {
        path,
        body: { preview: preview.id, address: typed },
      }),
    onSuccess: onDone,
  });
  return (
    <ConfirmDialog
      open
      title={t.confirmTitle}
      body={t.confirmBody(preview.count, formatSize(preview.bytes))}
      confirmLabel={t.confirmSubmit}
      pending={enable.isPending}
      canConfirm={typed.trim().toLowerCase() === address.trim().toLowerCase()}
      error={enable.isError ? errorMessage(enable.error) : null}
      onConfirm={() => enable.mutate()}
      onCancel={onClose}
    >
      <Field label={t.retype(address)} value={typed} onChange={setTyped} autoComplete="off" />
    </ConfirmDialog>
  );
}
