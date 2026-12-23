// Copier maintenant, ou arrêter la copie en cours.
import type { Archive, SyncStatus } from '@arcmail/api';
import { KitIconButton } from '@arcmail/ui';
import type { useArchiveActions } from './actions.ts';
import { IconStop, IconSync } from './icons.tsx';
import { t } from './strings.ts';

export function SyncButton({
  archive,
  sync,
  actions,
}: {
  archive: Archive;
  sync: SyncStatus | undefined;
  actions: ReturnType<typeof useArchiveActions>;
}) {
  const busy = sync?.state === 'running' || sync?.state === 'queued';
  if (busy) {
    return (
      <KitIconButton
        aria-label={t.actions.stopOf(archive.name)}
        icon={<IconStop />}
        onPress={() => actions.stop(archive)}
      />
    );
  }
  return (
    <KitIconButton
      aria-label={t.actions.syncOf(archive.name)}
      icon={<IconSync />}
      // En pause ou identifiants refusés, le serveur refuserait.
      isDisabled={sync?.state !== 'idle'}
      onPress={() => actions.sync(archive)}
    />
  );
}
