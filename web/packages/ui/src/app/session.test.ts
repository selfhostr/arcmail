import { describe, expect, it } from 'vitest';
import { safeRedirect, validateLoginSearch } from './session.tsx';

describe('retour après connexion', () => {
  it('ne suit qu’un chemin de l’application', () => {
    expect(safeRedirect('/accounts/2?x=1')).toBe('/accounts/2?x=1');
    for (const bad of [
      '//mal.example.com',
      'https://mal.example.com',
      '/\\mal.example.com',
      '/a\nb',
      '/login',
      3,
    ]) {
      expect(safeRedirect(bad)).toBe('/');
    }
  });

  it('ne garde que les paramètres connus', () => {
    expect(validateLoginSearch({ redirect: '/a', notice: 'autre', x: 1 })).toEqual({ redirect: '/a' });
  });
});
