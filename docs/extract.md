# Extraction du texte

`arcmail-extract` rend, par pièce jointe : `Text` (avec `truncated` et la liste `skipped` des éléments
internes non lus), `NoText`, `Encrypted`, `Unsupported` ou `Failed`. Pas d'OCR.

Le format vient du contenu (signature, structure du zip ou du conteneur OLE), puis de l'extension.
Le type MIME déclaré ne fait que départager du texte.

| Format | Lu | Limites |
|---|---|---|
| PDF | texte page par page | PDF scanné = `NoText` ; ordre et espaces approximatifs ; formulaires, annotations et pièces jointes du PDF ignorés |
| DOCX, PPTX | corps, en-têtes, pieds, notes, commentaires, fichiers incorporés | texte supprimé (suivi des modifications) inclus ; propriétés ignorées |
| XLSX | noms de feuilles, cellules, commentaires, en-têtes, zones de texte | dates en numéro de série, formats non appliqués, formules non lues |
| XLS, XLSB | noms de feuilles et cellules (calamine ; Excel 2 à 4 par code maison) | ni commentaires ni en-têtes ; dates en numéro de série ; XLS chargé entier en mémoire ; Excel 2 à 4 testé sur des fichiers composés par les tests |
| ODT, ODS, ODP | contenu, styles (en-têtes), notes, annotations | cellules sans paragraphe ignorées ; répétitions non développées |
| DOC | « piece table » : corps, notes, en-têtes, commentaires | Word 6/95 enregistré rapidement : texte possiblement brouillé ; windows-1252 supposé pour le texte 8 bits |
| PPT | tous les atomes texte ; version 97 d'un fichier enregistré aussi pour PowerPoint 95 | textes du masque inclus, anciennes versions d'un enregistrement incrémental aussi ; texte des graphiques absent |
| RTF | texte, en-têtes, notes | un seul jeu de caractères (`\ansicpg`), polices non suivies |
| HTML | texte visible | scripts, styles, commentaires et attributs ignorés |
| Texte, CSV, XML, JSON | tel quel | BOM, sinon UTF-8, sinon windows-1252 : les autres jeux non déclarés sont mal lus |
| ICS, VCF | une valeur par ligne | champs techniques et images ignorés |
| EML joint | objet, adresses, date, corps, pièces jointes (récursif) | HTML lu seulement sans version texte |
| winmail.dat (TNEF) | objet, corps, pièces jointes et leurs noms | corps en RTF compressé signalé, non lu |
| MSG | objet, adresses, corps, pièces jointes, messages joints | corps uniquement en RTF compressé signalé, non lu |
| ZIP | noms et contenus (récursif) | entrées chiffrées signalées ; seulement « stocké » et « deflate » |
| gzip, 7z, rar, bzip2, xz | rien | `Unsupported` |

DOC, PPT, MSG et TNEF sont lus par du code maison suivant les spécifications Microsoft : aucune crate
mûre et bornée n'a été retenue. DOC et PPT sont testés sur des fichiers écrits par LibreOffice, MSG,
TNEF et XLSB sur des fichiers composés par les tests. À confronter à de vraies archives.

XLSX et ODF ne passent pas par calamine : il matérialise la feuille en tableau dense, qu'une cellule
placée très loin ou une répétition fait exploser.

## Limites et isolement

`Limits` (défauts) : entrée 256 Mio, décompressé 256 Mio, profondeur 5, 5 000 entrées ou pages, texte
2 Mio, 30 s, mémoire du sous-processus 1 Gio. Elles sont partagées par toute la récursion.

- `extract` tourne dans le processus appelant. Elle rattrape les paniques, mais pas un débordement de
  pile, une allocation impossible ni une boucle dans une bibliothèque (PDF surtout), et le message
  d'une panique, qui peut citer le document, part sur stderr. La durée n'est vérifiée qu'entre deux
  étapes. Réservée aux tests et aux contenus sûrs.
- `ExtractWorker` lance l'exécutable courant avec `WORKER_ARG` : environnement vide, `setrlimit`
  (mémoire, temps processeur, pas de vidage), tué après la durée plus 5 s. Toute mort rend `Failed`.
  Le binaire doit commencer par :

```rust
if std::env::args_os().nth(1).is_some_and(|a| a == arcmail_extract::WORKER_ARG) {
    return arcmail_extract::run_worker();
}
```

Le sous-processus se désigne au noyau (`oom_score_adj` 1000) : si la mémoire du conteneur manque, il part avant le serveur.

Le sous-processus n'est pas un bac à sable : il garde les droits de l'utilisateur (fichiers, réseau).
La crate n'ouvre aucune connexion et n'écrit aucun fichier.
