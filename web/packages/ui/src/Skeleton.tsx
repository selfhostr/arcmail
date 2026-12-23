import { cx } from './Button.tsx';
import styles from './Skeleton.module.css';

export type SkeletonProps = { width?: number | string; height?: number | string; className?: string };

/** A grey block standing in for content that is loading. Hidden from assistive tech: say "loading" elsewhere. */
export function Skeleton({ width = '100%', height = 14, className }: SkeletonProps) {
  return <span aria-hidden="true" className={cx(styles.skeleton, className)} style={{ width, height }} />;
}
