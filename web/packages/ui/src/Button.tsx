import type { ReactNode } from 'react';
import { Button as AriaButton, type ButtonProps as AriaButtonProps } from 'react-aria-components';
import styles from './Button.module.css';

export type ButtonProps = Omit<AriaButtonProps, 'className' | 'children'> & {
  /** `primary` is the light action of a view (one per view), `secondary` the outlined one. */
  variant?: 'primary' | 'secondary';
  icon?: ReactNode;
  children: ReactNode;
  className?: string;
};

export function Button({ variant = 'secondary', icon, children, className, ...rest }: ButtonProps) {
  return (
    <AriaButton {...rest} className={cx(styles.button, styles[variant], className)}>
      {icon}
      {children}
    </AriaButton>
  );
}

export type IconButtonProps = Omit<AriaButtonProps, 'className' | 'children' | 'aria-label'> & {
  /** Required: an icon button has no visible text. */
  'aria-label': string;
  icon: ReactNode;
  size?: 'md' | 'sm';
  className?: string;
};

export function IconButton({ icon, size = 'md', className, ...rest }: IconButtonProps) {
  return (
    <AriaButton {...rest} className={cx(styles.button, styles.icon, styles[size], className)}>
      {icon}
    </AriaButton>
  );
}

export function cx(...names: (string | false | null | undefined)[]): string {
  return names.filter(Boolean).join(' ');
}
