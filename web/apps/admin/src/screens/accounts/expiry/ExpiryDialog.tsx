// « Vieux mails de l'archive » : effacer les mails de plus de X ans, pour tout le client. Coupé tant qu'un aperçu
// n'a pas été lu et le nom du client retapé.
import { api, errorMessage } from '@arcmail/api';
import {
  ago,
  ConfirmDialog,
  ControlRow,
  cx,
  ErrorText,
  Field,
  formatDate,
  formatNumber,
  formatSize,
  kit,
  Loading,
  Note,
  Panel,
  Row,
  Status,
  TextButton,
  type Tone,
} from '@arcmail/ui';
import { useMutation, useQuery } from '@tanstack/react-query';
import { useState } from 'react';
import { type ExpiryPreview, type ExpiryStatus, expiryQuery, fresh } from './data.ts';
import s from './Expiry.module.css';
import { t } from './strings.ts';

const day = (iso: string) => formatDate(iso, { day: 'numeric', month: 'short', year: 'numeric' });
const whole = (text: string) => /^\d{1,3}$/.test(text.trim()) && Number(text) >= 1;

export function ExpiryDialog({
  tenant,
  edit,
  onClose,
}: {
  tenant: string;
  /** Faux : un auditeur, qui lit sans rien changer. */
  edit: boolean;
  onClose: () => void;
}) {
  const status = useQuery({ ...expiryQuery(tenant), staleTime: 0 });
  const data = status.data;
  const [confirming, setConfirming] = useState<ExpiryPreview | null>(null);
  const [typed, setTyped] = useState<string | null>(null);
  const [name, setName] = useState('');
  const path = { tenant };
  const reread = () => status.refetch();
  const preview = useMutation({
    mutationFn: (years: number) =>
      api('post', '/api/v1/tenants/{tenant}/expiry/preview', { path, body: { years } }),
    onSettled: reread,
  });
  const enable = useMutation({
    mutationFn: (shown: ExpiryPreview) =>
      api('put', '/api/v1/tenants/{tenant}/expiry', { path, body: { preview: shown.id, name } }),
    onSuccess: async () => {
      await reread();
      setConfirming(null);
      setName('');
    },
  });
  const disable = useMutation({
    mutationFn: () => api('delete', '/api/v1/tenants/{tenant}/expiry', { path }),
    onSettled: reread,
  });

  if (confirming && data) {
    return (
      <ConfirmDialog
        open
        title={t.confirmTitle(confirming.years)}
        body={t.confirmBody(confirming.count, formatSize(confirming.bytes), confirming.only_copies)}
        confirmLabel={data.years == null ? t.enable : data.years === confirming.years ? t.again : t.change}
        pending={enable.isPending}
        canConfirm={name.trim() === data.confirmation.trim()}
        error={enable.isError ? errorMessage(enable.error) : null}
        onConfirm={() => enable.mutate(confirming)}
        onCancel={() => {
          setConfirming(null);
          setName('');
          enable.reset();
        }}
      >
        <Field label={t.retype(data.confirmation)} value={name} onChange={setName} autoComplete="off" />
      </ConfirmDialog>
    );
  }

  const years = typed ?? String(data?.years ?? data?.preview?.years ?? '');
  const blocked = (data?.blockers.length ?? 0) > 0;
  const shown = data?.preview && fresh(data.preview) ? data.preview : null;
  // Rien à confirmer si l'aperçu redit le réglage en place, sans suspension.
  const action =
    !data || !shown
      ? null
      : data.years == null
        ? t.enable
        : data.held
          ? t.again
          : data.years !== shown.years
            ? t.change
            : null;
  const failed = preview.error ?? disable.error;
  return (
    <Panel open title={t.title} onClose={onClose}>
      {status.isPending ? (
        <Loading />
      ) : !data ? (
        <ErrorText>{errorMessage(status.error)}</ErrorText>
      ) : (
        <>
          <State status={data}>
            {edit && data.years != null && (
              <TextButton danger isDisabled={disable.isPending} onPress={() => disable.mutate()}>
                {t.disable}
              </TextButton>
            )}
          </State>
          {data.blockers.map((b) => (
            <Row key={b} label={t.blockers[b] ?? b}>
              <Status tone="warn">{t.blocked}</Status>
            </Row>
          ))}
          {edit && (
            <form
              className={s.flush}
              onSubmit={(e) => {
                e.preventDefault();
                if (whole(years) && !blocked) preview.mutate(Number(years));
              }}
            >
              <ControlRow label={t.age}>
                {(aria) => (
                  <>
                    <input
                      {...aria}
                      className={cx(kit.input, s.years)}
                      inputMode="numeric"
                      value={years}
                      onChange={(e) => setTyped(e.target.value)}
                    />
                    <span className={s.value}>{t.years}</span>
                    <TextButton type="submit" isDisabled={!whole(years) || blocked || preview.isPending}>
                      {t.preview}
                    </TextButton>
                  </>
                )}
              </ControlRow>
            </form>
          )}
          {failed && <ErrorText>{errorMessage(failed)}</ErrorText>}
          {shown && (
            <Preview preview={shown}>
              {edit && action && (
                <TextButton isDisabled={blocked} onPress={() => setConfirming(shown)}>
                  {action}
                </TextButton>
              )}
            </Preview>
          )}
          {data.last_run && <LastRun status={data} />}
        </>
      )}
    </Panel>
  );
}

