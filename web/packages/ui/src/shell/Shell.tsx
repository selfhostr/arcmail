// Le cadre des deux applications : la colonne de gauche (action principale, navigation, barre du bas), la page,
// les avis. Repris de Plimail : redimensionnable, repliable par son bord ou Ctrl+B, et posée par-dessus la page
// dans une fenêtre étroite.
import {
  type CSSProperties,
  type KeyboardEvent,
  type PointerEvent,
  type ReactNode,
  useEffect,
  useRef,
  useState,
} from 'react';
import { Announcer } from '../a11y/Announcer.tsx';
import { Button } from '../Button.tsx';
import { IconMenu } from '../icons.tsx';
import { SLOW_MS } from '../motion/reduced.ts';
import { t } from '../strings.ts';
import { ToastRegion } from '../toast/ToastRegion.tsx';
import { type BarApp, BottomBar } from './BottomBar.tsx';
import { useNarrowWindow } from './narrow.ts';
import type { ProfileItem } from './ProfileMenu.tsx';
import s from './Shell.module.css';
import {
  clampWidth,
  SIDEBAR_COMPACT,
  SIDEBAR_DEFAULT,
  SIDEBAR_MAX,
  SIDEBAR_MIN,
  SIDEBAR_OVERLAY,
  SIDEBAR_SNAP,
  useSidebar,
} from './sidebar.ts';

export type ShellProps = {
  /** Le bouton principal en haut de la colonne ; repliée, il devient un rond avec son icône. */
  primary?: { label: string; icon: ReactNode; onPress: () => void } | undefined;
  /**
   * La navigation. En fonction, elle reçoit `compact` (colonne repliée aux icônes). Repliée, le cadre ne garde
   * que les liens (`NavItem`) ; les `section`, `div` et boutons de la navigation sont masqués.
   */
  nav?: ReactNode | ((compact: boolean) => ReactNode);
  /** Sous la navigation, au-dessus de la barre ; masqué quand la colonne est repliée. */
  aside?: ReactNode;
  apps?: readonly BarApp[];
  barExtra?: ReactNode;
  profile: { name: string; items: readonly ProfileItem[] };
  /** L'adresse courante : un changement referme la colonne posée par-dessus la page. */
  pathKey: string;
  children: ReactNode;
};

