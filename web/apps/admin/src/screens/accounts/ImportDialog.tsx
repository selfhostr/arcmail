// L'import : bouton ou glisser-déposer, un envoi par fichier, puis le rapport.
import { ApiError, type Archive, api, errorMessage, type Schemas } from '@arcmail/api';
import { Check, cx, ErrorText, formatNumber, formatSize, kit, PrimaryButton, TextButton } from '@arcmail/ui';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { useEffect, useRef, useState } from 'react';
import { Dialog, DropZone, FileTrigger, Heading, Modal, ModalOverlay, Text } from 'react-aria-components';
import s from './Accounts.module.css';
import { importOnly, keys } from './data.ts';
import { t } from './strings.ts';
import { formatOf, type ImportResult, upload } from './transfer.ts';

type Step =
  // `years` : le client supprime les mails de cet âge, et le serveur demande qu'on insiste.
  | { step: 'choose'; error?: string; years?: number }
  | { step: 'sending'; name: string; percent: number; since: number }
  | { step: 'report'; report: ImportResult; error?: string; cancelled?: boolean; errors?: number };

type Progress = Schemas['ImportProgress'];

/** La tâche d'import la plus récente de cette archive, ouverte après `since`. */
async function importJob(tenant: string, archive: number, since: number, signal?: AbortSignal) {
  const jobs = await api('get', '/api/v1/tenants/{tenant}/jobs', {
    path: { tenant },
    query: { limit: 20 },
    signal,
  });
  return jobs.find((j) => j.kind === 'import' && j.archive === archive && j.id > since) ?? null;
}

const lastJob = async (tenant: string) =>
  (await api('get', '/api/v1/tenants/{tenant}/jobs', { path: { tenant }, query: { limit: 1 } }))[0]?.id ?? 0;

/** Après une annulation, le serveur finit d'archiver son lot : on attend son bilan. */
async function cancelledJob(tenant: string, archive: number, since: number) {
  for (let tries = 0; tries < 40; tries += 1) {
    const job = await importJob(tenant, archive, since).catch(() => null);
    if (job && job.state !== 'running') return job.progress ?? null;
    // Coupé pendant l'envoi : rien n'a été lu, aucune tâche ne viendra.
    if (!job && tries === 4) return null;
    await new Promise((done) => setTimeout(done, 250));
  }
  return null;
}

const empty: ImportResult = {
  found: 0,
  stored: 0,
  already_present: 0,
  deduplicated: 0,
  escaped_lines_kept: 0,
  cancelled: false,
  failures: [],
  ignored: [],
  warnings: [],
  expired: 0,
};

function add(a: ImportResult, b: ImportResult): ImportResult {
  return {
    found: a.found + b.found,
    stored: a.stored + b.stored,
    already_present: a.already_present + b.already_present,
    deduplicated: a.deduplicated + b.deduplicated,
    escaped_lines_kept: a.escaped_lines_kept + b.escaped_lines_kept,
    cancelled: a.cancelled || b.cancelled,
    failures: [...a.failures, ...b.failures],
    ignored: [...a.ignored, ...b.ignored],
    warnings: [...a.warnings, ...b.warnings],
    expired: (a.expired ?? 0) + (b.expired ?? 0),
  };
}

