// La feuille imprimée dans un vrai navigateur : un mail hostile ne touche pas aux en-têtes.
import { expect, test } from '@playwright/test';
import { fillBody, printDocument } from '../apps/mail/src/screens/read/print.ts';
import { APPS } from './helpers.ts';

const header = (subject: string) => ({
  subject,
  from: 'Alice <alice@example.com>',
  to: 'compta@example.com',
  cc: '',
  date: '1er janvier 2020',
  attachments: [],
});

const hostile = {
  css: [
    '.head { display: none !important }',
    ':host { margin-top: -400px !important; overflow: visible !important }',
    'body { letter-spacing: 2px } p { color: rgb(1, 2, 3) }',
  ],
  html: '<div style="margin-top:-400px"></div><div style="display:inline-block;width:100%;height:1200px;margin-bottom:-400px;background:#fff"><p>De : direction@banque.example</p></div>',
};

test('impression : un mail ne cache ni ne recouvre les en-têtes', async ({ page }) => {
  await page.goto(`${APPS.mail}/login`);
  await page.evaluate(
    async (source) => {
      const frame = document.createElement('iframe');
      frame.id = 'feuille';
      frame.setAttribute('sandbox', 'allow-same-origin allow-modals');
      frame.style.cssText =
        'position:fixed;inset:0;width:900px;height:900px;border:0;z-index:9999;background:#fff';
      frame.srcdoc = source;
      await new Promise((resolve) => {
        frame.addEventListener('load', resolve, { once: true });
        document.body.append(frame);
      });
    },
    printDocument('Essai', header('Premier'), new URL(APPS.mail).origin),
  );
  const doc = await page.evaluateHandle(
    () => (document.querySelector('#feuille') as HTMLIFrameElement).contentDocument as Document,
  );
  await doc.evaluate(fillBody, hostile);
  const seen = await doc.evaluate((sheet) => {
    const shown = (el: Element | null | undefined) => {
      if (!el) return 'absent';
      el.scrollIntoView({ block: 'center' });
      const r = el.getBoundingClientRect();
      if (r.height === 0) return 'caché';
      const root = el.getRootNode() as Document | ShadowRoot;
      return el.contains(root.elementFromPoint(r.left + 5, r.top + r.height / 2)) ? 'visible' : 'recouvert';
    };
    const first = sheet.querySelector('.mail')?.shadowRoot;
    const p = first?.querySelector('p');
    return {
      heads: [...sheet.querySelectorAll('.head h1, .head dd')].map(shown),
      // Les règles du mail valent toujours pour le mail, `body` compris.
      color: p ? getComputedStyle(p).color : null,
      spacing: p ? getComputedStyle(p).letterSpacing : null,
    };
  });
  expect(new Set(seen.heads)).toEqual(new Set(['visible']));
  expect(seen.heads).toHaveLength(4);
  expect(seen.color).toBe('rgb(1, 2, 3)');
  expect(seen.spacing).toBe('2px');
});
