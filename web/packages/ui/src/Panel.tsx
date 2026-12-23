import type { HTMLAttributes, ReactNode } from 'react';
import { cx } from './Button.tsx';
import styles from './Panel.module.css';

export type PanelProps = HTMLAttributes<HTMLElement> & {
  /** A labelled panel is a `section` landmark; without a label it is a plain `div`. */
  'aria-label'?: string;
  children: ReactNode;
};

export function Panel({ className, children, ...rest }: PanelProps) {
  const Tag = rest['aria-label'] ? 'section' : 'div';
  return (
    <Tag {...rest} className={cx(styles.panel, className)}>
      {children}
    </Tag>
  );
}