export function ImportDialog({
  tenant,
  archive,
  onClose,
}: {
  tenant: string;
  archive: Archive;
  onClose: () => void;
}) {
  const client = useQueryClient();
  const [state, setState] = useState<Step>({ step: 'choose' });
  const [files, setFiles] = useState<File[]>([]);
  const [anyway, setAnyway] = useState(false);
  const abort = useRef<(() => void) | null>(null);
  // Quitter l'écran coupe l'envoi : rien ne continue sans qu'on le voie.
  useEffect(() => () => abort.current?.(), []);

  // L'envoi fini, le serveur lit : ses nombres se suivent dans la tâche, qui n'existe qu'à ce moment-là.
  const sending = state.step === 'sending';
  const since = state.step === 'sending' ? state.since : 0;
  const live = useQuery({
    queryKey: ['tenant', tenant, 'importing', archive.id, since],
    queryFn: ({ signal }) => importJob(tenant, archive.id, since, signal),
    enabled: sending,
    refetchInterval: 1000,
    gcTime: 0,
  });

  const pick = (picked: File[]) => {
    const bad = picked.find((f) => !formatOf(f.name));
    if (bad) setState({ step: 'choose', error: t.import.unknown(bad.name) });
    else {
      setState((now) =>
        now.step === 'choose' && now.years !== undefined
          ? { step: 'choose', years: now.years }
          : { step: 'choose' },
      );
      setFiles(picked);
    }
  };

  const start = async () => {
    let report = empty;
    let errors = 0;
    let stopped = false;
    for (const file of files) {
      if (stopped) break;
      const since = await lastJob(tenant).catch(() => 0);
      const show = (percent: number) => setState({ step: 'sending', name: file.name, percent, since });
      show(0);
      const job = upload(tenant, archive.id, file, formatOf(file.name) ?? 'mbox', show, anyway);
      abort.current = () => {
        stopped = true;
        job.abort();
      };
      try {
        report = add(report, await job.done);
      } catch (e) {
        // Refusé avant d'être lu : rien n'est entré, on repose la question.
        if (!stopped && e instanceof ApiError && e.code === 'expiry_active') {
          abort.current = null;
          return setState({ step: 'choose', years: Number(e.details.years) || 0 });
        }
        if (!stopped) {
          setState({ step: 'report', report, error: `${file.name} : ${errorMessage(e)}` });
          report = empty;
          break;
        }
        const done = await cancelledJob(tenant, archive.id, since);
        if (done) {
          report = add(report, {
            ...empty,
            found: done.found,
            stored: done.stored,
            already_present: done.already_present,
            deduplicated: done.deduplicated,
          });
          errors += done.failures;
        }
      }
    }
    abort.current = null;
    void client.invalidateQueries({ queryKey: keys.tenant(tenant) });
    setState((now) =>
      now.step === 'report'
        ? now
        : { step: 'report', report, errors, cancelled: stopped || report.cancelled },
    );
  };

  return (
    <ModalOverlay
      className={kit.overlay}
      isOpen
      isDismissable={!sending}
      isKeyboardDismissDisabled={sending}
      onOpenChange={(open) => !open && onClose()}
    >
      <Modal className={cx(kit.modal, kit.modalWide)}>
        <Dialog className={kit.dialog}>
          <Heading slot="title" className={kit.dialogTitle}>
            {t.import.title(archive.name)}
          </Heading>
          {state.step === 'choose' && (
            <>
              {!importOnly(archive) && <p className={kit.message}>{t.import.mixed}</p>}
              <DropZone
                className={s.drop}
                onDrop={async (e) =>
                  pick(await Promise.all(e.items.flatMap((i) => (i.kind === 'file' ? [i.getFile()] : []))))
                }
              >
                <Text slot="label">{files.length ? files.map((f) => f.name).join(', ') : t.import.drop}</Text>
                <FileTrigger allowsMultiple onSelect={(list) => list && pick([...list])}>
                  <TextButton>{t.import.choose}</TextButton>
                </FileTrigger>
              </DropZone>
              {state.error && <ErrorText>{state.error}</ErrorText>}
              {state.years !== undefined && (
                <>
                  <ErrorText>{t.import.expiry(state.years)}</ErrorText>
                  <Check label={t.import.anyway} checked={anyway} onChange={setAnyway} />
                </>
              )}
            </>
          )}
          {state.step === 'sending' && (
            <div className={s.sending}>
              <p role="status" className={kit.message}>
                {state.percent < 100
                  ? t.import.sending(state.name, state.percent)
                  : t.import.reading(state.name)}
              </p>
              <div
                role="progressbar"
                aria-label={t.import.progress}
                aria-valuemin={0}
                aria-valuemax={100}
                aria-valuenow={state.percent < 100 ? state.percent : undefined}
                className={cx(s.bar, state.percent >= 100 && s.indeterminate)}
              >
                <div style={{ width: `${state.percent}%` }} />
              </div>
              {live.data?.progress && <Live progress={live.data.progress} />}
            </div>
          )}
          {state.step === 'report' && <Report state={state} />}
          <div className={kit.formActions}>
            {sending ? (
              <TextButton onPress={() => abort.current?.()}>{t.import.cancel}</TextButton>
            ) : (
              <>
                <TextButton onPress={onClose}>{t.import.close}</TextButton>
                {state.step === 'choose' && (
                  <PrimaryButton
                    isDisabled={files.length === 0 || (state.years !== undefined && !anyway)}
                    onPress={() => void start()}
                  >
                    {t.import.submit}
                  </PrimaryButton>
                )}
              </>
            )}
          </div>
        </Dialog>
      </Modal>
    </ModalOverlay>
  );
}

function Counts({ counts }: { counts: readonly (readonly [string, string])[] }) {
  return (
    <dl className={s.counts}>
      {counts.map(([label, value]) => (
        <div key={label}>
          <dt>{label}</dt>
          <dd>{value}</dd>
        </div>
      ))}
    </dl>
  );
}

function Live({ progress: p }: { progress: Progress }) {
  return (
    <Counts
      counts={[
        [t.import.read, formatSize(p.bytes)],
        [t.import.stored, formatNumber(p.stored)],
        [t.import.duplicates, formatNumber(p.deduplicated + p.already_present)],
        [t.import.errors, formatNumber(p.failures)],
      ]}
    />
  );
}

function Report({ state }: { state: Extract<Step, { step: 'report' }> }) {
  const r = state.report;
  if (state.error) return <ErrorText>{state.error}</ErrorText>;
  if (state.cancelled && r.found === 0) return <p className={kit.message}>{t.import.cancelled}</p>;
  const counts = [
    [t.import.found, formatNumber(r.found)],
    [t.import.stored, formatNumber(r.stored)],
    [t.import.present, formatNumber(r.already_present)],
    [t.import.duplicates, formatNumber(r.deduplicated)],
    ...(r.expired ? [[t.import.expired, formatNumber(r.expired)] as const] : []),
    // D'un envoi annulé, seul le nombre est connu : le détail est dans les échecs de l'archive.
    ...(state.errors ? [[t.import.errors, formatNumber(state.errors)] as const] : []),
  ] as const;
  const lists = [
    [t.import.failures(r.failures.length), r.failures],
    [t.import.warnings(r.warnings.length), r.warnings],
    [t.import.ignored(r.ignored.length), r.ignored],
  ] as const;
  return (
    <section aria-label={t.import.report} className={s.report}>
      {state.cancelled && <p className={kit.message}>{t.import.cancelled}</p>}
      <Counts counts={counts} />
      {lists.map(
        ([label, list]) =>
          list.length > 0 && (
            <details key={label} open={list === r.failures}>
              <summary>{label}</summary>
              <ul>
                {list.map((p) => (
                  <li key={`${p.path}-${p.reason}`}>
                    <span>{p.path}</span>
                    <span>{p.reason}</span>
                  </li>
                ))}
              </ul>
            </details>
          ),
      )}
      {r.escaped_lines_kept > 0 && <p className={s.hint}>{t.import.escaped(r.escaped_lines_kept)}</p>}
    </section>
  );
}
