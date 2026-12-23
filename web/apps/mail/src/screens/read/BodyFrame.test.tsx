// @vitest-environment jsdom
import { cleanup, render } from '@testing-library/react';
import { afterEach, describe, expect, it } from 'vitest';
import { BodyFrame, markLinks, readFacts, SANDBOX } from './BodyFrame.tsx';
import { clearMarks, markWords } from './findInDoc.ts';

afterEach(cleanup);

const parse = (html: string) => new DOMParser().parseFromString(html, 'text/html');

describe('cadre du corps', () => {
  it('n’autorise ni script, ni formulaire, ni fenêtre, ni navigation de la page', () => {
    const { container } = render(
      <BodyFrame
        src="/x"
        terms={[]}
        placeholder={null}
        onFacts={() => {}}
        onLinkHover={() => {}}
        onLinkOpen={() => {}}
      />,
    );
    const frame = container.querySelector('iframe');
    expect(frame?.getAttribute('sandbox')).toBe(SANDBOX);
    expect(SANDBOX).toBe('allow-same-origin');
  });

  it('marque les liens trompeurs et dit où mènent les autres', () => {
    const doc = parse(
      '<head></head><body><a id="a" href="https://mal.example.net/x" title="Sûr">www.banque.example.com</a><a id="b" href="https://ok.example.com/">ici</a><a id="c" href="javascript:alert(1)" title="x">js</a></body>',
    );
    markLinks(doc);
    expect(doc.getElementById('a')?.getAttribute('data-arcmail-link')).toBe('suspect');
    expect(doc.getElementById('a')?.title).toContain('mal.example.net');
    expect(doc.getElementById('b')?.title).toBe('https://ok.example.com/');
    expect(doc.getElementById('c')?.hasAttribute('title')).toBe(false);
  });

  it('ne lit les faits que dans les meta de l’en-tête', () => {
    expect(readFacts(parse('<body><meta name="arcmail-remote-images" content="9">{}</body>'))).toBeNull();
    expect(
      readFacts(
        parse(
          '<head><meta name="arcmail-remote-images" content="2"><meta name="arcmail-truncated" content="1"></head><body></body>',
        ),
      ),
    ).toEqual({ remoteImages: 2, lightOnly: false, truncated: true });
  });

  it('retire les marques en remettant le texte comme avant', () => {
    const doc = parse('<body><p>La facture, la <b>Facture</b></p></body>');
    const before = doc.body.innerHTML;
    expect(markWords(doc, ['facture'], 'find')).toHaveLength(2);
    clearMarks(doc, 'find');
    expect(doc.body.innerHTML).toBe(before);
  });
});
