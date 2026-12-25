// Le dossier de sauvegarde attend une décision : vidé, ou employé par une autre copie de l'instance.
import { api, errorMessage } from '@arcmail/api';
import { ConfirmDialog, LoadError, Note, SkeletonRows } from '@arcmail/ui';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { useState } from 'react';
import { notify } from '../tenants/api.ts';
import { t } from './strings.ts';

export function ResumeDialog({ onClose }: { onClose: () => void }) {
  const client = useQueryClient();
  // Relu au moment de demander : le support a pu être remonté entre-temps.
  const backup = useQuery({
    queryKey: ['admin', 'backup-held'],
    queryFn: ({ signal }) => api('get', '/api/v1/backup', { signal }),
    staleTime: 0,
    gcTime: 0,
  });
  const [pending, setPending] = useState(false);
  const [failure, setFailure] = useState<string | null>(null);
  const held = backup.data?.held;
  const words = t.held[held?.reason as keyof typeof t.held] ?? t.held.emptied;

  const confirm = async () => {
    if (!held) return;
    setPending(true);
    setFailure(null);
    try {
      await api('post', '/api/v1/backup/resume', { body: { destination: held.destination } });
      await api('post', '/api/v1/backup');
      notify(t.resumed);
      onClose();
      await client.invalidateQueries();
    } catch (e) {
      setFailure(errorMessage(e));
    } finally {
      setPending(false);
    }
  };

  return (
    <ConfirmDialog
      open
      title={t.heldTitle}
      body={held ? words.body : ''}
      confirmLabel={words.confirm}
      pending={pending}
      canConfirm={!!held && !backup.isFetching}
      error={failure}
      onCancel={onClose}
      onConfirm={() => void confirm()}
    >
      {backup.isPending ? (
        <SkeletonRows count={1} />
      ) : backup.isError ? (
        <LoadError message={t.backupError} onRetry={() => void backup.refetch()} />
      ) : (
        <Note>{held ? held.destination : t.heldNone}</Note>
      )}
    </ConfirmDialog>
  );
}
