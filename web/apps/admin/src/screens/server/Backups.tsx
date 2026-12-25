// Les sauvegardes de l'instance. Le serveur ne liste pas les sauvegardes passées : on montre la dernière
// réussie, celle qui tourne ou qui a échoué, et la prochaine.
import { api, errorMessage, type Schemas } from '@arcmail/api';
import {
  copyText,
  InfoTip,
  LoadError,
  RowMenu,
  SkeletonRows,
  showToast,
  TextButton,
  type Tone,
  Window,
} from '@arcmail/ui';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { useNavigate } from '@tanstack/react-router';
import { useState } from 'react';
import { dayTime, duration, useNow } from '../../format.ts';
import { active } from '../../tasks.ts';
import css from './Server.module.css';
import { t } from './strings.ts';

type Backup = Schemas['BackupStatus'];
type Line = {
  id: string;
  date: string;
  tone: Tone;
  state: string;
  detail?: string | null | undefined;
  restore?: boolean;
};

export function backupLines(
  backup: Backup,
  destination: string | null | undefined,
  alerts: readonly Schemas['Alert'][],
  now: number,
): Line[] {
  const lines: Line[] = [];
  const s = t.backupState;
  if (backup.running_since) {
    const since = duration((now - Date.parse(backup.running_since)) / 1000);
    lines.push({ id: 'running', date: t.now, tone: 'busy', state: s.running(since) });
  } else if (backup.requested) {
    lines.push({ id: 'queued', date: t.soon, tone: 'busy', state: s.queued });
  }
  if (backup.outcome === 'failed' && backup.last_finished_at && !backup.running_since) {
    lines.push({
      id: 'failed',
      date: dayTime(backup.last_finished_at),
      tone: 'warn',
      state: s.failed,
      detail: backup.detail ?? alerts.find((a) => a.kind === 'backup_failed')?.message,
    });
  }
  // Publiée, mais il y manque quelque chose : la dernière réussie, plus bas, est plus ancienne.
  if (backup.outcome === 'partial' && backup.last_finished_at && !backup.running_since) {
    lines.push({
      id: 'partial',
      date: dayTime(backup.last_finished_at),
      tone: 'warn',
      state: s.incomplete,
      detail: backup.missing.length
        ? t.missing(backup.missing.map((m) => m.name).join(', '))
        : (backup.detail ?? null),
      restore: true,
    });
  }
  if (backup.last_success_at) {
    const incomplete = backup.missing.length > 0 && backup.outcome !== 'partial';
    const late = alerts.some((a) => a.kind === 'backup_late');
    lines.push({
      id: 'last',
      date: dayTime(backup.last_success_at),
      tone: incomplete || late ? 'warn' : 'ok',
      state: incomplete ? s.incomplete : late ? s.late : s.ok,
      detail: incomplete ? t.missing(backup.missing.map((m) => m.name).join(', ')) : null,
      restore: true,
    });
  }
  if (destination && backup.next_at) {
    lines.push({ id: 'next', date: dayTime(backup.next_at), tone: 'muted', state: s.next });
  }
  return lines;
}

