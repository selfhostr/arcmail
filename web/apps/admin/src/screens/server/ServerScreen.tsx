// Serveur : ce qui est à traiter, les sauvegardes, la place et l'intégrité.
import { useMe } from '@arcmail/api';
import { useTitle } from '@arcmail/ui/app';
import { useAttention } from '../../attention.ts';
import { t as shell } from '../../shell/strings.ts';
import { progressPercent } from '../accounts/data.ts';
import { Aside } from './Aside.tsx';
import { Backups } from './Backups.tsx';
import css from './Server.module.css';
import { t } from './strings.ts';
import { Todo } from './Todo.tsx';

export function ServerScreen() {
  useTitle(t.title, shell.brand);
  const me = useMe().data;
  const attention = useAttention();
  const running = attention.clients.flatMap((c) =>
    (c.sync ?? [])
      .filter((x) => x.sync.state === 'running' || x.sync.state === 'queued')
      .map((x) => {
        const archive = c.archives?.find((a) => a.id === x.archive);
        const box = c.accounts?.find((a) => a.id === archive?.account);
        return {
          id: `${c.tenant.id}-${x.archive}`,
          name: [box?.name ?? archive?.name, c.tenant.name].filter(Boolean).join(', '),
          percent: progressPercent(x.sync),
        };
      }),
  );
  if (!me) return null;
  return (
    <div className={css.screen}>
      <h1 className="sr-only">{t.title}</h1>
      <div className={css.main}>
        <Todo attention={attention} />
        {running.length > 0 && (
          <section aria-label={t.running}>
            <div className={css.sectionHead}>
              <h2>{t.running}</h2>
            </div>
            <ul className={css.lines}>
              {running.map((r) => (
                <li key={r.id} className={css.line}>
                  <span className={css.dot} data-tone="busy" aria-hidden="true" />
                  <span className={css.text}>{r.name}</span>
                  <progress
                    className={css.progress}
                    max={100}
                    value={r.percent}
                    aria-label={t.progress(r.name)}
                  />
                  <span className={css.percent}>{t.percent(r.percent)}</span>
                </li>
              ))}
            </ul>
          </section>
        )}
        {me.instance_admin && <Backups />}
      </div>
      {me.instance_admin && <Aside clients={attention.clients} />}
    </div>
  );
}
