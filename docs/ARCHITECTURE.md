# Architecture d'Arcmail

Moteur d'archivage mail auto-hébergé : IMAP en lecture seule vers une archive compressée, chiffrée, vérifiable. API REST et CLI, pas d'interface web.
Cible : 3 millions de mails, moins de 100 comptes, plusieurs clients. Un compte peut avoir **plusieurs archives**.

## Règles qui priment sur tout

1. **Aucune perte.** Tout message se restaure à l'octet près (`BLAKE3(restauré) == raw_hash`). En cas de doute, on stocke tel quel.
2. **Aucun échec silencieux.** Un message non archivé est enregistré avec sa raison. Jamais de réessai infini, jamais de `let _ =` sur une erreur.
3. **Lecture seule côté serveur IMAP.** `EXAMINE` et `BODY.PEEK[]` seulement. Aucun `STORE`, `EXPUNGE`, `DELETE`, `APPEND`. Seule exception, désactivée par défaut et isolée dans un module : le nettoyage de la boîte (`docs/nettoyage.md`).
4. **Rien ne panique sur une entrée.** Mail tordu, pack corrompu, serveur menteur : une erreur, pas un crash.
5. **Une modification est détectable** (Olico art. 3) : empreintes, chiffrement authentifié, journal chaîné.

## Disque

```
data/
  control.sqlite                clients, accès, droits, clés emballées
  tenants/<tenant_id>/
    meta.sqlite                 métadonnées, index des contenus, état de synchro
    packs/<pack_id>.pack        contenus
    index/                      Tantivy, reconstructible
    journal/                    journal chaîné, sceaux, rapports de scrub
```

Un client = un dossier, une base, une clé. Supprimer un client = détruire sa clé et son dossier.
Pour Postgres plus tard : un schéma par client, même structure.

## Contenus et déduplication

- `arcmail-mime` découpe un message brut en une **recette** (octets littéraux + renvois) et des **parties** (pièces jointes décodées du base64). La recette et les parties sont des contenus (`BlobKind`), adressés par `BlobHash` = BLAKE3 du clair.
- Déduplication **à l'intérieur d'un client uniquement**.
- Un message (`MessageId`) est un contenu unique ; une présence (`InstanceId`) est ce message dans un dossier d'une archive.

## Packs

- Un pack appartient à une seule archive (affinité). Les contenus partagés vivent dans le pack de l'archive qui les a vus en premier.
- Un pack contient des blocs. Un bloc regroupe plusieurs contenus, compressés ensemble (zstd) puis chiffrés (XChaCha20-Poly1305, clé du client).
- Ordre d'écriture : pack + fsync, **puis** transaction SQLite. Un crash entre les deux laisse des octets morts, jamais une référence cassée.
- Réécriture (compaction, recompression) : nouveau pack, vérification de chaque empreinte, bascule des positions en une transaction, puis suppression de l'ancien.

## Suppression d'une archive

1. Contrôle de rétention et de gel juridique. Refus avec la première date possible.
2. Une transaction marque l'archive supprimée : elle disparaît tout de suite, quelle que soit sa taille.
3. En fond : décrément des références par lots, suppression dans l'index, packs morts effacés, packs partagés compactés.

La suppression des vieux mails (option par client, coupée par défaut) prend le même chemin par petits lots : `docs/vieux-mails.md`.

## Rétention