export function Backups() {
  const client = useQueryClient();
  const navigate = useNavigate();
  const [commands, setCommands] = useState(false);
  const [failure, setFailure] = useState<string | null>(null);
  const backup = useQuery({
    queryKey: ['admin', 'backup'],
    queryFn: ({ signal }) => api('get', '/api/v1/backup', { signal }),
    refetchInterval: (q) => (active(q.state.data) ? 2000 : 30_000),
  });
  const maintenance = useQuery({
    queryKey: ['admin', 'maintenance-settings'],
    queryFn: ({ signal }) => api('get', '/api/v1/maintenance/settings', { signal }),
  });
  const alerts = useQuery({
    queryKey: ['instance', 'alerts'],
    queryFn: ({ signal }) => api('get', '/api/v1/alerts', { signal }),
  });
  const now = useNow(!!backup.data?.running_since);
  const destination = maintenance.data?.backup.destination;

  const run = async () => {
    setFailure(null);
    try {
      await api('post', '/api/v1/backup');
      await client.invalidateQueries({ queryKey: ['admin', 'backup'] });
    } catch (e) {
      setFailure(errorMessage(e));
    }
  };

  const ready = backup.data && maintenance.data;
  const lines = ready ? backupLines(backup.data, destination, alerts.data ?? [], now) : [];
  return (
    <section aria-label={t.backups}>
      <div className={css.sectionHead}>
        <h2>{t.backups}</h2>
        <span className={css.buttons}>
          <TextButton onPress={() => void run()} isDisabled={!ready || !destination || active(backup.data)}>
            {t.backupNow}
          </TextButton>
          <RowMenu
            label={t.backupMenu}
            actions={[{ id: 'key', label: t.keyAndRestore, onAction: () => setCommands(true) }]}
          />
        </span>
      </div>
      {failure && (
        <p role="alert" className={css.error}>
          {failure}
        </p>
      )}
      {backup.isError || maintenance.isError ? (
        <LoadError
          message={t.backupError}
          onRetry={() => void Promise.all([backup.refetch(), maintenance.refetch()])}
        />
      ) : !ready ? (
        <SkeletonRows count={2} />
      ) : (
        <>
          {(!destination || !backup.data.last_success_at) && (
            <div className={css.line}>
              <span className={css.dot} data-tone="warn" aria-hidden="true" />
              <span className={css.text}>
                <span className={css.label}>{destination ? t.never : t.unset}</span>
              </span>
              {!destination && (
                <TextButton onPress={() => void navigate({ to: '/settings' } as never)}>
                  {t.setFolder}
                </TextButton>
              )}
            </div>
          )}
          {lines.length > 0 && (
            <table className={css.table} aria-label={t.backups}>
              <thead>
                <tr>
                  <th scope="col">{t.date}</th>
                  <th scope="col">{t.state}</th>
                  <th scope="col">
                    <span className="sr-only">{t.restore}</span>
                  </th>
                </tr>
              </thead>
              <tbody>
                {lines.map((line) => (
                  <tr key={line.id}>
                    <th scope="row">
                      <span className={css.cell}>
                        <span className={css.dot} data-tone={line.tone} aria-hidden="true" />
                        {line.date}
                      </span>
                    </th>
                    <td>
                      {line.state}
                      {line.detail && <span className={css.sub}>{line.detail}</span>}
                    </td>
                    <td>
                      {line.restore && <TextButton onPress={() => setCommands(true)}>{t.restore}</TextButton>}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}
          <Copies copies={backup.data.copies} />
        </>
      )}
      {commands && (
        <Window open title={t.restoreTitle} onClose={() => setCommands(false)}>
          <div className={css.commands}>
            <p>{t.restoreLine}</p>
            <Command what={t.restoreTitle}>{t.restoreCommand}</Command>
            <h3>{t.keyTitle}</h3>
            <p>{t.keyLine}</p>
            <Command what={t.keyTitle}>{t.keyCommand}</Command>
          </div>
        </Window>
      )}
    </section>
  );
}

/** Ce qui s'est abîmé sur le support : rien n'est dit tant que tout y est sain. */
function Copies({ copies }: { copies: Schemas['BackupCopies'] }) {
  const worn = copies.damaged_snapshots;
  if (worn.length > 0) {
    return (
      <div className={css.line}>
        <span className={css.dot} data-tone="warn" aria-hidden="true" />
        <span className={css.text}>
          <span className={css.label}>{t.snapshotsDamaged(worn.length)}</span>
          <span className={css.sub}>{t.snapshotsDamagedLine(worn.join(', '))}</span>
        </span>
      </div>
    );
  }
  if (copies.damaged > 0) {
    return (
      <div className={css.line}>
        <span className={css.dot} data-tone="warn" aria-hidden="true" />
        <span className={css.text}>
          <span className={css.label}>{t.copiesDamaged(copies.damaged)}</span>
          <span className={css.sub}>{t.copiesDamagedLine}</span>
        </span>
      </div>
    );
  }
  if (copies.repaired === 0 || !copies.last_repair) return null;
  return (
    <p className={css.figure}>
      {t.copiesRepaired(copies.repaired, dayTime(copies.last_repair))}
      <InfoTip label={t.copiesTip}>{t.copiesTipLine}</InfoTip>
    </p>
  );
}

/** Une commande à taper sur la machine du serveur. */
function Command({ children, what }: { children: string; what: string }) {
  return (
    <div className={css.command}>
      <code>{children}</code>
      <TextButton
        aria-label={t.copyOf(what)}
        onPress={() =>
          void copyText(children).then(
            (done) => done || showToast({ text: t.copyRefused, tone: 'error', close: { label: 'Fermer' } }),
          )
        }
      >
        {t.copy}
      </TextButton>
    </div>
  );
}
