// Le journal et l'intégrité d'un client, à la place de ses boîtes.
import { useMe } from '@arcmail/api';
import { EmptyState, Page, Segmented } from '@arcmail/ui';
import { useNavigate } from '@tanstack/react-router';
import { rightsOn } from '../../shell/access.ts';
import s from './IntegrityView.module.css';
import { Journal } from './Journal.tsx';
import { Proof } from './Proof.tsx';
import { t } from './strings.ts';

export function IntegrityView({
  tenant,
  name,
  view,
  onBack,
}: {
  tenant: string;
  name: string;
  view: 'journal' | 'checks';
  onBack: () => void;
}) {
  const me = useMe().data;
  const navigate = useNavigate();
  if (!me) return null;
  const rights = rightsOn(me, tenant);
  // Le journal demande un rôle chez le client ; les vérifications, l'administrer ou administrer l'instance.
  const shown = rights.read ? view : 'checks';
  return (
    <Page
      title={t.title}
      lead={
        <button type="button" className={s.back} aria-label={t.back(name)} onClick={onBack}>
          ‹ {name}
        </button>
      }
      actions={
        rights.read ? (
          <Segmented
            legend={t.views}
            value={shown}
            options={[
              { value: 'checks', label: t.proof },
              { value: 'journal', label: t.journal },
            ]}
            onChange={(next) => void navigate({ to: `/clients/${tenant}`, search: { view: next } } as never)}
          />
        ) : undefined
      }
    >
      {shown === 'journal' ? (
        <Journal tenant={tenant} />
      ) : rights.read || rights.check ? (
        <Proof tenant={tenant} name={name} rights={rights} />
      ) : (
        <EmptyState level={2} title={t.noRole} />
      )}
    </Page>
  );
}