export function Shell({ primary, nav, aside, apps, barExtra, profile, pathKey, children }: ShellProps) {
  // Une fenêtre étroite garde la colonne repliée ; le bouton menu la pose en entier sur la page jusqu'à un clic
  // ailleurs, Échap ou un changement de page.
  const narrow = useNarrowWindow();
  const [overlayWanted, setOverlay] = useState(false);
  const overlay = narrow && overlayWanted;
  const menuRef = useRef<HTMLButtonElement>(null);
  const closeOverlay = () => {
    setOverlay(false);
    menuRef.current?.focus();
  };
  const sidebar = useSidebar(narrow ? () => setOverlay((on) => !on) : undefined);
  const compact = narrow ? !overlay : sidebar.compact;
  // La largeur glisse au repli et au dépli seulement : en tirant le bord, elle suit le pointeur.
  const [wasCompact, setWasCompact] = useState(compact);
  const [gliding, setGliding] = useState(false);
  const [dragging, setDragging] = useState(false);
  if (wasCompact !== compact) {
    setWasCompact(compact);
    if (!dragging) setGliding(true);
  }
  useEffect(() => {
    if (!gliding) return;
    const timer = setTimeout(() => setGliding(false), SLOW_MS + 40);
    return () => clearTimeout(timer);
  }, [gliding]);
  const [overlayPath, setOverlayPath] = useState(pathKey);
  if (overlayPath !== pathKey) {
    setOverlayPath(pathKey);
    if (overlayWanted) setOverlay(false);
  }
  useEffect(() => {
    if (!overlay) return;
    const onKey = (e: globalThis.KeyboardEvent) => {
      // Un menu ou une fenêtre ouverte dans la colonne prend d'abord son Échap (react-aria le marque).
      if (e.key !== 'Escape' || e.defaultPrevented) return;
      e.preventDefault();
      setOverlay(false);
      menuRef.current?.focus();
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [overlay]);
  return (
    <div className={s.app}>
      <a className="skip" href="#main">
        {t.skipToContent}
      </a>
      {overlay && (
        <>
          {/* Garde la place de la colonne repliée, pour que la page ne bouge pas sous la colonne ouverte. */}
          <div className={s.railSpace} style={{ width: SIDEBAR_COMPACT }} />
          <div
            className={s.scrim}
            aria-hidden="true"
            onPointerDown={(e) => {
              e.preventDefault();
              closeOverlay();
            }}
          />
        </>
      )}
      <aside
        id="app-nav"
        className={s.sidebar}
        data-compact={compact ? '' : undefined}
        data-narrow={narrow ? '' : undefined}
        data-overlay={overlay ? '' : undefined}
        data-gliding={gliding ? '' : undefined}
        style={
          { width: compact ? SIDEBAR_COMPACT : overlay ? SIDEBAR_OVERLAY : sidebar.width } as CSSProperties
        }
      >
        {narrow && (
          <button
            ref={menuRef}
            type="button"
            className={s.menu}
            aria-label={t.menu}
            aria-expanded={overlay}
            aria-controls="app-nav"
            onClick={() => setOverlay(!overlay)}
          >
            <IconMenu />
          </button>
        )}
        <div className={s.top}>
          {primary && (
            <Button
              variant="primary"
              icon={primary.icon}
              className={s.primary}
              data-create
              onPress={primary.onPress}
            >
              {primary.label}
            </Button>
          )}
          {typeof nav === 'function' ? nav(compact) : nav}
        </div>
        {aside ? <div className={s.hideCompact}>{aside}</div> : null}
        <BottomBar name={profile.name} items={profile.items} apps={apps ?? []} extra={barExtra} />
        {!narrow && (
          // biome-ignore lint/a11y/useSemanticElements: une poignée qu'on tire, pas un filet
          <div
            role="separator"
            aria-orientation="vertical"
            aria-label={t.resize}
            aria-valuemin={SIDEBAR_COMPACT}
            aria-valuemax={SIDEBAR_MAX}
            aria-valuenow={sidebar.compact ? SIDEBAR_COMPACT : sidebar.width}
            aria-keyshortcuts="Control+B Meta+B"
            tabIndex={0}
            className={s.handle}
            onPointerDown={(e: PointerEvent<HTMLDivElement>) => {
              e.preventDefault();
              const left = e.currentTarget.parentElement?.getBoundingClientRect().left ?? 0;
              setDragging(true);
              const move = (ev: globalThis.PointerEvent) => {
                const x = ev.clientX - left;
                if (x < SIDEBAR_SNAP) sidebar.setCompact(true);
                else {
                  sidebar.setCompact(false);
                  sidebar.setWidth(clampWidth(x));
                }
              };
              const up = () => {
                window.removeEventListener('pointermove', move);
                window.removeEventListener('pointerup', up);
                document.body.style.removeProperty('cursor');
                document.body.style.removeProperty('user-select');
                setDragging(false);
              };
              document.body.style.cursor = 'col-resize';
              document.body.style.userSelect = 'none';
              window.addEventListener('pointermove', move);
              window.addEventListener('pointerup', up);
            }}
            onDoubleClick={() => {
              sidebar.setCompact(false);
              sidebar.setWidth(SIDEBAR_DEFAULT);
            }}
            onKeyDown={(e: KeyboardEvent<HTMLDivElement>) => {
              if (e.key === 'ArrowLeft') {
                if (sidebar.compact) return;
                if (sidebar.width <= SIDEBAR_MIN) sidebar.setCompact(true);
                else sidebar.setWidth(sidebar.width - 16);
              } else if (e.key === 'ArrowRight') {
                if (sidebar.compact) sidebar.setCompact(false);
                else sidebar.setWidth(sidebar.width + 16);
              } else return;
              e.preventDefault();
            }}
          />
        )}
      </aside>
      <main id="main" className={s.main} tabIndex={-1}>
        {children}
        <ToastRegion />
      </main>
      <Announcer />
    </div>
  );
}
