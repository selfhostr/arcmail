// Design tokens of the web app, read off the validated mockups in `apps/web/e2e/mockups/` (dark theme). Where the
// mockups and the selfhostr guidelines (§3.1) disagree, the mockups win; the shared names come from §3.1.
// `tokens.css` is generated from this file (`pnpm --filter @arcmail/tokens gen`) and a test keeps them equal.

export const color = {
  /** Page ground. */
  canvas: '#07080a',
  canvasDeep: '#050607',
  /** "À venir" block, cards. */
  surface: '#0b0d10',
  /** Side panels laid over the page (settings panel). */
  surfaceRaised: '#0d0f12',
  /** Search field, attachment chips. */
  surface2: '#111419',
  /** Hairlines, and the background of the active item in a list of links. */
  line: '#16191e',
  /** Secondary button borders, avatar ground. */
  lineStrong: '#23272e',
  /** Selected mail row and its inset border. */
  selected: '#1d2128',
  selectedLine: '#2c3340',
  /** Thread connector arrows. */
  connector: '#4b5563',
  ink: '#eceef1',
  /** Link hover. */
  inkBright: '#ffffff',
  /** Message body text. */
  inkBody: '#d4d7dc',
  /** Subject line in the mail list. */
  inkSoft: '#c9cdd3',
  /** Secondary text, idle icons, counts. */
  ink2: '#8a919c',
  /** Labels, chevrons, placeholders. The contrast floor: nothing that matters. */
  ink3: '#7a818c',
  primary: '#eceef1',
  onPrimary: '#07080a',
  signal: '#2fd17c',
  advisory: '#f2b033',
  warning: '#ff5c5c',
  warningInk: '#ff8a8a',
  info: '#7da9ff',
} as const;

/**
 * The light palette: the same names as `color`, so a screen never knows which theme it is in. The spirit of
 * the dark mockups carried over: a near-white neutral ground (not cream), near-black text, greys without a
 * tint, and the accent in the text colour (black here as white there). No brand colour. The state colours
 * are darkened so they hold 3:1 on the light ground (their dark values would not).
 */
export const colorLight: Record<keyof typeof color, string> = {
  canvas: '#fcfcfc',
  canvasDeep: '#f7f7f7',
  surface: '#f6f6f6',
  surfaceRaised: '#ffffff',
  surface2: '#efefef',
  line: '#e6e6e6',
  lineStrong: '#d2d2d2',
  selected: '#e8e8e8',
  selectedLine: '#c8c8c8',
  connector: '#a3a3a3',
  ink: '#0a0a0a',
  inkBright: '#000000',
  inkBody: '#262626',
  inkSoft: '#333333',
  ink2: '#525252',
  ink3: '#666666',
  primary: '#0a0a0a',
  onPrimary: '#fcfcfc',
  signal: '#0c7a41',
  advisory: '#8f5a00',
  warning: '#d12a2a',
  warningInk: '#b01f1f',
  info: '#1f5fc4',
};

/** Ink on paper, the same in every theme: a printed sheet and the white behind a QR code (a scanner needs dark on light). */
export const paper = {
  sheet: '#ffffff',
  ink: '#000000',
  ink2: '#555555',
  rule: '#999999',
} as const;

export const font = {
  // `Inter Variable` is the self-hosted face (@fontsource-variable/inter), `Inter` an installed one.
  ui: '"Inter Variable", "Inter", system-ui, -apple-system, "Segoe UI", sans-serif',
  code: '"JetBrains Mono", ui-monospace, SFMono-Regular, Menlo, monospace',
} as const;

/**
 * The one type scale. Every text in the app takes one of these five sizes, by role:
 * xs counts, keycaps and the tiniest meta; sm secondary lines, times, captions and group labels;
 * md the interface itself (navigation, rows, buttons, fields, menus); lg reading text and the titles of
 * dialogs and panes; xl the title of a page or of a mail. Réglages > Taille du texte moves it as a whole.
 * Avatar initials, emoji and file-type plates are drawn to the size of their glyph, not taken from it.
 */
export const fontSize = {
  xs: '11px',
  sm: '12px',
  md: '13px',
  lg: '14px',
  xl: '18px',
} as const;

export const fontWeight = {
  regular: '400',
  medium: '500',
  semibold: '600',
  bold: '700',
} as const;

export const radius = {
  chip: '7px',
  item: '8px',
  control: '9px',
  block: '10px',
  card: '12px',
  round: '50%',
} as const;

export const space = {
  /** A nudge inside a small control; everything else sits on the 4 px grid. */
  '1': '2px',
  '2': '4px',
  '4': '8px',
  '6': '12px',
  '8': '16px',
  '10': '20px',
  '12': '24px',
  '16': '32px',
} as const;

export const size = {
  sidebar: '260px',
  bottomBar: '56px',
  navItem: '32px',
  accountRow: '32px',
  appButton: '32px',
  iconButton: '32px',
  primaryButton: '36px',
  /** Fields, selects, search fields and buttons: one height for every control. */
  control: '32px',
  controlSm: '28px',
  /** Chips, attachment plates, small toggles in a row. */
  chip: '24px',
  avatar: '28px',
  icon: '18px',
  iconSmall: '14px',
} as const;

export const stroke = {
  icon: '1.6',
  iconSmall: '1.8',
} as const;

