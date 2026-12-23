// Le cadre d'une page d'administration : l'en-tête des Réglages (titre à gauche, actions à droite), puis les
// groupes, sur toute la largeur.
import type { ReactNode } from 'react';
import s from './Page.module.css';

export function Page({
  title,
  lead,
  sub,
  actions,
  children,
}: {
  title: string;
  /** Avant le titre : le retour à la liste. */
  lead?: ReactNode;
  /** Après le titre, en gris : une donnée (une adresse), jamais une explication. */
  sub?: string;
  actions?: ReactNode;
  children: ReactNode;
}) {
  return (
    <>
      <header className={s.head}>
        <div className={s.heading}>
          {lead}
          <h1 className={s.title}>{title}</h1>
          {sub && <span className={s.sub}>{sub}</span>}
        </div>
        {actions && <div className={s.actions}>{actions}</div>}
      </header>
      <div className={s.scroll}>{children}</div>
    </>
  );
}
