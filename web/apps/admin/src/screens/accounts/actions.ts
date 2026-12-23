// Les actions d'une archive, les mêmes dans la liste et dans son détail.
import { type Archive, api, errorMessage } from '@arcmail/api';
import { type MenuAction, showToast } from '@arcmail/ui';
import { useQueryClient } from '@tanstack/react-query';
import { keys } from './data.ts';
import { t } from './strings.ts';
import { exportArchive, exportFormats } from './transfer.ts';

export function useArchiveActions(tenant: string) {
  const client = useQueryClient();
  const attempt = async (what: string, call: () => Promise<unknown>) => {
    try {
      await call();
    } catch (e) {
      showToast({
        text: t.actionFailed(what, errorMessage(e)),
        tone: 'error',
        close: { label: t.remove.hide },
      });
    }
    await client.invalidateQueries({ queryKey: keys.tenant(tenant) });
  };
  return {
    attempt,
    sync: (a: Archive) =>
      void attempt(a.name, () =>
        api('post', '/api/v1/tenants/{tenant}/archives/{archive}/sync', { path: { tenant, archive: a.id } }),
      ),
    stop: (a: Archive) =>
      void attempt(a.name, () =>
        api('delete', '/api/v1/tenants/{tenant}/archives/{archive}/sync', {
          path: { tenant, archive: a.id },
        }),
      ),
    pause: (a: Archive) =>
      void attempt(a.name, () =>
        api('put', '/api/v1/tenants/{tenant}/archives/{archive}/paused', {
          path: { tenant, archive: a.id },
          body: { paused: a.state !== 'paused' },
        }),
      ),
    exports: (a: Archive): MenuAction[] =>
      exportFormats.map((f) => ({
        id: `export-${f.id}`,
        label: t.actions.exportAs(f.label),
        onAction: () => void exportArchive(tenant, a.id, a.name, f.id),
      })),
  };
}
