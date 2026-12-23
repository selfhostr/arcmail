import { type KeyboardEvent, type PointerEvent, useRef } from 'react';
import { LIST_DEFAULT, LIST_MAX, LIST_MIN, LIST_STEP } from './listWidth.ts';
import s from './MailScreen.module.css';
import { t } from './strings.ts';

/** The handle between the list and the reading pane: drag it, or use the arrows, Home, End; double-click resets. */
export function ListResizer({ width, onChange }: { width: number; onChange: (width: number) => void }) {
  const drag = useRef<{ x: number; width: number } | null>(null);

  const onPointerDown = (e: PointerEvent<HTMLDivElement>) => {
    if (e.button !== 0) return;
    e.currentTarget.setPointerCapture(e.pointerId);
    drag.current = { x: e.clientX, width };
  };
  const onPointerMove = (e: PointerEvent<HTMLDivElement>) => {
    if (drag.current) onChange(drag.current.width + e.clientX - drag.current.x);
  };
  const end = () => {
    drag.current = null;
  };
  const onKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    const step = e.shiftKey ? LIST_STEP * 4 : LIST_STEP;
    const next =
      e.key === 'ArrowLeft'
        ? width - step
        : e.key === 'ArrowRight'
          ? width + step
          : e.key === 'Home'
            ? LIST_MIN
            : e.key === 'End'
              ? LIST_MAX
              : null;
    if (next === null) return;
    e.preventDefault();
    // The list's own shortcuts (j/k, arrows) must not also fire.
    e.stopPropagation();
    onChange(next);
  };

  return (
    // biome-ignore lint/a11y/useSemanticElements: a window splitter is a focusable separator, not an <hr>
    <div
      role="separator"
      aria-orientation="vertical"
      aria-label={t.resizeList}
      aria-valuemin={LIST_MIN}
      aria-valuemax={LIST_MAX}
      aria-valuenow={width}
      tabIndex={0}
      className={s.resizer}
      onPointerDown={onPointerDown}
      onPointerMove={onPointerMove}
      onPointerUp={end}
      onPointerCancel={end}
      onDoubleClick={() => onChange(LIST_DEFAULT)}
      onKeyDown={onKeyDown}
    />
  );
}
