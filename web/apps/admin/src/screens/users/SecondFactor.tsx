// La double authentification d'un autre : son état et son retrait. Autonome, à poser dans n'importe quelle
// ligne d'utilisateur.
import { api, errorMessage, type User } from '@arcmail/api';
import { ConfirmDialog } from '@arcmail/ui';
import { useMutation, useQueryClient } from '@tanstack/react-query';
import css from './SecondFactor.module.css';

export const secondFactorText = {
  state: 'Double authentification activée',
  remove: 'Retirer la double authentification…',
  title: (login: string) => `Retirer la double authentification de ${login} ?`,
  body: 'Téléphone perdu : le mot de passe suffira de nouveau, et ses sessions sont fermées.',
  action: 'Retirer',
  done: (login: string) => `Double authentification de ${login} retirée.`,
};
const t = secondFactorText;

export function SecondFactorTag() {
  return (
    <span className={css.tag} title={t.state}>
      <span aria-hidden="true">2FA</span>
      <span className={css.hidden}>{t.state}</span>
    </span>
  );
}

export function RemoveSecondFactorDialog({
  user,
  onClose,
  onDone,
}: {
  user: User;
  onClose: () => void;
  onDone: (message: string) => void;
}) {
  const client = useQueryClient();
  const remove = useMutation({
    mutationFn: () => api('delete', '/api/v1/users/{user}/second-factor', { path: { user: user.id } }),
    onSuccess: async () => {
      await client.invalidateQueries({ queryKey: ['users'] });
      onDone(t.done(user.login));
    },
  });
  return (
    <ConfirmDialog
      open
      title={t.title(user.login)}
      body={t.body}
      confirmLabel={t.action}
      pending={remove.isPending}
      error={remove.error ? errorMessage(remove.error) : null}
      onCancel={onClose}
      onConfirm={() => remove.mutate()}
    />
  );
}
