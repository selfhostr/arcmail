import { type ReactNode, useId, useRef, useState } from 'react';
import { Button, Popover } from 'react-aria-components';
import s from './InfoTip.module.css';
import { k } from './strings.ts';

/**
 * The (i) next to a setting's label, for the few explanations worth keeping. Opens on hover, on keyboard
 * focus and on click or Enter (a click pins it open); Escape or a click elsewhere closes it.
 */
export function InfoTip({ children, label = k.info }: { children: ReactNode; label?: string }) {
  const ref = useRef<HTMLButtonElement>(null);
  const id = useId();
  const [hover, setHover] = useState(false);
  const [focus, setFocus] = useState(false);
  const [pinned, setPinned] = useState(false);
  const open = hover || focus || pinned;
  const close = () => {
    setHover(false);
    setFocus(false);
    setPinned(false);
  };
  return (
    <>
      <Button
        ref={ref}
        className={s.btn}
        aria-label={label}
        data-infotip=""
        aria-expanded={open}
        aria-describedby={open ? id : undefined}
        onPress={() => setPinned((p) => !p)}
        onHoverStart={() => setHover(true)}
        onHoverEnd={() => setHover(false)}
        onFocus={(e) => setFocus(keyboardFocus(e.target))}
        onBlur={() => setFocus(false)}
        onKeyDown={(e) => {
          // react-aria stops every key here: Escape closes an open tip, and otherwise goes on to the window.
          if (e.key === 'Escape' && open) close();
          else e.continuePropagation();
        }}
      >
        <svg
          viewBox="0 0 24 24"
          width={15}
          height={15}
          fill="none"
          stroke="currentColor"
          strokeWidth={1.7}
          strokeLinecap="round"
          strokeLinejoin="round"
          aria-hidden="true"
          focusable="false"
        >
          <circle cx="12" cy="12" r="9" />
          <path d="M12 11v5" />
          <circle cx="12" cy="7.8" r="0.6" fill="currentColor" />
        </svg>
      </Button>
      <Popover
        triggerRef={ref}
        isOpen={open}
        onOpenChange={(o) => {
          if (!o) close();
        }}
        isNonModal
        placement="bottom start"
        offset={6}
        className={s.pop}
      >
        <div id={id} role="note">
          {children}
        </div>
      </Popover>
    </>
  );
}

/** Focus from the keyboard shows the tip; focus from a click leaves it to the click (pinned). */
function keyboardFocus(el: Element): boolean {
  try {
    return el.matches(':focus-visible');
  } catch {
    return true;
  }
}

/** A label followed by its (i), when there is something to say. */
export function InfoLabel({ label, info }: { label: ReactNode; info?: ReactNode }) {
  if (!info) return <span>{label}</span>;
  return (
    <span className={s.line} data-info="">
      <span className={s.text}>{label}</span>
      <InfoTip>{info}</InfoTip>
    </span>
  );
}
