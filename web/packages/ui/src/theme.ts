// Le thème de la page : `data-theme` sur <html>, et la feuille des tokens fait le reste. Le choix reste dans ce
// navigateur ; theme-init.js l'applique avant le premier affichage.
import { useLayoutEffect, useSyncExternalStore } from 'react';

export type Theme = 'dark' | 'light' | 'system';

export const THEME_KEY = 'arcmail.theme';
const listeners = new Set<() => void>();

export function readTheme(): Theme {
  try {
    const v = localStorage.getItem(THEME_KEY);
    return v === 'light' || v === 'system' ? v : 'dark';
  } catch {
    return 'dark';
  }
}

export function applyTheme(theme: Theme) {
  document.documentElement.dataset.theme = theme;
  try {
    localStorage.setItem(THEME_KEY, theme);
  } catch {
    // Stockage refusé : le thème s'applique, sans être repris à la prochaine visite.
  }
  for (const l of listeners) l();
}

function subscribe(onChange: () => void) {
  listeners.add(onChange);
  const media = window.matchMedia?.('(prefers-color-scheme: light)');
  media?.addEventListener('change', onChange);
  return () => {
    listeners.delete(onChange);
    media?.removeEventListener('change', onChange);
  };
}

/** Les pages hors session suivent l'ordinateur. Le thème choisi revient quand on les quitte. */
export function useSystemTheme() {
  useLayoutEffect(() => {
    document.documentElement.dataset.theme = 'system';
    return () => {
      document.documentElement.dataset.theme = readTheme();
    };
  }, []);
}

export function useTheme(): [Theme, (theme: Theme) => void] {
  return [useSyncExternalStore(subscribe, readTheme, () => 'dark' as const), applyTheme];
}

/** Le thème réellement affiché (« système » résolu), pour le rendu d'un mail côté serveur. */
export function useColorScheme(): 'dark' | 'light' {
  return useSyncExternalStore(
    subscribe,
    () => {
      const theme = readTheme();
      if (theme !== 'system') return theme;
      return window.matchMedia?.('(prefers-color-scheme: light)').matches ? 'light' : 'dark';
    },
    () => 'dark' as const,
  );
}
