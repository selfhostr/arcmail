# arcmail-mime

## Décisions

- Repérage MIME écrit à la main (`scan.rs`), commun à `split` et `inspect` : il travaille sur les octets reçus et reste linéaire (frontières ouvertes dans une table de hachage). `mail-parser` ne sert qu'aux valeurs : champs d'en-tête, RFC 2047 et 2231, jeux de caractères, décodage de transfert, HTML vers texte.
- 8 bits non déclaré : UTF-8 si valide, sinon windows-1252.
- Une partie base64 n'est extraite que si son réencodage redonne exactement les octets d'origine. Les blancs de tête et de fin (dont la dernière fin de ligne) restent littéraux.
- Seuils : base64, 1 Kio décodé (`MIN_BASE64_PART`) ; autres encodages, tels quels, 32 Kio (`MIN_VERBATIM_PART`), car on n'y gagne que la déduplication.
- `join` vérifie l'empreinte de l'original : il rend le message exact ou une erreur.
- `thread_key` peut être vide (ni identifiant ni sujet) : ne pas regrouper ces messages.

## Format de recette, version 1

Entiers en petit-boutiste.

| Position | Octets | Contenu |
|---|---|---|
| 0 | 4 | `AMRC` |
| 4 | 1 | version : 1 |
| 5 | 8 | taille de l'original (au plus 4 Gio) |
| 13 | 32 | BLAKE3 de l'original |
| 45 | reste | segments, jusqu'à la fin de la recette |

Chaque segment commence par un octet d'étiquette.

| Étiquette | Suite |
|---|---|
| 1, littéral | longueur `n` (8), puis `n` octets |
| 2, base64 | BLAKE3 du décodé (32), taille décodée (8), caractères par ligne (4, non nul), fin de ligne (1 : 1 = LF, 2 = CRLF) |
| 3, tel quel | BLAKE3 de la partie (32), taille (8) |

Base64 : alphabet standard avec bourrage, fin de ligne entre les lignes mais pas après la dernière, qui compte de 1 à `n` caractères.

La fixture `tests/fixtures/v1.recipe` doit rester lisible. Tout changement de format crée une nouvelle version.

## Limites

- Au plus 32 niveaux imbriqués (au-delà, le bloc est une pièce jointe opaque), 100 000 entités (le reste devient `parties-non-analysees.bin`), 3 niveaux de messages joints encodés.
- Le contenu de winmail.dat (TNEF) et des enveloppes S/MIME ou PGP n'est pas ouvert : listés comme pièces jointes. Les fichiers uuencode écrits dans un corps texte ne sont pas détectés.
- Adresses : 1000 et 64 Kio par champ ; identifiants : 1000 octets. L'original garde tout.
- `body_text` : message principal seulement, 1 Mio au plus. Les messages joints sont listés comme pièces.
- Une frontière non ASCII n'est pas reconnue : le multipart est alors lu comme du texte.
- `join` et `split` travaillent en mémoire.
