// Les initiales d'un compte, pour la colonne repliée.
export function initials(name: string): string {
  return [...name.trim()].slice(0, 2).join('').toUpperCase() || '?';
}
