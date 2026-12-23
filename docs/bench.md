# Mesures de compression (arcmail-testkit, arcmail-bench)

## Recommandation

| choix | réglage | ce qu'il rapporte |
|---|---|---|
| Ingestion | zstd 9, blocs de 4 Mio | +15 % de taux sur le texte par rapport à zstd 3 ; 33 Mo/s par cœur, bien au-dessus de ce qu'un serveur IMAP livre |
| Tâche de fond | zstd 19, blocs de 4 Mio | +15 % sur le texte et +7 % sur les pièces jointes par rapport à zstd 9 ; environ 2 à 5 Mo/s par cœur |
| Bloc | 4 Mio | lire un mail : 3 ms en médiane, 4 ms au p99 (0,9 ms à 1 Mio, mais 14 % de place en plus sur le texte sans dictionnaire) |
| Dictionnaire | non | à 1 Mio il rapporte 7 % sur le texte, soit 1 % du total : le texte ne fait que 18 % de l'archive |
| Tri par conversation | non | +0,5 % : l'ordre d'arrivée par archive suffit |
| LDM, niveau 22 | non | +0,1 % et +0,3 % |
| Pièces jointes incompressibles | stocker tel quel | docx, pptx, zip, jpeg, png, gif, gzip : 0 à 4 % de gain |

Règle pour les pièces jointes : essayer zstd 3 sur le fichier entier et garder les octets bruts sous 3 % de gain (moins de 1 % de la place concernée perdue). Une sonde sur les 64 premiers Kio se trompe : 2,5 Mo de gain perdus sur les vrais PDF.

## Volumes et déduplication (Mo)

| corpus réel | messages | brut | base64 décodé | + pièces jointes uniques |
|---|--:|--:|--:|--:|
| Enron EDRM | 18 598 | 1 055,7 | 786,8 (-25 %) | 563,1 (-28 %) |
| listes Apache | 31 591 | 342,9 | 336,0 (-2 %) | 332,8 (-1 %) |

La déduplication de messages entiers donne 0 % ici : EDRM marque chaque copie d'un identifiant propre et les listes n'ont pas de doublons. Une vraie boîte (libellés Gmail, plusieurs comptes) en aura ; ce corpus ne permet pas de le mesurer. La déduplication des pièces jointes est réelle, mais propre à une seule entreprise.

## Tableau principal

