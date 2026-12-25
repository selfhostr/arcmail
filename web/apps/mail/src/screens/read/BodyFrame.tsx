// Le seul endroit où le corps d'un mail s'affiche (repris de Plimail) : la route `render` du serveur dans un
// cadre `sandbox`. Jamais `allow-scripts`, ni formulaires, ni navigation de la page, ni fenêtres : rien dans le
// mail ne s'exécute. `allow-same-origin` sert à cette page seule, pour mesurer la hauteur, intercepter les liens
// et surligner.
import { type ReactNode, useEffect, useEffectEvent, useRef, useState } from 'react';
import { isFirefox, isWebKit } from './engine.ts';
import { markWords } from './findInDoc.ts';
import { LinkSpots, linkSpots, type Spot } from './LinkSpots.tsx';
import { analyzeLink, type LinkInfo } from './links.ts';
import s from './ReadingPane.module.css';
import { t } from './strings.ts';

export const SANDBOX = 'allow-same-origin';

/** Ce que le serveur dit de la page rendue (`<meta name="arcmail-…">`). */
export type BodyFacts = { remoteImages: number; lightOnly: boolean; truncated: boolean };

/** Un mail avec des hauteurs en `vh` grandirait sans fin avec son cadre. */
const MAX_HEIGHT = 200_000;
const MAX_GROWTHS = 40;

export function openLink(link: LinkInfo) {
  window.open(link.href, '_blank', 'noopener,noreferrer');
}

type Anchor = Element & { getAttribute(name: string): string | null };

/** Le lien sous un évènement : `a` ou `area`, et le `xlink:href` d'un dessin. */
function anchorAt(target: EventTarget | null): Anchor | null {
  return ((target as Element | null)?.closest?.('a, area') as Anchor | null | undefined) ?? null;
}

/** L'adresse d'un lien que le navigateur ne doit pas connaître (Firefox). Aucun mail ne peut porter cet attribut. */
const KEPT = 'data-arcmail-href';

const hrefOf = (a: Anchor) =>
  Element.prototype.getAttribute.call(a, KEPT) ??
  Element.prototype.getAttribute.call(a, 'href') ??
  Element.prototype.getAttribute.call(a, 'xlink:href');

/** Lu sur l'adresse et le texte seulement. `null` : un lien qu'on n'ouvre pas. */
function infoOf(a: Anchor): LinkInfo | null {
  const href = hrefOf(a)?.trim();
  if (!href || href.startsWith('#')) return null;
  const text = a.textContent?.trim() || a.querySelector('img[alt]')?.getAttribute('alt') || '';
  // L'adresse telle qu'écrite : un lien relatif n'a pas de sens dans un mail.
  const info = analyzeLink(href, text);
  // Un mail n'a rien à faire dans l'interface elle-même (route de l'API, déconnexion…).
  if (info && info.scheme !== 'mailto' && new URL(info.href).origin === window.location.origin) return null;
  return info;
}

const WARNING_ICON = `data:image/svg+xml,${encodeURIComponent(
  '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#c27a00" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><path d="M10.3 3.9 1.8 18a2 2 0 0 0 1.7 3h17a2 2 0 0 0 1.7-3L13.7 3.9a2 2 0 0 0-3.4 0z"/><path d="M12 9v4"/><path d="M12 17h.01"/></svg>',
)}`;
const FRAME_CSS = `html,body{height:auto!important}img{max-width:100%!important;height:auto!important}table{max-width:100%!important}
a[data-arcmail-link="suspect"]::after{content:""!important;display:inline-block!important;width:.95em;height:.95em;margin-left:.2em;vertical-align:-.12em;background:url("${WARNING_ICON}") no-repeat center/contain!important}`;

/** Avant les règles du mail, et sans poids : un lien sans adresse garde son allure, sauf si le mail en décide. */
const KEPT_CSS = `:where(a[${KEPT}]){text-decoration:underline;cursor:pointer}`;

