// An image the reader can zoom (wheel, pinch, + and - buttons or keys, double click) and, once zoomed, move by
// dragging. At 100 % it fits the stage; the zoom is relative to that fit.
import { IconButton, IconPlus } from '@arcmail/ui';
import { type KeyboardEvent, type PointerEvent, useCallback, useEffect, useRef, useState } from 'react';
import s from './Preview.module.css';
import { t } from './strings.ts';

export const MIN_ZOOM = 1;
export const MAX_ZOOM = 8;
const STEP = 1.25;
const DOUBLE_CLICK_ZOOM = 2.5;

export const clampZoom = (z: number): number => Math.min(MAX_ZOOM, Math.max(MIN_ZOOM, z));

type View = { scale: number; x: number; y: number };
const FIT: View = { scale: 1, x: 0, y: 0 };

/**
 * The view after zooming to `next` around the point (`px`, `py`), measured from the stage's centre: the point
 * under the pointer stays under it. At the fit size the image is centred again.
 */
export function zoomAt(view: View, next: number, px: number, py: number): View {
  const scale = clampZoom(next);
  if (scale === MIN_ZOOM) return FIT;
  const k = scale / view.scale;
  return { scale, x: px - (px - view.x) * k, y: py - (py - view.y) * k };
}

export function IconMinus() {
  return (
    <svg
      viewBox="0 0 24 24"
      width={18}
      height={18}
      fill="none"
      stroke="currentColor"
      strokeWidth={1.6}
      strokeLinecap="round"
      aria-hidden="true"
      focusable="false"
    >
      <path d="M5 12h14" />
    </svg>
  );
}

export function ZoomImage({ src, alt, onError }: { src: string; alt: string; onError?: () => void }) {
  const stage = useRef<HTMLDivElement>(null);
  const [view, setView] = useState<View>(FIT);
  const [dragging, setDragging] = useState(false);
  const pointers = useRef(new Map<number, { x: number; y: number }>());
  const pinch = useRef<number | null>(null);
  const viewRef = useRef(view);
  viewRef.current = view;

  const centre = useCallback((clientX: number, clientY: number) => {
    const r = stage.current?.getBoundingClientRect();
    return r ? { x: clientX - r.left - r.width / 2, y: clientY - r.top - r.height / 2 } : { x: 0, y: 0 };
  }, []);

  const zoomBy = useCallback((factor: number, at?: { x: number; y: number }) => {
    setView((v) => zoomAt(v, v.scale * factor, at?.x ?? 0, at?.y ?? 0));
  }, []);

  // A wheel listener of its own: React's is passive, and the page must not scroll while the image zooms.
  useEffect(() => {
    const el = stage.current;
    if (!el) return;
    const onWheel = (e: WheelEvent) => {
      e.preventDefault();
      const r = el.getBoundingClientRect();
      const at = { x: e.clientX - r.left - r.width / 2, y: e.clientY - r.top - r.height / 2 };
      setView((v) => zoomAt(v, v.scale * Math.exp(-e.deltaY * 0.0015), at.x, at.y));
    };
    el.addEventListener('wheel', onWheel, { passive: false });
    return () => el.removeEventListener('wheel', onWheel);
  }, []);

  const down = (e: PointerEvent<HTMLDivElement>) => {
    (e.currentTarget as HTMLDivElement).setPointerCapture?.(e.pointerId);
    pointers.current.set(e.pointerId, { x: e.clientX, y: e.clientY });
    if (pointers.current.size === 2) {
      const [a, b] = [...pointers.current.values()] as [{ x: number; y: number }, { x: number; y: number }];
      pinch.current = Math.hypot(a.x - b.x, a.y - b.y);
    }
    setDragging(viewRef.current.scale > 1);
  };

  const move = (e: PointerEvent<HTMLDivElement>) => {
    const prev = pointers.current.get(e.pointerId);
    if (!prev) return;
    pointers.current.set(e.pointerId, { x: e.clientX, y: e.clientY });
    if (pointers.current.size === 2 && pinch.current) {
      const [a, b] = [...pointers.current.values()] as [{ x: number; y: number }, { x: number; y: number }];
      const dist = Math.hypot(a.x - b.x, a.y - b.y);
      const mid = centre((a.x + b.x) / 2, (a.y + b.y) / 2);
      const factor = dist / pinch.current;
      pinch.current = dist;
      setView((v) => zoomAt(v, v.scale * factor, mid.x, mid.y));
      return;
    }
    if (pointers.current.size === 1 && viewRef.current.scale > 1) {
      const dx = e.clientX - prev.x;
      const dy = e.clientY - prev.y;
      setView((v) => ({ ...v, x: v.x + dx, y: v.y + dy }));
    }
  };

  const up = (e: PointerEvent<HTMLDivElement>) => {
    pointers.current.delete(e.pointerId);
    if (pointers.current.size < 2) pinch.current = null;
    if (pointers.current.size === 0) setDragging(false);
  };

  const key = (e: KeyboardEvent<HTMLDivElement>) => {
    if (e.key === '+' || e.key === '=') zoomBy(STEP);
    else if (e.key === '-') zoomBy(1 / STEP);
    else if (e.key === '0') setView(FIT);
    else return;
    e.preventDefault();
  };

  const percent = Math.round(view.scale * 100);
  return (
    <div
      ref={stage}
      className={s.zoomStage}
      data-zoomed={view.scale > 1 || undefined}
      data-dragging={dragging || undefined}
      role="application"
      aria-label={alt}
      // biome-ignore lint/a11y/noNoninteractiveTabindex: a pannable canvas with its own keys (+, -, 0); the buttons do the same.
      tabIndex={0}
      onPointerDown={down}
      onPointerMove={move}
      onPointerUp={up}
      onPointerCancel={up}
      onKeyDown={key}
      onDoubleClick={(e) => {
        const at = centre(e.clientX, e.clientY);
        setView((v) => (v.scale > 1 ? FIT : zoomAt(v, DOUBLE_CLICK_ZOOM, at.x, at.y)));
      }}
    >
      <img
        className={s.zoomImage}
        src={src}
        alt={alt}
        draggable={false}
        onError={onError}
        style={{ transform: `translate(${view.x}px, ${view.y}px) scale(${view.scale})` }}
      />
      <div
        className={s.zoomBar}
        role="toolbar"
        aria-label={t.zoomControls}
        onDoubleClick={(e) => e.stopPropagation()}
      >
        <IconButton
          aria-label={t.zoomOut}
          icon={<IconMinus />}
          isDisabled={view.scale <= MIN_ZOOM}
          onPress={() => zoomBy(1 / STEP)}
        />
        <button
          type="button"
          className={s.zoomLevel}
          aria-label={t.zoomReset}
          onClick={() => setView(FIT)}
          onPointerDown={(e) => e.stopPropagation()}
        >
          {percent} %
        </button>
        <IconButton
          aria-label={t.zoomIn}
          icon={<IconPlus />}
          isDisabled={view.scale >= MAX_ZOOM}
          onPress={() => zoomBy(STEP)}
        />
      </div>
    </div>
  );
}
