import type { ReactNode } from 'react';
import { cx } from './Button.tsx';
import styles from './EmptyState.module.css';

export type EmptyStateProps = {
  icon?: ReactNode;
  title: string;
  description?: ReactNode;
  action?: ReactNode;
  /** Heading level of the title, to fit the page outline: 1 when it is the whole page. */
  level?: 1 | 2 | 3;
  className?: string;
};

export function EmptyState({ icon, title, description, action, level = 2, className }: EmptyStateProps) {
  const Heading = (['h1', 'h2', 'h3'] as const)[level - 1] ?? 'h2';
  return (
    <div className={cx(styles.empty, className)}>
      {icon ? <span className={styles.icon}>{icon}</span> : null}
      <Heading className={styles.title}>{title}</Heading>
      {description ? <p className={styles.description}>{description}</p> : null}
      {action}
    </div>
  );
}
