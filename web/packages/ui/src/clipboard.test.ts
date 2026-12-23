import { afterEach, expect, test, vi } from 'vitest';
import { copyText } from './clipboard.ts';

afterEach(() => {
  vi.unstubAllGlobals();
  Reflect.deleteProperty(document, 'execCommand');
});

/** `execCommand('copy')` comme un navigateur : l'évènement `copy` porte le presse-papiers. */
function browser(accepts: boolean) {
  const data: string[] = [];
  document.execCommand = () => {
    if (!accepts) return false;
    const event = new Event('copy', { cancelable: true });
    Object.assign(event, { clipboardData: { setData: (_type: string, value: string) => data.push(value) } });
    document.body.dispatchEvent(event);
    return true;
  };
  return data;
}

test('sans `navigator.clipboard` (http par une adresse du réseau) : la sélection copie', async () => {
  vi.stubGlobal('navigator', {});
  const data = browser(true);
  await expect(copyText('jeton-secret')).resolves.toBe(true);
  expect(data).toEqual(['jeton-secret']);
  expect(document.body.textContent).toBe('');
});

test('les deux refusent : la copie se dit manquée', async () => {
  vi.stubGlobal('navigator', { clipboard: { writeText: () => Promise.reject(new Error('refusé')) } });
  browser(false);
  await expect(copyText('x')).resolves.toBe(false);
});

test('en https : le presse-papiers du navigateur, sans sélection', async () => {
  const writeText = vi.fn(async () => {});
  vi.stubGlobal('navigator', { clipboard: { writeText } });
  await expect(copyText('y')).resolves.toBe(true);
  expect(writeText).toHaveBeenCalledWith('y');
});