function State({ status, children }: { status: ExpiryStatus; children: React.ReactNode }) {
  const [tone, label]: [Tone, string] =
    status.years == null
      ? ['muted', t.off]
      : status.held
        ? ['bad', t.held]
        : status.blockers.length > 0
          ? ['warn', t.waiting]
          : [status.running ? 'busy' : 'ok', t.on(status.years)];
  const held = status.years != null && status.held;
  return (
    <Row label={t.state} info={t.info} hint={held ? (t.failures[held.kind] ?? held.message) : undefined}>
      <Status tone={tone} text>
        {label}
      </Status>
      {children}
    </Row>
  );
}

function Figures({ count, bytes }: { count: number; bytes?: number }) {
  return (
    <span className={s.value}>
      {bytes === undefined ? t.mails(count) : `${t.mails(count)}, ${formatSize(bytes)}`}
    </span>
  );
}

function Kept({ kept }: { kept: Record<string, number> }) {
  const list = Object.entries(kept).filter(([, count]) => count > 0);
  if (list.length === 0) return null;
  return (
    <Row
      label={t.kept}
      hint={
        <span className={s.reasons}>
          {list.map(([reason, count]) => (
            <span key={reason}>{`${t.reasons[reason] ?? reason} : ${formatNumber(count)}`}</span>
          ))}
        </span>
      }
    >
      <Figures count={list.reduce((sum, [, count]) => sum + count, 0)} />
    </Row>
  );
}

function Preview({ preview, children }: { preview: ExpiryPreview; children: React.ReactNode }) {
  return (
    <>
      <Row label={t.previewTitle(preview.years)} hint={ago(preview.at)}>
        {children}
      </Row>
      <Row
        label={t.toRemove}
        hint={
          preview.oldest && preview.newest ? t.between(day(preview.oldest), day(preview.newest)) : undefined
        }
      >
        <Figures count={preview.count} bytes={preview.bytes} />
      </Row>
      {preview.only_copies > 0 && (
        <Row label={t.onlyCopies} hint={t.onlyCopiesHint}>
          <Figures count={preview.only_copies} />
        </Row>
      )}
      <Kept kept={preview.kept} />
      <Note>{preview.notice}</Note>
    </>
  );
}

function LastRun({ status }: { status: ExpiryStatus }) {
  const run = status.last_run;
  if (!run) return null;
  const running = status.running && !run.finished_at;
  const failure = running ? null : run.failure;
  return (
    <>
      <Row
        label={t.lastRun}
        hint={[t.removed(run.removed), ago(run.finished_at ?? run.started_at)].join(', ')}
      >
        <Status tone={running ? 'busy' : failure ? 'muted' : 'ok'} text>
          {running ? t.running : failure ? t.failed : t.done}
        </Status>
      </Row>
      <Kept kept={run.kept} />
    </>
  );
}
