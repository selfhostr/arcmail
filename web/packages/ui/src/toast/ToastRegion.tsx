import { useRef } from 'react';
import { Button, Tooltip, TooltipTrigger } from 'react-aria-components';
import { IconClose } from '../icons.tsx';
import { closeToast, holdToast, releaseToast, type ToastItem, useToastItems } from './store.ts';
import s from './Toast.module.css';

function ToastView({ item, host }: { item: ToastItem; host: () => HTMLElement | null }) {
  const { id } = item;
  return (
    // biome-ignore lint/a11y/noStaticElementInteractions: the pointer and the focus only pause the clock
    <div
      className={s.toast}
      data-toast
      data-tone={item.tone ?? 'info'}
      data-undo-notice={item.progress ? '' : undefined}
      role={item.tone === 'error' ? 'alert' : undefined}
      onMouseEnter={() => holdToast(id)}
      onMouseLeave={() => releaseToast(id)}
      onFocus={() => holdToast(id)}
      onBlur={() => releaseToast(id)}
    >
      <span className={s.text}>{item.text}</span>
      {item.actions?.map((a) => (
        <Button
          key={a.label}
          className={s.action}
          onPress={() => {
            a.run();
            closeToast(id, 'acted');
          }}
        >
          {a.label}
        </Button>
      ))}
      <TooltipTrigger delay={400} closeDelay={0}>
        <Button
          className={s.close}
          aria-label={item.close.label}
          onPress={() => {
            item.close.run?.();
            closeToast(id, 'closed');
          }}
        >
          <IconClose size="sm" />
        </Button>
        <Tooltip placement="top" offset={6} className={s.tip} UNSTABLE_portalContainer={host() ?? undefined}>
          {item.close.label}
        </Tooltip>
      </TooltipTrigger>
      {item.progress && item.ms !== null ? (
        <span
          aria-hidden="true"
          className={s.progress}
          data-toast-progress
          style={{ animationDuration: `${item.ms}ms` }}
        />
      ) : null}
    </div>
  );
}

/** Every notice of the app, one line each, at the bottom right of the window. Mounted once by the shell. */
export function ToastRegion() {
  const items = useToastItems();
  const ref = useRef<HTMLDivElement>(null);
  return (
    <div ref={ref} className={s.region} data-toast-region aria-live="polite" aria-relevant="additions text">
      {items.map((item) => (
        <ToastView key={item.id} item={item} host={() => ref.current} />
      ))}
    </div>
  );
}
