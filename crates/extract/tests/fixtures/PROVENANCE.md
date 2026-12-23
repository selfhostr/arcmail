# Fixtures

Générées le 2026-12-21 avec LibreOffice (paquets Debian trixie, conteneur jetable), à partir de
textes écrits pour ces tests. Aucun document privé.

| Fichier | Source | Commande |
|---|---|---|
| note.doc | trois lignes de texte | `soffice --convert-to 'doc:MS Word 97'` |
| tableau.xls | CSV de trois lignes | `soffice --convert-to 'xls:MS Excel 97'` |
| diapo.*.bin | une diapositive (fodp) | `soffice --convert-to 'ppt:MS PowerPoint 97'` |

Du fichier ppt, seuls les flux `PowerPoint Document` et `Current User` sont gardés (la vignette
pesait 440 Ko) ; le test les remet dans un conteneur OLE.

Les autres formats sont construits par les tests eux-mêmes (`tests/common`).
