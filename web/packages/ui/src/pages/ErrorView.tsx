// Une erreur inattendue : ce qui s'est passé, deux sorties, le détail technique replié.
import { Button } from '../Button.tsx';
import { EmptyState } from '../EmptyState.tsx';
import { IconAlert } from '../icons.tsx';
import { t } from '../strings.ts';
import s from './Pages.module.css';

export function ErrorView({ error, home = '/' }: { error: unknown; home?: string }) {
  // Le nom et l'endroit seulement : un message d'erreur peut reprendre le contenu d'un mail.
  const report =
    error instanceof Error ? (error.stack?.replace(error.message, '') ?? error.name) : typeof error;
  return (
    <div className={s.fail} role="alert">
      <EmptyState level={1} icon={<IconAlert />} title={t.error.title} />
      <div className={s.actions}>
        <Button variant="primary" onPress={() => window.location.reload()}>
          {t.error.reload}
        </Button>
        <a href={home} className={s.linkButton}>
          {t.error.back}
        </a>
      </div>
      <details className={s.details}>
        <summary className={s.summary}>{t.error.details}</summary>
        <div className={s.detailBody}>
          <pre className={s.report}>{report}</pre>
        </div>
      </details>
    </div>
  );
}
