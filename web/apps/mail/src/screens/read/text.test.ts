import { describe, expect, it } from 'vitest';
import { previewKind } from './attachments.ts';
import { attachmentRisk, plainName } from './risk.ts';
import { highlightTerms, ranges } from './text.ts';

const found = (text: string, ...words: string[]) => ranges(text, words).map(([a, b]) => text.slice(a, b));

describe('mots cherchés', () => {
  it('ignore la casse et les accents, et rend le texte d’origine', () => {
    expect(found('Relevé du RELEVE', 'releve')).toEqual(['Relevé', 'RELEVE']);
    expect(found('Releve\u0301 ci-joint', 'relevé')).toEqual(['Releve\u0301']);
  });

  it('trouve de l’arabe et du japonais, sans confondre les dakuten', () => {
    expect(found('محضر الاجتماع', 'الاجتماع')).toEqual(['الاجتماع']);
    expect(found('契約書の修正版', '契約書')).toEqual(['契約書']);
    expect(found('がか', 'か')).toEqual(['か']);
  });

  it('fond les recouvrements et ne décale rien après un caractère hors BMP', () => {
    expect(found('😀 facture', 'fact', 'acture')).toEqual(['facture']);
  });

  it('garde les expressions, ignore les mots exclus', () => {
    expect(highlightTerms(['"facture mars" -devis budg*'])).toEqual(['facture mars', 'budg']);
  });
});

describe('pièces à risque', () => {
  it('reconnaît programmes, macros et noms déguisés', () => {
    expect(attachmentRisk('facture.pdf.exe')?.level).toBe('block');
    expect(attachmentRisk('a.exe. ')?.level).toBe('block');
    expect(attachmentRisk('page.html')?.level).toBe('warn');
    expect(attachmentRisk('releve\u202efdp.txt')?.level).toBe('warn');
    expect(plainName('releve\u202efdp.txt')).toBe('relevefdp.txt');
    expect(attachmentRisk('facture.pdf')).toBeNull();
  });

  it('n’aperçoit jamais ce qui peut porter du script', () => {
    expect(previewKind({ filename: 'a.svg', type: 'image/png' })).toBeNull();
    expect(previewKind({ filename: 'a.html', type: 'text/plain' })).toBeNull();
    expect(previewKind({ filename: 'a', type: 'image/svg+xml' })).toBeNull();
    expect(previewKind({ filename: 'a.pdf', type: 'application/octet-stream' })).toBe('pdf');
  });
});
