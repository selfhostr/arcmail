// Textes communs aux briques des réglages et de l’administration.
export const k = {
  cancel: 'Annuler',
  close: 'Fermer',
  info: 'Plus d’informations',
  foldShow: (count?: number | null) => (count == null ? 'Afficher' : `Afficher (${count})`),
  foldShowLabel: (what: string, count?: number | null) =>
    count == null ? `Afficher : ${what}` : `Afficher : ${what} (${count})`,
  foldHide: 'Masquer',
  foldHideLabel: (what: string) => `Masquer : ${what}`,
  pending: 'Un instant…',
  loading: 'Chargement…',
};
