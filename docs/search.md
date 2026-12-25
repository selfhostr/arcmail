# arcmail-search

Un index Tantivy par client, dans son dossier `index/`. Il est reconstructible et n'est jamais source de vérité. Aucun texte n'y est stocké, seulement des termes et des champs rapides ; les résultats ne rendent que l'identifiant, la date et le score.

## Décisions

- **Analyse propre, sans racinisation** (mails FR, DE, IT, EN mêlés) : minuscules, accents repliés (NFC et NFD), élisions françaises et italiennes retirées, mots tronqués à 64 octets, un terme par caractère CJK. Une référence à séparateurs contenant un chiffre (`CHE-123.456.789`, `2024-0815`, `1'234.50`) est indexée en morceaux et recollée.
- **Droits** : `Query::new` exige les archives autorisées, qui filtrent résultats et total. Dossiers et comptes sont indexés en couples avec l'archive, sinon un filtre révélerait une présence interdite.
- **Score** : BM25 avec statistiques fixes (pas d'IDF). Le score d'un message ne dépend que de son contenu : curseur stable pendant les ajouts, et les messages interdits n'influencent pas l'ordre.
- **Mise à jour** : toujours le document complet (`upsert`, `update_locations`). Supprimer une archive ne demande que de retirer les messages qui n'étaient que là ; les autres restent filtrés par les droits.
- **Reprise** : `commit_with_marker` enregistre le repère de l'appelant dans le même `meta.json` que le commit. Tout ce qui suit le dernier commit est à rejouer.
- **Reconstruction** : version ou schéma différent, fichier manquant ou somme de contrôle fausse rendent `NeedsRebuild` ; l'appelant fait `destroy` puis réindexe. Changer l'analyse impose d'augmenter `SCHEMA_VERSION`.

Format : fichiers Tantivy 0.27, plus la charge du commit `arcmail;v=1;marker=N`.

- **Bornes d'une requête** : 4 Kio, 64 clauses et 128 mots, après retrait des répétitions.

## Limites

- Non chiffré : mots, adresses et noms sont lisibles sur le disque.
- Un message supprimé reste dans les fichiers jusqu'à une fusion ; `purge_deleted` la force.
- `Müller` se trouve par `muller`, pas par `mueller`. Mots composés allemands non découpés. Pas de recherche approximative.
- Sans IDF, un mot rare ne pèse pas plus qu'un mot courant dans le classement.
- Un préfixe suivant d'autres mots (`"offre de serv"*`) s'étend à 1000 termes au plus.
- Une ré-indexation pendant une pagination par pertinence peut déplacer le message concerné.
- Les identifiants d'archive ne doivent jamais être réattribués.

## « couldn't find segment in SegmentManager »

Avertissement de Tantivy, sans perte : une fusion de fond se termine alors qu'un de ses segments a
disparu, vidé par les réindexations puis retiré à la validation (le cas courant : chaque lot est
indexé sans puis avec le texte des pièces), ou réécrit entre-temps par `purge_deleted`. Il vérifie
tous les segments avant d'en retirer un seul : le résultat de la fusion est jeté, les segments
restants sont gardés. Seul le travail de la fusion est perdu. Essai : `tests/merges.rs`.

## Extraits

Fabriqués à la lecture, pour les seuls messages de la page. Le découpage en mots s'arrête dès qu'une fenêtre réunit tous les termes, et un texte ASCII qui n'en contient aucun n'est pas découpé. Sur 4 739 mails réels, c'était l'essentiel du temps d'une recherche.

## Mesures

100 000 messages générés (498 Mo de texte), machine de build, 3 cœurs, release, 2 fils d'écriture, commit tous les 10 000. Vocabulaire artificiel : l'ordre de grandeur compte, pas la décimale.

| Mesure | Résultat |
|---|---|
| Indexation (2 passages, machine partagée) | 2 100 à 3 050 messages/s, 10 à 15 Mo/s |
| Taille de l'index | 167 Mo, soit 33 % du texte (6 segments) |
| Ouverture avec vérification des sommes | 0,12 à 0,19 s |
| Mot (7 000 à 74 000 résultats), total compris | 2 à 8 ms |
| Trois mots, préfixe, référence, filtres combinés | 1 à 9 ms |
| Expression de deux mots très fréquents | 50 à 62 ms |
| Tri par date, page suivante | 2 à 5 ms |
| Retrait de 20 000 messages (commit compris) | 0,18 à 0,61 s |
| `purge_deleted` ensuite | 13 à 16 s, index ramené à 131 Mo |

Extrapolation linéaire à 3 millions, **non mesurée** : environ 5 Go d'index, 15 à 25 min d'indexation hors extraction, quelques secondes de vérification à l'ouverture, et plus d'une seconde pour une expression de mots très fréquents.

La suite normale dure environ 35 s. Mesures : `cargo test -p arcmail-search --release --test bench -- --ignored --nocapture`.
