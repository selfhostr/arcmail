import { afterEach, expect, test, vi } from 'vitest';
import { t } from './strings.ts';

afterEach(() => vi.unstubAllGlobals());

test('le raccourci affiché est celui du clavier : ⌘ chez Apple, Ctrl ailleurs', () => {
  vi.stubGlobal('navigator', {
    userAgent: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) Version/18.0 Safari',
  });
  expect(t.shortcut).toBe('⌘ K');
  vi.stubGlobal('navigator', { userAgent: 'Mozilla/5.0 (X11; Linux x86_64) Firefox/140.0' });
  expect(t.shortcut).toBe('Ctrl K');
});
