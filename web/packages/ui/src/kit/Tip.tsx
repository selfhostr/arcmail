// L'info-bulle d'un bouton en icône (ou d'un lien en icône), qui n'a pas de texte visible.
import type { ReactElement } from 'react';
import { Focusable, Tooltip, TooltipTrigger } from 'react-aria-components';
import s from './Kit.module.css';

/**
 * `children` : un `IconButton` ou un lien. Le nom accessible reste le sien (`aria-label`) ; la bulle ne fait
 * que le montrer au survol et au clavier.
 */
export function Tip({
  label,
  children,
}: {
  label: string;
  children: ReactElement<Record<string, unknown>, string>;
}) {
  return (
    <TooltipTrigger delay={250} closeDelay={0}>
      {typeof children.type === 'string' ? <Focusable>{children as never}</Focusable> : children}
      <Tooltip placement="bottom" offset={6} className={s.tip}>
        {label}
      </Tooltip>
    </TooltipTrigger>
  );
}
