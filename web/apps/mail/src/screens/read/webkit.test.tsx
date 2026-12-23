// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from 'vitest';
import { linkSpots } from './LinkSpots.tsx';
import { printMessage } from './print.ts';

vi.mock('./api.ts', () => ({
  bodyUrl: () => '/corps',
  fetchFile: async () => new Response('<body><p>un</p></body>'),
}));

afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  document.body.innerHTML = '';
});

const rect = (left: number, top: number, width: number, height: number) =>
  ({ left, top, width, height, right: left + width, bottom: top + height }) as DOMRect;

describe('liens sous WebKit', () => {
  it('un bouton par rectangle visible d’un lien qu’on ouvre ; le caché et le recouvert n’en ont pas', () => {
    const doc = new DOMParser().parseFromString(
      '<body><a id="a" title="vers a"><img alt="logo"></a><a id="b">masqué</a><a id="c">non</a></body>',
      'text/html',
    );
    const [a, b, c] = [...doc.querySelectorAll('a')] as unknown as [Element, Element, Element];
    const image = a.querySelector('img') as Element;
    // La ligne du lien, puis son image qui la dépasse.
    a.getClientRects = () => [rect(10, 40, 100, 10)] as unknown as DOMRectList;
    image.getClientRects = () => [rect(10, 0, 100, 50)] as unknown as DOMRectList;
    b.getClientRects = () => [rect(0, 100, 50, 10)] as unknown as DOMRectList;
    c.getClientRects = () => [rect(0, 200, 50, 10)] as unknown as DOMRectList;
    doc.elementFromPoint = (_x, y) => (y < 60 ? image : y < 150 ? doc.body : c);
    const link = { href: 'https://a.test/' } as never;
    const spots = linkSpots(doc, (e) => (e === c ? null : link));
    expect(spots.map((s) => [s.title, s.label, s.top, s.first])).toEqual([
      ['vers a', 'logo', 40, true],
      ['vers a', 'logo', 0, false],
    ]);
    expect(a.getAttribute('tabindex')).toBe('-1');
    expect(b.getAttribute('tabindex')).toBe('-1');
  });
});

describe('impression sous WebKit', () => {
  it('n’attend pas `afterprint`, qui n’arrive pas, et retire la feuille à l’impression suivante', async () => {
    vi.stubGlobal('navigator', { vendor: 'Apple Computer, Inc.', userAgent: 'Version/18.0 Safari/605.1.15' });
    const print = vi.fn();
    vi.spyOn(HTMLIFrameElement.prototype, 'contentWindow', 'get').mockReturnValue({
      print,
      focus: () => {},
      addEventListener: () => {},
    } as unknown as Window);
    vi.spyOn(HTMLIFrameElement.prototype, 'contentDocument', 'get').mockImplementation(() => {
      const doc = new DOMParser().parseFromString('<div class="mail"></div>', 'text/html');
      Object.defineProperty(doc, 'fonts', { value: { ready: Promise.resolve() } });
      return doc;
    });
    const header = { subject: 's', from: 'f', to: 't', cc: '', date: 'd', attachments: [] };
    const run = async () => {
      const done = printMessage('titre', 'client', 1, header);
      await vi.waitFor(() => expect(document.querySelector('iframe[data-print]')).toBeTruthy());
      document.querySelector('iframe[data-print]:last-of-type')?.dispatchEvent(new Event('load'));
      await done;
    };
    await run();
    await run();
    expect(print).toHaveBeenCalledTimes(2);
    expect(document.querySelectorAll('iframe[data-print]')).toHaveLength(1);
  });
});
