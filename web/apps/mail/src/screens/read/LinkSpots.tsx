// Sous WebKit, les clics dans le corps d'un mail n'arrivent pas à la page (voir `engine.ts`). Plutôt que de
// permettre les scripts dans le cadre, la page pose sur chaque lien un bouton transparent à elle : mêmes
// avertissements, même adresse au survol, et le texte hors des liens reste sélectionnable.
import type { LinkInfo } from './links.ts';
import s from './ReadingPane.module.css';

/** Un mail n'en a pas davantage ; au-delà, les liens ne répondent pas. */
const MAX_SPOTS = 2000;

export type Spot = {
  key: string;
  link: LinkInfo;
  title: string;
  label: string;
  /** Le premier rectangle d'un lien : le seul que le clavier atteint. */
  first: boolean;
  left: number;
  top: number;
  width: number;
  height: number;
};

/**
 * Les rectangles cliquables, lus sur le document du cadre. Le cadre a toute la hauteur et la largeur de son
 * contenu : ses coordonnées sont celles de la couche posée dessus.
 */
export function linkSpots(doc: Document, infoOf: (a: Element) => LinkInfo | null): Spot[] {
  const spots: Spot[] = [];
  const anchors = Array.from(Document.prototype.querySelectorAll.call(doc, 'a') as NodeListOf<Element>);
  for (const [n, a] of anchors.entries()) {
    const link = infoOf(a);
    if (!link) continue;
    // Le clavier passe par les boutons : un lien du cadre n'y répondrait pas.
    a.setAttribute('tabindex', '-1');
    let first = true;
    // Une image en bloc dépasse la ligne de son lien.
    const boxes = [a, ...a.querySelectorAll('*')].flatMap((e) => Array.from(e.getClientRects()));
    const kept: DOMRect[] = [];
    for (const r of boxes) {
      if (spots.length >= MAX_SPOTS) return spots;
      if (r.width < 1 || r.height < 1) continue;
      if (kept.some((k) => r.left >= k.left && r.right <= k.right && r.top >= k.top && r.bottom <= k.bottom))
        continue;
      // Caché, rogné ou recouvert : comme dans le navigateur, ce qu'on ne peut pas cliquer ne l'est pas.
      const hit = doc.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2);
      if (!hit || !a.contains(hit)) continue;
      kept.push(r);
      spots.push({
        key: `${n}-${kept.length}`,
        link,
        title: a.getAttribute('title') ?? link.href,
        label: a.textContent?.trim() || a.querySelector('img[alt]')?.getAttribute('alt') || link.href,
        first,
        left: r.left,
        top: r.top,
        width: r.width,
        height: r.height,
      });
      first = false;
    }
  }
  return spots;
}

export function LinkSpots({
  spots,
  onHover,
  onOpen,
}: {
  spots: readonly Spot[];
  onHover: (link: LinkInfo | null) => void;
  onOpen: (link: LinkInfo) => void;
}) {
  return spots.map(({ key, link, title, label, first, ...box }) => (
    <button
      key={key}
      type="button"
      className={s.linkSpot}
      style={box}
      title={title}
      aria-label={label}
      aria-hidden={first ? undefined : true}
      tabIndex={first ? 0 : -1}
      onClick={() => onOpen(link)}
      onAuxClick={(e) => e.button === 1 && onOpen(link)}
      onMouseEnter={() => onHover(link)}
      onMouseLeave={() => onHover(null)}
      onFocus={() => onHover(link)}
      onBlur={() => onHover(null)}
    />
  ));
}