Passes complètes (textes et pièces jointes après déduplication, sans les conversations d'entraînement du dictionnaire). Vitesses indicatives : machine partagée et chargée, 3 fils.

| flux | niveau | bloc | dico | taux | comp. Mo/s | décomp. Mo/s | mém. comp. Mo | lecture méd. / p99 ms |
|---|--:|--:|---|--:|--:|--:|--:|--:|
| texte | 3 | 4 Mio | non | 7,73 | 269 | 1290 | 1,3 | 3,3 / 5,2 |
| texte | 3 | 1 Mio | 1 Mio | 7,61 | 238 | 1245 | 3,2 | 0,9 / 1,1 |
| texte | 9 | 1 Mio | 1 Mio | 8,76 | 51 | 1316 | 23 | 0,8 / 1,2 |
| texte | 19 | 4 Mio | non | 9,54 | 2,2 | 1426 | 52 | 3,1 / 4,3 |
| texte | 19 | 4 Mio | 1 Mio | 10,17 | 1,9 | 1445 | 70 | 3,2 / 4,1 |
| texte | 19 | 1 Mio | 1 Mio | 9,41 | 2,5 | 1302 | 70 | 0,9 / 1,8 |
| pièces jointes | 3 | 4 Mio | non | 2,87 | 184 | 1083 | 1,3 | 3,0 / 6,7 |
| pièces jointes | 19 | 4 Mio | non | 3,12 | 4,9 | 927 | 52 | 3,7 / 11,9 |

La mémoire de lecture est celle d'un bloc décompressé (4,3 Mo, 12 Mo quand une grosse pièce jointe forme son bloc) plus environ 0,1 Mo de contexte.

Grille sur échantillon de 150 Mo (texte, tri par conversation, taux sans dictionnaire / avec 112 Kio) :

| niveau | 256 Kio | 1 Mio | 4 Mio | 8 Mio |
|--:|--:|--:|--:|--:|
| 3 | 5,42 / 6,16 | 6,58 / 6,93 | 7,22 / 7,26 | 7,36 / 7,34 |
| 9 | 5,95 / 6,84 | 7,28 / 7,68 | 8,32 / 7,96 | 8,67 / 8,05 |
| 19 | - | 7,73 / 8,09 | 8,92 / 8,71 | - |

8 Mio gagne encore 2 à 4 % mais double la lecture (7 ms, p99 12 ms). Pièces jointes : 2,57 à 2,75 (niveau 3) et 2,95 (niveau 19, 4 Mio) ; le tri n'y change rien. Toutes les lignes sont dans `crates/bench/results/results.jsonl` (`arcmail-bench report --out <dossier>`).

## Trois millions de mails

Total mesuré : 1 399 Mo bruts donnent 224 Mo à l'ingestion (texte 8,76, pièces jointes 2,87), soit 6,2 fois moins, et environ 204 Mo après la tâche de fond.

- **Même mélange que le corpus** (28 Ko bruts par mail, courrier de 2001 et listes) : 84 Go bruts, environ 13 Go, puis 12 Go.
- **Hypothèse d'entreprise actuelle**, non mesurée : 100 Ko bruts par mail, dont 10 Ko de texte (taux 8,7) et 90 Ko de base64 (66 Ko décodés), pièces jointes surtout déjà compressées (taux 1,3), 20 % de doublons : 300 Go bruts, environ 125 Go (155 Go sans doublons).

SQLite et l'index de recherche ne sont pas comptés.

## Corpus (sur la VM : `~/arcmail-runs/corpus`, 2,2 Go, jamais commité)

| dossier | contenu | nature | conditions |
|---|---|---|---|
| `edrm/` | 9 boîtes [EDRM Enron v2](https://archive.org/details/edrm.enron.email.data.set.v2.xml), EML avec pièces jointes | vrais mails, MIME reconstruit par EDRM | CC BY 3.0 US, attribution EDRM (edrm.net) |
| `apache/` | 6 listes de [lists.apache.org](https://lists.apache.org), 2017 à 2019 | vrais mails | archives publiques, textes à leurs auteurs : usage local, pas de redistribution |
| `govdocs/` | archive 000 de [govdocs1](https://digitalcorpora.org/corpora/file-corpora/files/), 964 fichiers | vrais documents, hors mails | recherche, librement redistribuables à la connaissance des auteurs |
| `converted/` | DOCX, XLSX, PPTX (LibreOffice) et ZIP tirés de govdocs | composés | idem |

Reconstruction : `crates/bench/corpus/fetch.py` puis `convert.py` (conteneur sans réseau). `arcmail-bench compose --docs <dossier> --out <neuf>` emballe des documents en messages composés (testkit) pour les tests ; aucun chiffre ci-dessus n'en vient.

## Méthode et limites

- Découpage approché de `arcmail-mime` : les corps base64 ré-encodables à l'identique (512 octets ou plus) sortent en parties ; le reste forme la recette.
- 456 des 1 138 corps base64 des listes Apache ne sont pas ré-encodables (texte à lignes de longueur variable) : ils restent tels quels.
- Échantillon tiré par conversations entières, graine fixe ; dictionnaire entraîné sur 40 Mo à part.
- Le petit dictionnaire (112 Kio) fait perdre aux niveaux 9 et 19 à 4 Mio : chargé ainsi, zstd réduit ses tables (4,6 Mo contre 52 Mo de contexte). Ce n'est pas une propriété des dictionnaires en général.
- La clé de conversation de `core` (Message-ID avant le sujet) ne regroupe rien dans les mails Outlook sans `References` ; effet sur la compression : 2 % au plus.

## Lancer

`cargo build --release -p arcmail-bench`, puis par tranches de 5 minutes jusqu'à `TERMINE` : `/target/release/arcmail-bench run --corpus /corpus --out /corpus/out --max-minutes 5` (passes complètes : `--full texte:19:4096:0:conversation:0`).

## Décision

- **Archivage : zstd 3, blocs de 1 Mio.** Le niveau 9 gagne 15 % sur le texte, mais il est environ 8 fois plus lent, et ce gain est provisoire : tout pack finit recompressé. Le débit d'import passe avant.
- **Recompression : zstd 19, blocs de 4 Mio**, sans LDM. C'est la taille finale sur disque. Lecture d'un mail : environ 3 ms.
- **Pas de dictionnaire.** Il gagne environ 1 % du total et garde des fragments de messages, y compris supprimés. Le format sait toujours en lire un.
- **Pas de tri par conversation** (+0,5 %).
- **Pas de seuil « brut sous 3 % »** : la place passe avant le temps de décompression. Un bloc qui ne gagne rien reste brut.