/** Retire l'adresse au navigateur : le lien reste un lien, au clavier et pour un lecteur d'écran. */
function keepHref(a: Anchor) {
  const href = Element.prototype.getAttribute.call(a, 'href');
  if (href === null || href.trim().startsWith('#')) return;
  const set = Element.prototype.setAttribute;
  set.call(a, KEPT, href);
  set.call(a, 'role', 'link');
  set.call(a, 'tabindex', '0');
  Element.prototype.removeAttribute.call(a, 'href');
}

const styled = new WeakSet<Document>();

/** Chaque lien dit dans son info-bulle où il mène, et un lien trompeur porte un triangle. */
export function markLinks(doc: Document) {
  const set = Element.prototype.setAttribute;
  for (const a of Array.from(Document.prototype.querySelectorAll.call(doc, 'a, area')) as Anchor[]) {
    if (hrefOf(a)?.startsWith('#')) continue;
    if (isFirefox()) keepHref(a);
    const info = infoOf(a);
    Element.prototype.removeAttribute.call(a, 'data-arcmail-link');
    if (!info) {
      Element.prototype.removeAttribute.call(a, 'title');
    } else if (info.reasons.length > 0) {
      set.call(a, 'data-arcmail-link', 'suspect');
      set.call(a, 'title', t.linkLeadsTo(info.displayHost));
    } else {
      set.call(a, 'title', info.href);
    }
  }
  const root = Document.prototype.querySelector.call(doc, 'head');
  if (!root || styled.has(doc)) return;
  styled.add(doc);
  const style = Document.prototype.createElement.call(doc, 'style');
  style.textContent = FRAME_CSS;
  Node.prototype.appendChild.call(root, style);
  if (!isFirefox()) return;
  const first = Document.prototype.createElement.call(doc, 'style');
  first.textContent = KEPT_CSS;
  Node.prototype.insertBefore.call(root, first, root.firstChild);
}

/** Les `<meta>` de l'en-tête de la page. `null` : ce n'est pas une page rendue (une erreur du serveur). */
export function readFacts(doc: Document): BodyFacts | null {
  const meta = (name: string) =>
    Document.prototype.querySelector
      .call(doc, `head > meta[name="arcmail-${name}"]`)
      ?.getAttribute('content');
  const images = meta('remote-images');
  if (images === undefined || images === null) return null;
  return {
    remoteImages: Number(images) || 0,
    lightOnly: meta('light-only') === '1',
    truncated: meta('truncated') === '1',
  };
}

function errorCode(doc: Document): string | null {
  try {
    return (JSON.parse(doc.body.textContent ?? '') as { error?: { code?: string } }).error?.code ?? null;
  } catch {
    return null;
  }
}

