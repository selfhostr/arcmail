// Le bas de la colonne de gauche : le profil et son menu, puis les icônes des sections.
import type { ReactNode } from 'react';
import { NavItem } from '../NavItem.tsx';
import { t } from '../strings.ts';
import s from './BottomBar.module.css';
import { type ProfileItem, ProfileMenu } from './ProfileMenu.tsx';

export type BarApp = { id: string; href: string; label: string; icon: ReactNode; active?: boolean };

export function BottomBar({
  name,
  items,
  apps = [],
  extra,
}: {
  name: string;
  items: readonly ProfileItem[];
  apps?: readonly BarApp[];
  /** Entre le profil et les sections (une cloche d'alertes). Le porter par un élément avec `data-bell`. */
  extra?: ReactNode;
}) {
  return (
    <div className={s.bar}>
      <div className={s.who}>
        <ProfileMenu name={name} items={items} />
      </div>
      {extra}
      {apps.length > 0 && (
        <nav aria-label={t.apps} className={s.apps} data-crowded={apps.length > 3 ? '' : undefined}>
          {apps.map((a) => (
            <NavItem
              key={a.id}
              variant="app"
              href={a.href}
              aria-label={a.label}
              icon={a.icon}
              isActive={a.active}
            />
          ))}
        </nav>
      )}
    </div>
  );
}
