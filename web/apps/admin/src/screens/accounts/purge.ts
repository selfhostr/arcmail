// La purge suit en fond : une notification la suit, même si l'on change d'écran.
import { ApiError, api } from '@arcmail/api';
import { closeToast, showToast, updateToast } from '@arcmail/ui';
import { t } from './strings.ts';

export const purgePoll = { ms: 1500 };
const MAX_MISSES = 5;

export async function followPurge(
  tenant: string,
  archives: readonly number[],
  name: string,
  /** Faux : sans rôle chez le client, les travaux ne se lisent pas, on ne sait que la suppression. */
  follows = true,
): Promise<void> {
  const close = { label: t.remove.hide };
  if (!follows) {
    showToast({ text: t.remove.removed(name), close });
    return;
  }
  if (archives.length === 0) {
    showToast({ text: t.remove.purged(name), close });
    return;
  }
  const toast = showToast({ text: t.remove.purging(name, 0, 0), ms: null, close });
  const end = (text: string, error = false) => {
    if (!error && updateToast(toast, { text, ms: 6000 })) return;
    closeToast(toast);
    showToast({ text, tone: error ? 'error' : 'info', close });
  };
  let misses = 0;
  for (;;) {
    await new Promise((r) => setTimeout(r, purgePoll.ms));
    let jobs: Awaited<ReturnType<typeof read>>;
    try {
      jobs = await read(tenant);
      misses = 0;
    } catch (e) {
      // Une session finie ne reviendra pas seule ; le reste se retente, puis se dit.
      if (e instanceof ApiError && e.status === 401) return closeToast(toast);
      misses += 1;
      if (misses < MAX_MISSES) continue;
      return end(t.remove.lost(name), true);
    }
    const mine = jobs.filter((j) => j.kind === 'purge' && j.archive != null && archives.includes(j.archive));
    const failed = mine.find((j) => j.state === 'failed');
    if (failed) return end(t.remove.purgeFailed(name, failed.error ?? failed.detail), true);
    const done = new Set(mine.filter((j) => j.state === 'done').map((j) => j.archive));
    if (archives.every((a) => done.has(a))) return end(t.remove.purged(name));
    const sum = mine.reduce(
      (acc, j) => {
        const p = progress(j.detail);
        return { removed: acc.removed + p.removed, total: acc.total + p.total };
      },
      { removed: 0, total: 0 },
    );
    updateToast(toast, { text: t.remove.purging(name, sum.removed, sum.total) });
  }
}

const read = (tenant: string) =>
  api('get', '/api/v1/tenants/{tenant}/jobs', { path: { tenant }, query: { limit: 200 } });

function progress(detail: string): { removed: number; total: number } {
  try {
    const p = JSON.parse(detail) as { removed?: number; total?: number };
    return { removed: p.removed ?? 0, total: p.total ?? 0 };
  } catch {
    return { removed: 0, total: 0 };
  }
}
