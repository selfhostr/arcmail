import { Link } from 'react-aria-components';
import { EmptyState } from '../EmptyState.tsx';
import { IconHelp } from '../icons.tsx';
import { t } from '../strings.ts';
import s from './Pages.module.css';

export function NotFound({ home = '/' }: { home?: string }) {
  return (
    <div className={s.fail}>
      <EmptyState level={1} icon={<IconHelp />} title={t.notFound.title} />
      <Link href={home} className={`${s.linkButton} ${s.primary}`}>
        {t.notFound.back}
      </Link>
    </div>
  );
}
