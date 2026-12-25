// « À traiter » : chaque ligne a de quoi se régler. Rien n'est dit bon tant que tout n'a pas été lu.
import { api, errorMessage, type Tenant } from '@arcmail/api';
import { LoadError, PrimaryButton, SkeletonRows, showToast, TextButton, Window } from '@arcmail/ui';
import { useQueryClient } from '@tanstack/react-query';
import { useNavigate } from '@tanstack/react-router';
import { useState } from 'react';
import type { Item, Target, useAttention } from '../../attention.ts';
import { dateTime } from '../../format.ts';
import { notify } from '../tenants/api.ts';
import { RulesDialog } from '../tenants/dialogs.tsx';
import { AccessDialog } from './AccessDialog.tsx';
import { ClockDialog } from './ClockDialog.tsx';
import { ResumeDialog } from './ResumeDialog.tsx';
import css from './Server.module.css';
import { t } from './strings.ts';

type Detail = Extract<Target, { kind: 'detail' }>;
type Asked =
  { clock: string | null } | { rules: Tenant } | { detail: Detail } | { resume: true } | { access: true };

export function Todo({ attention }: { attention: ReturnType<typeof useAttention> }) {
  const navigate = useNavigate();
  const client = useQueryClient();
  const [asked, setAsked] = useState<Asked | null>(null);
  const { items, pending, failed } = attention;
  const clocks = items.filter((i) => i.action?.target.kind === 'clock');

  const act = async (target: Target) => {
    if (target.kind === 'open') {
      void navigate({ to: target.to, search: target.search ?? {} } as never);
    } else if (target.kind === 'clock') setAsked({ clock: target.tenant });
    else if (target.kind === 'rules') setAsked({ rules: target.tenant });
    else if (target.kind === 'access') setAsked({ access: true });
    else if (target.kind === 'resume') setAsked({ resume: true });
    else if (target.kind === 'detail') setAsked({ detail: target });
    else {
      try {
        if (target.kind === 'backup') await api('post', '/api/v1/backup');
        else {
          await api('post', '/api/v1/tenants/{tenant}/archives/{archive}/sync', {
            path: { tenant: target.tenant, archive: target.archive },
          });
        }
        await client.invalidateQueries();
      } catch (e) {
        showToast({ text: errorMessage(e), tone: 'error', close: { label: 'Fermer' } });
      }
    }
  };

  const row = (item: Item, first: boolean) => (
    <li key={item.id} className={css.line}>
      <span className={css.dot} data-tone={item.tone} title={t.severity[item.tone]}>
        <span className="sr-only">{t.severity[item.tone]}</span>
      </span>
      <span className={css.text}>
        <span className={css.label}>{item.title}</span>
        {item.detail && <span className={css.sub}>{item.detail}</span>}
      </span>
      {(() => {
        const { text, target } = item.action;
        const props = {
          'aria-label': t.actionOf(text, item.title, item.detail),
          onPress: () => void act(target),
        };
        // Une seule action mise en avant : la plus grave.
        return first && item.tone === 'bad' ? (
          <PrimaryButton {...props}>{text}</PrimaryButton>
        ) : (
          <TextButton {...props}>{text}</TextButton>
        );
      })()}
    </li>
  );

  return (
    <section aria-label={t.todo}>
      <div className={css.sectionHead}>
        <h2>{t.todo}</h2>
        {clocks.length > 1 && (
          <TextButton onPress={() => setAsked({ clock: null })}>{t.confirmAll}</TextButton>
        )}
      </div>
      {failed && <LoadError message={t.partial} onRetry={attention.retry} />}
      {items.length > 0 ? (
        <ul className={css.lines} aria-label={t.todo}>
          {items.map((item, i) => row(item, i === 0))}
        </ul>
      ) : pending ? (
        <SkeletonRows count={2} />
      ) : (
        !failed && <p className={css.quiet}>{t.nothing}</p>
      )}
      {asked && 'detail' in asked && (
        <Window open title={asked.detail.title} onClose={() => setAsked(null)}>
          <dl className={css.facts}>
            {asked.detail.alert.detail && (
              <>
                <dt>{t.detail}</dt>
                <dd>{asked.detail.alert.detail}</dd>
              </>
            )}
            <dt>{t.since}</dt>
            <dd>{dateTime(asked.detail.alert.first_at)}</dd>
            <dt>{t.lastSeen}</dt>
            <dd>{dateTime(asked.detail.alert.last_at)}</dd>
          </dl>
        </Window>
      )}
      {asked && 'clock' in asked && <ClockDialog tenant={asked.clock} onClose={() => setAsked(null)} />}
      {asked && 'access' in asked && <AccessDialog onClose={() => setAsked(null)} />}
      {asked && 'resume' in asked && <ResumeDialog onClose={() => setAsked(null)} />}
      {asked && 'rules' in asked && (
        <RulesDialog
          tenant={asked.rules}
          onClose={() => setAsked(null)}
          onDone={(message) => {
            setAsked(null);
            notify(message);
            void client.invalidateQueries();
          }}
        />
      )}
    </section>
  );
}