/** Monté avec une `key` par message, thème et images : un autre corps part d'un cadre neuf. */
export function BodyFrame({
  src,
  terms,
  placeholder,
  onFacts,
  onLinkHover,
  onLinkOpen,
}: {
  src: string;
  /** Mots à surligner. */
  terms: readonly string[];
  /** Montré tant que le corps n'est pas mesuré. */
  placeholder: ReactNode;
  onFacts: (facts: BodyFacts) => void;
  onLinkHover: (link: LinkInfo | null) => void;
  onLinkOpen: (link: LinkInfo) => void;
}) {
  const ref = useRef<HTMLIFrameElement>(null);
  const [height, setHeight] = useState<number | null>(null);
  const [error, setError] = useState<string | null>(null);
  const cleanup = useRef<(() => void) | null>(null);
  const armed = useRef<Document | null>(null);
  const hover = useEffectEvent(onLinkHover);
  const open = useEffectEvent(onLinkOpen);
  const loadedFacts = useEffectEvent(onFacts);
  const words = terms.join('\n');
  const spotted = isWebKit();
  const [spots, setSpots] = useState<Spot[]>([]);
  /** Avance à chaque mesure : les liens ont pu bouger sans que la hauteur change. */
  const [layout, setLayout] = useState(0);
  /** La largeur d'un mail qui déborde (WebKit) : la couche des liens défile avec lui, pas lui seul. */
  const [width, setWidth] = useState<number | null>(null);

  /** Pose les écouteurs sur le document du cadre, une fois par document. */
  const arm = useEffectEvent((doc: Document) => {
    // WebKit n'appellerait aucun de ces écouteurs, et le dirait en erreur à chaque évènement.
    if (spotted || armed.current === doc) return;
    cleanup.current?.();
    armed.current = doc;
    const onClick = (e: MouseEvent) => {
      const a = anchorAt(e.target);
      if (!a) return;
      // Tout lien est retenu, même celui qu'on n'ouvre pas : le cadre ne navigue jamais.
      e.preventDefault();
      const info = infoOf(a);
      if (info && (e.button === 0 || e.button === 1)) open(info);
    };
    const onOver = (e: Event) => {
      const a = anchorAt(e.target);
      const info = a && infoOf(a);
      if (info) hover(info);
    };
    const onOut = (e: Event) => {
      const from = anchorAt(e.target);
      if (from && from !== anchorAt((e as MouseEvent).relatedTarget)) hover(null);
    };
    // Les raccourcis marchent aussi quand le clavier est dans le corps.
    const onKey = (e: KeyboardEvent) => {
      // Sans adresse, un lien ne répond plus de lui-même à Entrée.
      const a = e.key === 'Enter' ? anchorAt(e.target) : null;
      const info = a && Element.prototype.hasAttribute.call(a, KEPT) ? infoOf(a) : null;
      if (info) {
        e.preventDefault();
        open(info);
        return;
      }
      const { key, code, ctrlKey, metaKey, altKey, shiftKey, repeat } = e;
      const copy = new KeyboardEvent('keydown', {
        ...{ key, code, ctrlKey, metaKey, altKey, shiftKey, repeat },
        bubbles: true,
        cancelable: true,
      });
      document.dispatchEvent(copy);
      if (copy.defaultPrevented) e.preventDefault();
    };
    // Clic droit : l'adresse revient le temps du menu, pour « Copier le lien ».
    let shown: Anchor | null = null;
    const onDown = (e: Event) => {
      const a = (e as MouseEvent).button === 2 ? anchorAt(e.target) : null;
      const href = a && Element.prototype.getAttribute.call(a, KEPT);
      if (!a || href === null) return;
      Element.prototype.setAttribute.call(a, 'href', href);
      shown = a;
    };
    const onLeave = () => {
      if (shown) Element.prototype.removeAttribute.call(shown, 'href');
      shown = null;
    };
    const onSubmit = (e: Event) => e.preventDefault();
    const listeners: [string, EventListener][] = [
      ['click', onClick as EventListener],
      ['auxclick', ((e: MouseEvent) => e.button === 1 && onClick(e)) as EventListener],
      ['keydown', onKey as EventListener],
      ['submit', onSubmit],
      ['mousedown', onDown],
      ['mouseout', onLeave],
      ['mouseover', onOver],
      ['focusin', onOver],
      ['mouseout', onOut],
      ['focusout', onOut],
    ];
    for (const [type, fn] of listeners) EventTarget.prototype.addEventListener.call(doc, type, fn);
    cleanup.current = () => {
      for (const [type, fn] of listeners) EventTarget.prototype.removeEventListener.call(doc, type, fn);
      hover(null);
    };
  });

  const measure = useEffectEvent(() => {
    const doc = ref.current?.contentDocument;
    const root = doc?.documentElement;
    if (!root) return;
    const h = Math.max(root.getBoundingClientRect().height, doc.body?.scrollHeight ?? 0);
    setHeight(Math.min(MAX_HEIGHT, Math.ceil(h)));
    if (!spotted) return;
    if (root.scrollWidth > root.clientWidth) setWidth(root.scrollWidth);
    setLayout((n) => n + 1);
  });

  // La nouvelle taille du cadre n'atteint son document qu'une fois la page remise en forme : avant, rien n'y est
  // à toucher. C'est le cadre lui-même, vu de la page, qui le dit.
  useEffect(() => {
    const frame = ref.current;
    if (!spotted || !frame || typeof ResizeObserver === 'undefined') return;
    const resized = new ResizeObserver(() => setLayout((n) => n + 1));
    resized.observe(frame);
    return () => resized.disconnect();
  }, [spotted]);

  // biome-ignore lint/correctness/useExhaustiveDependencies: la mise en page est le déclencheur
  useEffect(() => {
    if (!spotted || height === null) return;
    const next = requestAnimationFrame(() => {
      const doc = ref.current?.contentDocument;
      if (doc?.body && readFacts(doc)) setSpots(linkSpots(doc, (a) => infoOf(a as Anchor)));
    });
    return () => cancelAnimationFrame(next);
  }, [layout, height, width, words]);

  const observer = useRef<ResizeObserver | null>(null);
  const settle = useEffectEvent((doc: Document) => {
    arm(doc);
    const facts = readFacts(doc);
    if (!facts) return;
    markLinks(doc);
    markWords(doc, terms, 'term');
    loadedFacts(facts);
    measure();
    const view = doc.defaultView;
    observer.current?.disconnect();
    if (view && 'ResizeObserver' in view) {
      let growths = 0;
      observer.current = new view.ResizeObserver(() => {
        growths += 1;
        if (growths > MAX_GROWTHS) observer.current?.disconnect();
        else measure();
      });
      observer.current.observe(doc.documentElement);
      if (doc.body) observer.current.observe(doc.body);
    }
  });

  // Le corps remplace le premier document du cadre bien avant `load` (une image lente peut le retenir) : il est
  // armé et montré dès qu'il est lu.
  useEffect(() => {
    let timer: ReturnType<typeof setInterval> | null = setInterval(() => {
      const doc = ref.current?.contentDocument;
      if (!doc) return;
      arm(doc);
      if (doc.URL !== 'about:blank' && doc.readyState !== 'loading' && timer) {
        clearInterval(timer);
        timer = null;
        settle(doc);
      }
    }, 16);
    return () => {
      if (timer) clearInterval(timer);
      observer.current?.disconnect();
      cleanup.current?.();
    };
  }, []);

  // biome-ignore lint/correctness/useExhaustiveDependencies: les mots sont le déclencheur
  useEffect(() => {
    const doc = ref.current?.contentDocument;
    if (doc?.body && readFacts(doc)) markWords(doc, terms, 'term');
  }, [words]);

  const onLoad = () => {
    const doc = ref.current?.contentDocument;
    if (!doc?.documentElement) {
      setError(t.bodyError);
      return;
    }
    if (doc.URL === 'about:blank') return;
    if (!readFacts(doc)) {
      setError(errorCode(doc) === 'damaged' ? t.bodyDamaged : t.bodyError);
      return;
    }
    settle(doc);
  };

  const frame = (
    <iframe
      ref={ref}
      className={s.frame}
      title={t.body}
      src={src}
      sandbox={SANDBOX}
      referrerPolicy="no-referrer"
      hidden={!!error}
      style={
        height === null ? { height: 0, pointerEvents: 'none' } : { height, ...(width ? { width } : null) }
      }
      onLoad={onLoad}
    />
  );

  return (
    <>
      {error ? (
        <p role="alert" className={s.error}>
          {error}
        </p>
      ) : height === null ? (
        placeholder
      ) : null}
      {spotted ? (
        <div className={s.linked} hidden={!!error}>
          {frame}
          <LinkSpots spots={spots} onHover={onLinkHover} onOpen={onLinkOpen} />
        </div>
      ) : (
        frame
      )}
    </>
  );
}
