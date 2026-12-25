// Après une restauration : ce qui avait été retiré depuis la sauvegarde est peut-être revenu. Les utilisateurs se
// relisent, les jetons cochés servent de nouveau, les autres sont révoqués.
import { api, errorMessage } from '@arcmail/api';
import { Check, ConfirmDialog, LoadError, Note, SkeletonRows, TextButton } from '@arcmail/ui';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { useNavigate } from '@tanstack/react-router';
import { useState } from 'react';
import { dateTime } from '../../format.ts';
import { notify } from '../tenants/api.ts';
import css from './Server.module.css';
import { t } from './strings.ts';

export function AccessDialog({ onClose }: { onClose: () => void }) {
  const client = useQueryClient();
  const navigate = useNavigate();
  const found = useQuery({
    queryKey: ['admin', 'restored-access'],
    queryFn: ({ signal }) => api('get', '/api/v1/restored-access', { signal }),
    staleTime: 0,
    gcTime: 0,
  });
  const [kept, setKept] = useState<readonly string[]>([]);
  const [pending, setPending] = useState(false);
  const [failure, setFailure] = useState<string | null>(null);
  const access = found.data;

  const confirm = async () => {
    setPending(true);
    setFailure(null);
    try {
      const done = await api('post', '/api/v1/restored-access', { body: { keep: [...kept] } });
      notify(t.accessDone(done.revoked));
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
      wide
      title={t.accessTitle}
      body={access ? t.accessBody(dateTime(access.backed_up_at)) : ''}
      confirmLabel={t.accessConfirm}
      pending={pending}
      canConfirm={!!access && !found.isFetching}
      error={failure}
      onCancel={onClose}
      onConfirm={() => void confirm()}
    >
      {found.isPending ? (
        <SkeletonRows count={3} />
      ) : found.isError ? (
        <LoadError message={t.accessError} onRetry={() => void found.refetch()} />
      ) : !access ? (
        <Note>{t.accessNone}</Note>
      ) : (
        <div className={css.review}>
          <div className={css.sectionHead}>
            <h3>{t.accessUsers}</h3>
            <TextButton onPress={() => void navigate({ to: '/settings' } as never)}>
              {t.accessOpenUsers}
            </TextButton>
          </div>
          <ul aria-label={t.accessUsers}>
            {access.users.map((u) => (
              <li key={u.id}>
                <span>{u.login}</span>
                <span className={css.sub}>
                  {[u.instance_admin ? t.accessInstance : null, ...u.tenants].filter(Boolean).join(', ') ||
                    t.accessNowhere}
                </span>
              </li>
            ))}
          </ul>
          {access.tokens.length > 0 && (
            <>
              <h3>{t.accessTokens}</h3>
              <ul aria-label={t.accessTokens}>
                {access.tokens.map((token) => (
                  <li key={token.id}>
                    <Check
                      label={token.name}
                      checked={kept.includes(token.id)}
                      onChange={(on) =>
                        setKept((all) => (on ? [...all, token.id] : all.filter((id) => id !== token.id)))
                      }
                    />
                    <span className={css.sub}>
                      {token.last_used_at
                        ? t.accessUsed(token.tenant_name, dateTime(token.last_used_at))
                        : token.tenant_name}
                    </span>
                  </li>
                ))}
              </ul>
            </>
          )}
        </div>
      )}
    </ConfirmDialog>
  );
}
