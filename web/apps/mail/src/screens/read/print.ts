// « Imprimer » (repris de Plimail) : une feuille qui ne contient que le message, en-têtes puis corps, dans un
// cadre caché sans script. La CSP de la feuille interdit tout chargement : les images distantes n'y sont pas.
import { bodyUrl, fetchFile } from './api.ts';
import { isWebKit } from './engine.ts';
import { t } from './strings.ts';

export type PrintHeader = {
  subject: string;
  from: string;
  to: string;
  cc: string;
  date: string;
  attachments: string[];
  /** Le serveur n'a rendu qu'une partie du corps : le papier le dit, comme l'écran. */
  truncated?: boolean;
};

export const escapeHtml = (s: string): string => s.replace(/[&<>"']/g, (c) => `&#${c.charCodeAt(0)};`);

export const PRINT_CSS = `
@font-face { font-family: "Inter Variable"; font-weight: 100 900; src: url(/fonts/inter-latin-wght-normal.woff2) format("woff2") }
@page { size: A4; margin: 0 }
*, *::before, *::after { box-sizing: border-box }
html, body { margin: 0; padding: 0; background: #fff; color: #1f2329 }
body { -webkit-print-color-adjust: exact; print-color-adjust: exact }
table.paper { width: 100%; border-collapse: collapse; table-layout: fixed }
table.paper > thead > tr > td > .gap, table.paper > tfoot > tr > td > .gap { height: 16mm }
table.paper > tbody > tr > td { padding: 0 18mm; vertical-align: top }
table.paper td { overflow-wrap: anywhere }
.head { margin: 0 0 6mm; padding-bottom: 4mm; border-bottom: 0.3mm solid #9aa0a6; break-inside: avoid; font: 10pt/1.45 "Inter Variable", Inter, system-ui, sans-serif }
.head h1 { margin: 0 0 3mm; font-size: 15pt; line-height: 1.25; font-weight: 600 }
.head dl { display: grid; grid-template-columns: max-content 1fr; gap: 1mm 5mm; margin: 0 }
.head dt { color: #5f6368 }
.head dd { margin: 0 }
.head .cut { margin: 3mm 0 0; font-weight: 600 }
.clip { display: flow-root; overflow-x: visible; overflow-y: clip }
`;

/** Ce que le papier impose au corps d'un mail, après ses propres règles. */
const MAIL_CSS = `
body { font-size: 10.5pt; max-width: 100% }
img { max-width: 100% !important; height: auto !important; break-inside: avoid }
table { max-width: 100% !important }
pre { white-space: pre-wrap; overflow-wrap: anywhere }
a { color: inherit; text-decoration: underline }
`;

/** Un corps : ses feuilles de style, puis son contenu. */
export type MailBody = { css: string[]; html: string; truncated?: boolean };

/** Les règles et le corps d'une page rendue par le serveur. */
export function splitRendered(doc: Document): MailBody {
  const css = [...doc.querySelectorAll('style')].map((el) => el.textContent ?? '');
  const truncated = doc.querySelector('meta[name="arcmail-truncated"]')?.getAttribute('content') === '1';
  return { css: [...css, MAIL_CSS], html: doc.body?.innerHTML ?? '', truncated };
}

/**
 * Pose le corps dans son propre arbre : le style d'un mail ne peut ni cacher ni refaire les en-têtes. `html` et
 * `body` y sont de vrais éléments, pour que ses règles les trouvent.
 */
export function fillBody(doc: Document, mail: MailBody): void {
  const root = doc.createElement('html');
  const body = doc.createElement('body');
  body.innerHTML = mail.html;
  for (const css of mail.css) {
    const style = doc.createElement('style');
    style.textContent = css;
    root.append(style);
  }
  root.append(body);
  doc.querySelector('.mail')?.attachShadow({ mode: 'open' }).append(root);
}

function head(h: PrintHeader): string {
  const row = (label: string, value: string) =>
    value ? `<dt>${escapeHtml(label)}</dt><dd dir="auto">${escapeHtml(value)}</dd>` : '';
  const meta = [
    row(t.printFrom, h.from),
    row(t.printTo, h.to),
    row(t.cc, h.cc),
    row(t.printDate, h.date),
    row(t.printAttachments, h.attachments.join(', ')),
  ].join('');
  const cut = h.truncated ? `<p class="cut">${escapeHtml(t.printTruncated)}</p>` : '';
  return `<header class="head"><h1 dir="auto">${escapeHtml(h.subject)}</h1><dl>${meta}</dl>${cut}</header>`;
}

/** La feuille sans le corps : `fillBody` l'y met. */
export function printDocument(title: string, header: PrintHeader, origin = window.location.origin): string {
  // `clip` : une marge négative ne fait pas monter le corps sur les en-têtes.
  const body = `<section>${head(header)}<div class="clip"><div class="mail"></div></div></section>`;
  return [
    '<!doctype html><html lang="fr"><head><meta charset="utf-8">',
    // L'en-tête de la page ne vaut pas pour ce cadre : Firefox résoudrait chaque lien, et l'expéditeur le verrait.
    '<meta http-equiv="x-dns-prefetch-control" content="off">',
    `<meta http-equiv="Content-Security-Policy" content="default-src 'none'; script-src 'none'; font-src 'self' ${origin}; img-src data:; style-src 'unsafe-inline'; form-action 'none'; base-uri 'none'">`,
    `<title>${escapeHtml(title)}</title>`,
    `<style>${PRINT_CSS}</style>`,
    '</head><body>',
    '<table class="paper"><thead><tr><td><div class="gap"></div></td></tr></thead>',
    `<tbody><tr><td>${body}</td></tr></tbody>`,
    '<tfoot><tr><td><div class="gap"></div></td></tr></tfoot></table>',
    '</body></html>',
  ].join('');
}

/** Résout quand la fenêtre d'impression est fermée ; échoue si le corps ne peut pas être lu. */
export async function printMessage(
  title: string,
  tenant: string,
  message: number,
  header: PrintHeader,
): Promise<void> {
  const response = await fetchFile(bodyUrl(tenant, message, { theme: 'light' }));
  const mail = splitRendered(new DOMParser().parseFromString(await response.text(), 'text/html'));

  // Sous WebKit, la fin de l'impression n'est pas dite (voir plus bas) : la feuille d'avant est retirée ici.
  for (const old of document.querySelectorAll('iframe[data-print]')) old.remove();
  const frame = document.createElement('iframe');
  frame.setAttribute('aria-hidden', 'true');
  frame.dataset.print = '';
  frame.tabIndex = -1;
  // `allow-modals` pour l'appel à print(). Aucun script ne peut y tourner.
  frame.setAttribute('sandbox', 'allow-same-origin allow-modals');
  frame.style.cssText =
    'position:fixed;left:-10000px;top:0;width:210mm;height:297mm;border:0;visibility:hidden';
  frame.srcdoc = printDocument(title, { ...header, truncated: mail.truncated });
  const loaded = new Promise<void>((resolve) =>
    frame.addEventListener('load', () => resolve(), { once: true }),
  );
  document.body.append(frame);
  // Gardée quand la fenêtre d'impression peut encore la lire.
  let keep = false;
  try {
    await loaded;
    const win = frame.contentWindow;
    const doc = frame.contentDocument;
    if (!win || !doc) throw new Error('cadre d’impression absent');
    fillBody(doc, mail);
    const images = [...(doc.querySelector('.mail')?.shadowRoot?.querySelectorAll('img') ?? [])];
    // Une image illisible n'empêche pas d'imprimer.
    await Promise.all([doc.fonts.ready, ...images.map((img) => img.decode().catch(() => {}))]);
    // WebKit n'appelle aucun écouteur sur la fenêtre de ce cadre : `afterprint` n'arriverait jamais.
    if (isWebKit()) {
      keep = true;
      win.focus();
      win.print();
      return;
    }
    await new Promise<void>((resolve) => {
      win.addEventListener('afterprint', () => resolve(), { once: true });
      win.focus();
      win.print();
      setTimeout(resolve, 10 * 60_000);
    });
  } finally {
    if (!keep) frame.remove();
  }
}