Coupée au départ, réglable par client (10 ans pour l'art. 958f CO). Échéance = fin de l'exercice comptable du message + N années.
Date de référence : INTERNALDATE si elle existe et n'est pas dans le futur, sinon la date d'archivage. L'en-tête `Date` n'est pas fiable et n'est jamais utilisé.

## Crates

| Crate | Rôle | Ne fait pas |
|---|---|---|
| core | types et interfaces | entrées/sorties |
| mime | découpage à l'octet près, métadonnées | stockage |
| store | fichiers pack : écrire, lire, vérifier, réécrire | SQLite, références |
| meta | SQLite d'un client : tout l'état | fichiers pack |
| imap | synchronisation vers un `IngestSink` | SQLite, stockage |
| search | index Tantivy | extraction de texte |
| extract | texte des pièces jointes | index |
| journal | journal chaîné, sceaux, ancrage | logique métier |
| transfer | EML/MBOX, entrée et sortie | stockage |
| control | clients, accès, droits, clés | HTTP |
| testkit | générateur de messages, corpus | - |
| bench | mesures de compression | - |
| engine | assemble tout (étape 2) | HTTP |
| api, cli | interfaces (étape 3) | logique métier |

Les crates ne dépendent que de `core` (et de `testkit` pour les tests). `engine` les assemble.

## Chiffrement sur le disque

**Chiffré** (XChaCha20-Poly1305 ; une clé par client et une pour l'instance, emballées par la clé maître) : les packs, donc les messages et leurs pièces jointes ; le texte extrait des pièces (`texts.sqlite`) ; les mots de passe IMAP et les réglages secrets. Les mots de passe des utilisateurs sont hachés (Argon2id).

**Lisible** :
- `meta.sqlite` : sujets, adresses, noms de fichiers et de dossiers, motifs de gel. `control.sqlite` : noms des clients, identifiants de connexion. De même leurs copies d'avant migration, effacées après la première sauvegarde réussie.
- L'index : tous les mots des mails et des pièces, avec leur position.
- Le journal et les états d'entretien : ni sujet ni texte de mail dans le journal, mais des identifiants et des compteurs.
- `tmp/` : les fichiers importés ou exportés, le temps de l'opération.
- Dans une sauvegarde : les deux bases et le journal. Ni l'index, ni `texts.sqlite`, ni la clé maître n'y sont.

**Bases chiffrées : essayé, abandonné.** SQLCipher 4.21, décembre 2026 : 3 millions de messages générés, machine partagée de 8 cœurs (charge 5 à 6), 16 Mo de cache par lecteur (2 Mo dans Arcmail), même contenu vérifié. Deux copies en clair et une chiffrée, lues à tour de rôle : l'écart entre les deux copies en clair est le bruit.

| | clair (deux copies) | chiffré | perte | bruit |
|---|--:|--:|--:|--:|
| Liste de 50, à chaud, médiane | 1,07 / 1,07 ms | 2,25 ms | +110 % | 0 % |
| Liste de 50, à chaud, p99 | 6,0 / 5,9 ms | 25,4 ms | +329 % | 1 % |
| Liste de 50, à froid, médiane | 8,6 / 9,4 ms | 10,0 ms | +11 % | 9 % |
| Liste de 50, à froid, p99 | 312 / 377 ms | 349 ms | non mesurable | 21 % |
| Un message sans son corps, à chaud, médiane | 0,48 / 0,48 ms | 0,79 ms | +64 % | 1 % |
| Écrire un lot de 1 000, médiane | 336 / 341 ms | 571 ms | +69 % | 1 % |
| Débit d'écriture, lots de 1 000 | 1 648 / 1 324 msg/s | 1 034 msg/s | -30 % | 24 % |
| Taille | 2 475 / 2 475 Mo | 2 524 Mo | +2 % | 0 % |

La limite fixée avant l'essai était 25 % de perte. L'origine de la perte n'a pas été isolée. L'index n'a pas été mesuré : le chiffrer seul laisserait les bases lisibles, et il perdrait la lecture directe par `mmap`.

**À faire : chiffrer le disque du serveur**, et à part le support des sauvegardes. Cela protège d'un disque volé ou jeté, pas de quelqu'un qui administre le serveur en marche. Par défaut la clé maître est dans `data/` : une copie de ce dossier se lit en entier, sauf si la clé est fournie à part ([control.md](control.md#clés)).

## Limites connues

- Bases SQLite et index lisibles sur le disque : voir [Chiffrement sur le disque](#chiffrement-sur-le-disque).
- **Les empreintes en base sont sans clé** (BLAKE3 du contenu). Qui lit `meta.sqlite`, sur le serveur ou dans une sauvegarde, ne lit pas les mails, mais peut confirmer qu'un fichier qu'il possède déjà est archivé, dans quels messages, et deviner une petite pièce en essayant toutes les possibilités. Une empreinte à clé demanderait de réécrire toutes les bases et tous les packs, et il lui resterait les objets, les adresses et les noms de fichiers. Même remède : chiffrer le disque du serveur et le support des sauvegardes.
- Perdre la clé maître = perdre toutes les archives.
- À valider avec un spécialiste : rétention face au droit à l'effacement (nLPD), valeur de preuve de l'ancrage, durée applicable par type de pièce.
