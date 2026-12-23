// Le thème choisi pour lire un message vaut pour les suivants, jusqu'au prochain choix (Plimail).
const KEY = 'arcmail.readingTheme';

export type BodyTheme = 'dark' | 'light';

export function readReadingTheme(): BodyTheme | null {
  try {
    const v = localStorage.getItem(KEY);
    return v === 'light' || v === 'dark' ? v : null;
  } catch {
    return null;
  }
}

export function saveReadingTheme(theme: BodyTheme): void {
  try {
    localStorage.setItem(KEY, theme);
  } catch {
    // Stockage refusé : le choix vaut pour ce message seulement.
  }
}
