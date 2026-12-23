/** Six chiffres, collés avec ou sans espace : de quoi envoyer sans attendre le bouton. */
export const isFullCode = (value: string) => /^\s*\d{3}\s?\d{3}\s*$/.test(value);
export const trimCode = (value: string) => value.replace(/\s/g, '');
