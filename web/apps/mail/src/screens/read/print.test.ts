// @vitest-environment jsdom
import { describe, expect, it } from 'vitest';
import { personFull } from './format.ts';
import { fillBody, type PrintHeader, printDocument, splitRendered } from './print.ts';

const header: PrintHeader = {
  subject: 'Facture <b>',
  from: 'Alice <alice@example.com>',
  to: 'compta@example.com',
  cc: '',
  date: '1er janvier 2020',
  attachments: [],
};

describe('feuille imprimée', () => {
  it('ne laisse pas Firefox résoudre les liens du mail', () => {
    const doc = new DOMParser().parseFromString(printDocument('Titre', header), 'text/html');
    const meta = doc.querySelector('meta[http-equiv="x-dns-prefetch-control"]');
    expect(meta?.getAttribute('content')).toBe('off');
  });

  it('le style d’un mail reste dans son corps : les en-têtes ne changent pas', () => {
    const doc = new DOMParser().parseFromString(printDocument('Titre', header), 'text/html');
    fillBody(doc, { css: ['.head{display:none}'], html: '<p>un</p>' });
    const outside = [...doc.querySelectorAll('style')].map((el) => el.textContent).join('');
    expect(outside).not.toContain('display:none');
    expect(doc.querySelectorAll('.head')).toHaveLength(1);
    expect(doc.querySelector('h1')?.textContent).toBe('Facture <b>');
    const body = doc.querySelector('.mail')?.shadowRoot;
    expect(body?.querySelector('body > p')?.textContent).toBe('un');
    expect(body?.querySelector('style')?.textContent).toBe('.head{display:none}');
  });

  it('un mail tronqué le dit aussi sur le papier', () => {
    const page = (cut: string) =>
      new DOMParser().parseFromString(
        `<meta name="arcmail-truncated" content="${cut}"><p>x</p>`,
        'text/html',
      );
    expect(splitRendered(page('1')).truncated).toBe(true);
    expect(splitRendered(page('0')).truncated).toBe(false);
    expect(printDocument('T', { ...header, truncated: true })).toContain('imprimé en partie');
    expect(printDocument('T', header)).not.toContain('imprimé en partie');
  });

  it('la politique de la feuille ne répète aucune directive : le navigateur le signale en erreur', () => {
    const doc = new DOMParser().parseFromString(printDocument('Titre', header), 'text/html');
    const policy = doc.querySelector('meta[http-equiv]')?.getAttribute('content') ?? '';
    const names = policy.split(';').map((d) => d.trim().split(' ')[0]);
    expect(new Set(names).size).toBe(names.length);
  });

  // Firefox ne reconnaît pas `'self'` dans la feuille (`about:srcdoc`) : la police y serait refusée.
  it('la police est permise par son origine écrite en toutes lettres', () => {
    expect(printDocument('Titre', header)).toContain(`font-src 'self' ${window.location.origin};`);
  });

  it('un nom ne retourne pas l’adresse qui le suit', () => {
    expect(personFull({ name: 'Banque \u202e', address: 'a@mal.example' })).toBe('Banque <a@mal.example>');
  });
});
