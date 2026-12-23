// Ce que la colonne « Dernière copie » dit d'une boîte ou d'une archive : une pastille et quelques mots, ou le
// bouton qui ouvre la correction.
import type { Account, Alert, Archive, Schemas, SyncStatus } from '@arcmail/api';
import { ago, type Tone } from '@arcmail/ui';
import { archiveState, importOnly, lastSync, progressPercent } from '../accounts/data.ts';
import { t } from './strings.ts';

type ArchiveSync = Schemas['ArchiveSync'];

export type Fix = { kind: 'account' } | { kind: 'detail'; archive: number } | { kind: 'add' };
export type CopyState = { tone: Tone; text: string; fix?: Fix };

export function archiveCopy(
  archive: Archive,
  entry: ArchiveSync | undefined,
  alerts: readonly Alert[] | undefined,
): CopyState {
  const detail: Fix = { kind: 'detail', archive: archive.id };
  const sync: SyncStatus | undefined = entry?.sync;
  if (sync?.state === 'running') return { tone: 'busy', text: t.running(progressPercent(sync)) };
  if (sync?.state === 'queued') return { tone: 'busy', text: t.queued };
  const state = archiveState(archive, sync);
  const imported = importOnly(archive);
  if (!imported && state.tone === 'bad') {
    return { tone: 'bad', text: state.detail ?? state.label, fix: { kind: 'account' } };
  }
  if (entry?.failures) return { tone: 'warn', text: t.failures(entry.failures), fix: detail };
  if (alerts?.some((a) => a.kind === 'size_mismatch' && a.subject === String(archive.id))) {
    return { tone: 'warn', text: t.mismatch, fix: detail };
  }
  if (imported) return { tone: 'muted', text: t.imported };
  if (!sync) return { tone: 'muted', text: state.label };
  if (state.tone === 'warn') return { tone: 'warn', text: state.label, fix: detail };
  if (sync.state === 'paused' || archive.state === 'paused') return { tone: 'muted', text: t.paused };
  const when = ago(lastSync(sync));
  return when ? { tone: 'ok', text: when } : { tone: 'muted', text: t.never };
}

const rank: Record<Tone, number> = { bad: 0, warn: 1, busy: 2, ok: 3, muted: 4 };

/** La boîte dit le pire de ses archives ; à jour, la copie la plus récente. */
export function boxCopy(
  box: Account,
  archives: readonly Archive[],
  sync: readonly ArchiveSync[] | undefined,
  alerts: readonly Alert[] | undefined,
): CopyState {
  if (box.credentials_refused) return { tone: 'bad', text: t.refused, fix: { kind: 'account' } };
  if (archives.length === 0) return { tone: 'muted', text: t.noArchive, fix: { kind: 'add' } };
  const states = archives.map((a) => {
    const entry = sync?.find((x) => x.archive === a.id);
    return { state: archiveCopy(a, entry, alerts), at: lastSync(entry?.sync) ?? '' };
  });
  states.sort((a, b) => rank[a.state.tone] - rank[b.state.tone] || b.at.localeCompare(a.at));
  return (states[0] as (typeof states)[number]).state;
}