export const shadow = {
  lift: '0 1px 0 rgb(255 255 255 / 0.02) inset, 0 1px 2px rgb(0 0 0 / 0.5)',
  float: '0 2px 8px rgb(0 0 0 / 0.5), 0 24px 48px -16px rgb(0 0 0 / 0.8)',
  panel: '-24px 0 48px rgb(0 0 0 / 0.45)',
  /** The veil behind a modal dialog (a colour, kept in this group because it changes with the theme like the shadows). */
  scrim: 'rgb(0 0 0 / 0.55)',
} as const;

/** Shadows of the light theme: the dark ones are black at 0.5 to 0.8, far too heavy on a white ground. */
export const shadowLight: Record<keyof typeof shadow, string> = {
  lift: '0 1px 0 rgb(255 255 255 / 0.6) inset, 0 1px 2px rgb(0 0 0 / 0.12)',
  float: '0 2px 8px rgb(0 0 0 / 0.1), 0 24px 48px -16px rgb(0 0 0 / 0.2)',
  panel: '-24px 0 48px rgb(0 0 0 / 0.1)',
  scrim: 'rgb(0 0 0 / 0.3)',
};

export const motion = {
  ease: 'cubic-bezier(0.16, 1, 0.3, 1)',
  hover: '200ms',
  /** The standard easing of every enter, exit and layout change; the durations stay between 120 and 220 ms. */
  standard: 'cubic-bezier(0.2, 0, 0, 1)',
  /** A menu, a popover, a tooltip, a row folding away. */
  fast: '120ms',
  /** A toast, a message swapping in the reader, a tab or a calendar view changing. */
  base: '180ms',
  /** A dialog, the compose window, the left column folding. */
  slow: '220ms',
} as const;

export const tokens = {
  color,
  paper,
  font,
  fontSize,
  fontWeight,
  radius,
  space,
  size,
  stroke,
  shadow,
  motion,
} as const;
export type Tokens = typeof tokens;
export type ColorToken = keyof typeof color;

/** CSS variable prefix of each group. */
const prefix: Record<keyof Tokens, string> = {
  color: 'c',
  paper: 'paper',
  font: 'font',
  fontSize: 'fs',
  fontWeight: 'fw',
  radius: 'radius',
  space: 'space',
  size: 'size',
  stroke: 'stroke',
  shadow: 'shadow',
  motion: 'motion',
};

/** `canvasDeep` → `canvas-deep`, `ink2` → `ink-2`, `8` → `8`. */
function kebab(name: string): string {
  return name.replace(/[A-Z]|\d+/g, (m, offset: number) => (offset === 0 ? m : `-${m.toLowerCase()}`));
}

/** The CSS variable name of a token, e.g. `cssVar('color', 'ink2')` → `--c-ink-2`. */
export function cssVar<G extends keyof Tokens>(group: G, name: keyof Tokens[G] & string): string {
  return `--${prefix[group]}-${kebab(name)}`;
}

/** `var(--c-ink-2)` for use in TS styles. */
export function v<G extends keyof Tokens>(group: G, name: keyof Tokens[G] & string): string {
  return `var(${cssVar(group, name)})`;
}

/** Every token as `[variable, value]`, in declaration order. */
export function cssEntries(): [string, string][] {
  const out: [string, string][] = [];
  for (const group of Object.keys(tokens) as (keyof Tokens)[]) {
    for (const [name, value] of Object.entries(tokens[group])) {
      out.push([cssVar(group, name as never), value]);
    }
  }
  return out;
}

/** The variables that change with the theme, as `[variable, value]`. */
export function lightEntries(): [string, string][] {
  return [
    ...Object.entries(colorLight).map(([n, val]): [string, string] => [
      cssVar('color', n as ColorToken),
      val,
    ]),
    ...Object.entries(shadowLight).map(([n, val]): [string, string] => [cssVar('shadow', n as never), val]),
  ];
}

/** The same variables in their dark values, to put them back under a light page (see `[data-scheme]`). */
export function darkEntries(): [string, string][] {
  const dark = new Set(lightEntries().map(([name]) => name));
  return cssEntries().filter(([name]) => dark.has(name));
}

/**
 * The content of `tokens.css`. Dark is the default (no attribute). `data-theme` on `<html>` is `dark`,
 * `light` or `system`; `system` follows `prefers-color-scheme` here in CSS, so it needs no script.
 */
export function renderCss(): string {
  const dark = cssEntries().map(([name, value]) => `  ${name}: ${value};`);
  const light = lightEntries().map(([name, value]) => `    ${name}: ${value};`);
  const lightBlock = (selector: string, indent: string) =>
    [
      `${indent}${selector} {`,
      `${indent}  color-scheme: light;`,
      ...light.map((l) => `${indent}${l.slice(2)}`),
      `${indent}}`,
    ].join('\n');
  // `data-scheme` on any element sets one theme for what is inside it, whatever the page's: the reading pane
  // follows the theme of the open mail, so that a light mail is light all over (header, margins) and a dark
  // one is exactly the page's own dark.
  const scoped = (scheme: 'dark' | 'light', entries: [string, string][]) =>
    [
      `[data-scheme="${scheme}"] {`,
      `  color-scheme: ${scheme};`,
      ...entries.map(([name, value]) => `  ${name}: ${value};`),
      '}',
    ].join('\n');
  return [
    '/* Generated from tokens.ts by `pnpm --filter @arcmail/tokens gen`. Do not edit. */',
    ':root {',
    '  color-scheme: dark;',
    ...dark,
    '}',
    lightBlock(':root[data-theme="light"]', ''),
    '@media (prefers-color-scheme: light) {',
    lightBlock(':root[data-theme="system"]', '  '),
    '}',
    scoped('dark', darkEntries()),
    scoped('light', lightEntries()),
    '',
  ].join('\n');
}
