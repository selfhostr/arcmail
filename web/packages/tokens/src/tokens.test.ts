import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';
import { contrast } from './contrast.ts';
import { type ColorToken, color, colorLight, cssVar, renderCss } from './tokens.ts';

const themes = { dark: color, light: colorLight } as const;

type Pair = [fg: ColorToken, bg: ColorToken];

// Every text-on-ground pair the mockups use. Body text needs 4.5:1 (WCAG AA), ink-3 included: it is the floor.
const textPairs: Pair[] = [
  ['ink', 'canvas'],
  ['ink', 'surface'],
  ['ink', 'surfaceRaised'],
  ['ink', 'surface2'],
  ['ink', 'line'],
  ['ink', 'lineStrong'],
  ['ink', 'selected'],
  ['inkBody', 'canvas'],
  ['inkSoft', 'canvas'],
  ['inkSoft', 'selected'],
  ['ink2', 'canvas'],
  ['ink2', 'surface'],
  ['ink2', 'surfaceRaised'],
  ['ink2', 'surface2'],
  ['ink2', 'line'],
  ['ink2', 'selected'],
  ['ink3', 'canvas'],
  ['ink3', 'surface'],
  ['ink3', 'surface2'],
  ['onPrimary', 'primary'],
  ['warningInk', 'canvas'],
];

// Non-text UI that must be seen (WCAG 1.4.11): 3:1.
const uiPairs: Pair[] = [
  ['primary', 'canvas'],
  ['ink', 'canvas'], // focus ring
  ['signal', 'canvas'],
  ['advisory', 'canvas'],
  ['warning', 'canvas'],
  ['info', 'canvas'],
];

describe('contrast', () => {
  it('matches known WCAG values', () => {
    expect(contrast('#000000', '#ffffff')).toBeCloseTo(21, 5);
    expect(contrast('#777777', '#ffffff')).toBeCloseTo(4.48, 2);
  });

  for (const [name, palette] of Object.entries(themes)) {
    describe(`${name} theme`, () => {
      it.each(textPairs)('text %s on %s is at least 4.5:1', (fg, bg) => {
        expect(contrast(palette[fg], palette[bg])).toBeGreaterThanOrEqual(4.5);
      });

      it.each(uiPairs)('UI %s on %s is at least 3:1', (fg, bg) => {
        expect(contrast(palette[fg], palette[bg])).toBeGreaterThanOrEqual(3);
      });
    });
  }

  it('ink-3 on the active-item ground is below 4.5:1 in the dark theme, so it is not in the text pairs', () => {
    expect(contrast(color.ink3, color.line)).toBeLessThan(4.5);
  });

  it('the light palette has no tint: every ground and ink is a pure grey', () => {
    for (const k of Object.keys(color) as ColorToken[]) {
      if (['signal', 'advisory', 'warning', 'warningInk', 'info'].includes(k)) continue;
      const hex = colorLight[k].slice(1);
      expect(hex.slice(0, 2) === hex.slice(2, 4) && hex.slice(2, 4) === hex.slice(4, 6), k).toBe(true);
    }
  });
});

describe('tokens.css', () => {
  it('is the generated file', () => {
    expect(readFileSync(new URL('./tokens.css', import.meta.url), 'utf8')).toBe(renderCss());
  });

  it('names the variables of guidelines §3.1', () => {
    expect(cssVar('color', 'canvas')).toBe('--c-canvas');
    expect(cssVar('color', 'ink2')).toBe('--c-ink-2');
    expect(cssVar('color', 'surface2')).toBe('--c-surface-2');
    expect(cssVar('color', 'lineStrong')).toBe('--c-line-strong');
    expect(cssVar('space', '8')).toBe('--space-8');
    expect(cssVar('size', 'primaryButton')).toBe('--size-primary-button');
    expect(renderCss()).toContain('--c-on-primary: #07080a;');
  });

  it('has a light block for data-theme=light and one for system under prefers-color-scheme', () => {
    const css = renderCss();
    expect(css).toContain(':root[data-theme="light"] {');
    expect(css).toMatch(/@media \(prefers-color-scheme: light\) \{\n {2}:root\[data-theme="system"\] \{/);
    expect(css.match(/--c-on-primary: #fcfcfc;/g)).toHaveLength(3);
  });

  it('has a scoped block per scheme, with the same variables as the themes', () => {
    const css = renderCss();
    const block = (scheme: string) => css.split(`[data-scheme="${scheme}"] {`)[1]?.split('}')[0] ?? '';
    expect(block('dark')).toContain('--c-canvas: #07080a;');
    expect(block('dark')).toContain('color-scheme: dark;');
    expect(block('light')).toContain('--c-canvas: #fcfcfc;');
    expect(block('light')).toContain('color-scheme: light;');
    expect(block('dark').match(/--/g)?.length).toBe(block('light').match(/--/g)?.length);
  });
});
