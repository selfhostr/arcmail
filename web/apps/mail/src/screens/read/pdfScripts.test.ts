// @vitest-environment node
import { deflateSync } from 'node:zlib';
import { expect, it } from 'vitest';
import { mayRunScript } from './pdfScripts.ts';

const pdf = (...objects: (string | Buffer)[]) =>
  new Uint8Array(Buffer.concat(['%PDF-1.7\n', ...objects, '\n%%EOF'].map((o) => Buffer.from(o as string))));
const packed = (content: string, dict = '/Type/ObjStm/N 1/First 4/Filter/FlateDecode') => {
  const data = deflateSync(content);
  return Buffer.concat([
    Buffer.from(`7 0 obj\n<<${dict}/Length ${data.length}>>stream\r\n`),
    data,
    Buffer.from('\nendstream endobj\n'),
  ]);
};
const ACTION = '1 0 <</S/JavaScript/JS(app.alert\\(1\\))>>';

it('trouve un script en clair, écrit autrement, ou dans un flux d’objets', async () => {
  expect(await mayRunScript(pdf('1 0 obj<</OpenAction<</S/JavaScript/JS(x)>>>>endobj'))).toBe(true);
  expect(await mayRunScript(pdf('1 0 obj<</OpenAction<</S/J#61vaScript/J#53 5 0 R>>>>endobj'))).toBe(true);
  expect(await mayRunScript(pdf(packed(ACTION)))).toBe(true);
  expect(await mayRunScript(pdf(packed(ACTION, '/#4e 1/Fi#72st 4/Filter[/FlateDecode]')))).toBe(true);
});

it('demande quand un flux d’objets ne se lit pas', async () => {
  expect(await mayRunScript(pdf(packed('x', '/N 1/First 4/Filter/LZWDecode')))).toBe(true);
  expect(await mayRunScript(pdf('7 0 obj<</N 1/First 4/Filter/FlateDecode>>stream\nabc\nendstream'))).toBe(
    true,
  );
  expect(await mayRunScript(pdf('7 0 obj<</N 1/First 4/Filter/FlateDecode>>stream\nabc'))).toBe(true);
});

it('laisse passer un document ordinaire', async () => {
  const page = packed('BT (facture /JS2) Tj ET', '/Filter/FlateDecode');
  expect(
    await mayRunScript(pdf('1 0 obj<</Type/Catalog/Names 3 0 R>>endobj', page, packed('1 0 <</Type/Page>>'))),
  ).toBe(false);
});
