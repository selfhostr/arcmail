# arcmail-meta : la base d'un client

Un fichier `meta.sqlite` par client. Schéma commenté : `crates/meta/src/schema_v1.sql`.
WAL, `synchronous=FULL` (l'archive fait foi), `foreign_keys=ON`, une connexion d'écriture et 4 de
lecture au plus. Version dans `user_version` ; une base plus récente que le code ou d'un autre
client est refusée avant toute écriture. SQL simple, portable vers Postgres (colonnes d'identité,
`BYTEA`, booléens à la place de 0/1 ; `hex()` et les `PRAGMA` sont propres à SQLite).

## Tables

| Table | Contenu |
|---|---|
| accounts, archives, folders | comptes (secret opaque), archives et compteurs, dossiers et point de reprise |
| packs, blobs | fichiers pack (octets morts), contenus et positions |
| messages, message_blobs, message_parts | messages uniques, contenus cités en plus de la recette, parties |
| threads | conversations, effacées avec leur dernier message |
| instances | présences (message, dossier, UID), date de référence |
| failures, jobs, sync_runs | ce qui a échoué et ce qui a tourné |
| size_mismatches | messages que le serveur a peut-être abîmés (autre taille que celle annoncée, octets nuls, contenu changé depuis), tant que personne n'a confirmé les avoir vus |
| retention, legal_holds | politique, gels |
| expiry_policy, expiry_runs, expired_messages | vieux mails : réglage du client, passages, empreintes de ce qui a été supprimé |
| cleanup_policies, cleanup_runs | nettoyage de la boîte : réglage par compte et ce que l'aperçu confirmé annonçait, passages |
| cleanup_marks, server_removals | messages à marquer `\Deleted` sur le serveur, écrits avant ; présences que nous y avons supprimées |
| backup_mark | dernière sauvegarde complète et le numéro de la dernière présence qu'elle contient |
| clock | la plus grande heure crédible vue, et la réserve d'avance sans preuve |
| journal_outbox, index_queue, extraction | ce qui reste à journaliser, à indexer, et les textes extraits |

## Décisions

- **Une transaction par lot** (`ingest_batch`). Le pack est écrit et synchronisé avant. Un contenu
  purgé entre `known_blobs` et le lot donne `MissingBlob` : réécrire et rejouer.
- **Message connu** : `MessageContent::Known` n'ajoute qu'une présence ; `MissingMessage` s'il
  a été purgé entre-temps.
- **Empreinte de pack** : exigée au scellage (`seal_pack`, `PackUpdate`), ensuite immuable. Le
  moteur la compare au fichier pour détecter une ancienne version remise en place.
- **Compaction** : `relocate` inscrit les packs neufs et bascule les positions d'un seul coup.
- **Rejeu** : avec la même date de lot, rien ne change, essais d'échec compris.
- **Même UID, contenu différent** : les deux sont gardés (journalisé). `AlreadyPresent` seulement
  si dossier, UIDVALIDITY, UID et contenu concordent.
- **Point de reprise oublié** (`folders.last_uid` vide, UIDVALIDITY gardée) : le dossier sera relu depuis le
  début. Quand le serveur réutilise des UID, quand le compte change de boîte, quand la suppression des vieux
  mails cesse d'écarter. `meta` garde sous `rewound:<dossier>` la date du
  premier cas, et sous `suspected:<dossier>` celle d'un soupçon que rien n'a confirmé.
- **UIDVALIDITY changé** : une présence périmée du même message dans le dossier prend le nouvel
  UID, une seule fois chacune. Date de référence d'origine conservée.
- **Listes** : objet à 1000 octets, 20 adresses, pas de conversation au-delà d'une clé de 1000 octets ; une page s'arrête à 4 Mio de JSON ou 64 Mio lus, avec le curseur de la suite.
- **Conversation** : une `thread_key` vide n'en forme aucune, sa liste est toujours vide.
- **Échéance jamais stockée** : calculée à la lecture depuis `ref_date` et la politique en vigueur,
  donc durcissement et assouplissement valent aussitôt pour l'existant. L'appelant journalise
  (`set_retention_policy` rend l'ancienne valeur).
- **Échéance** : premier instant UTC après la clôture de l'exercice N années plus tard. L'exercice
  est déterminé à UTC+14 : dans le doute, rétention plus longue. `years = 0` : aucune rétention.
- **Rétention de départ** : aucune pour une base neuve (schéma 5). Les bases d'avant naissaient à dix
  ans, exercice à fin décembre, et gardent leur réglage : rien n'y distingue avec certitude une valeur
  d'origine d'une valeur choisie. Un administrateur la lève en une action (`set_retention_policy`).
- **Vieux mails** (`expiry.rs`, règles dans `docs/vieux-mails.md`) : réglage dans `expiry_policy`, bilans
  dans `expiry_runs`, empreintes de ce qui est parti dans `expired_messages`. `expire_step` rejuge tout
  dans sa transaction et passe par la même suppression que la purge (`remove_instances`).
- **Heure de confiance** (`clock.rs`). `archived_at` = max(horloge, heure gardée, 2026-12-01) : il ne
  recule pas. Une suppression n'est jamais jugée plus tard que l'horloge, ni que l'heure gardée.
  `observe_clock` la fait avancer. En marche, l'horloge est comparée au temps de marche de la machine,
  veille comprise : au-delà de 5 minutes, plus une seconde pour mille, elle n'est pas crue. À
  l'ouverture et pendant l'heure qui suit, un arrêt ne se distingue pas d'une horloge avancée : l'écart
  est pris sur une réserve de 7 jours (`spare`), à laquelle chaque heure de marche en rend quatre.
  L'écart refusé attend `accept_clock` (administrateur), qui remplit la réserve et ramène à cette heure
  les présences datées à plus d'un an après. Le moteur compare à l'ouverture, toutes les demi-heures et
  avant chaque suppression, alerte, et journalise.
- **Ce qui est supprimé quitte le fichier** : `secure_delete=ON` à l'écriture. Objets, adresses et noms de
  pièces sont remis à zéro dans la transaction qui les supprime ; le WAL en garde des images jusqu'à ce que
  d'autres les recouvrent. Une exception vient de SQLite : quand une page se partage ou fusionne, des cellules
  déplacées laissent une copie dans sa place libre, que leur suppression plus tard ne touche pas. Mesuré sur
  9 109 messages, dont cinq archives sur six supprimées : aucun objet ni adresse, des miettes d'empreintes et
  de nombres. Les sauvegardes n'en ont pas (`VACUUM INTO`). La version 0.1.0 n'effaçait rien : `wipe_step` (`wipe.rs`) relit une fois chaque
  page, 1 000 par transaction, et remet à zéro sa seule place libre. Une page n'est touchée que si ses
  cellules, relues une par une, et son en-tête s'accordent à l'octet près. Il passe par `sqlite_dbpage`
  (`-DSQLITE_ENABLE_DBPAGE_VTAB`, `.cargo/config.toml`). Lancé par le premier contrôle qui trouve la base
  saine, au rythme de l'entretien, repris après un arrêt ; `wiped_at` et `wipe_next` dans `meta`. Un
  `VACUUM` arrêterait les écritures pendant des minutes à 25 Go. Une base de plus de 128 Go n'est pas
  nettoyée ainsi : le journal du serveur le dit. Mesuré à 300 000 messages (720 Mo) : 4 à 5 s, un pas 0,7 à
  1,5 s au pire sur un disque chargé, environ 30 000 pages réécrites. `secure_delete` n'écrit pas un octet de
  plus à l'ingestion (9,5 Ko par message avec et sans).
- **Sauvegarde** : `copy_database` (`VACUUM INTO`) n'écrit que ce qui vit dans la base ; une base abîmée,
  qu'il refuse, est copiée page par page (`copy_pages`), restes compris.
- **Compte** : contrôle groupé de ses archives, puis tout est marqué en une transaction. La ligne
  et le secret sont effacés (octets mis à zéro) avec la dernière purge ; le WAL et les sauvegardes
  antérieures peuvent les contenir encore. Pas de clé étrangère vers le compte : traces et gels
  levés lui survivent.
- **Reconstruction d'index** : `start_requeue` puis `requeue_step`, reprise après arrêt.
- **Suppression** : contrôle et marque dans la même transaction, temps constant. La purge avance
  par lots ; un gel posé entre-temps la suspend pour l'archive. L'archive reste comme trace.
- **Taille stockée** : `stored_size` est fourni par l'appelant. Par archive ou compte, elle suit
  l'affinité des packs ; au niveau client, c'est tout ce qui occupe les packs.

## Tenir 30 millions de messages

Une empreinte est aléatoire : chaque index qui la contient réécrit une page au hasard par ligne, dans
le WAL puis dans la base, et doit tenir en mémoire. Mesuré avant ce schéma : 96 % des pages écrites
venaient de six index de ce genre.

- **Entiers partout** : `blobs.id`, `packs.num`, `threads.id`, internes à la crate (l'API garde les
  empreintes et les UUID). Leurs index grandissent par la fin.
- **8 octets d'empreinte indexés**, une fois par contenu et par message. La recherche compare toujours
  l'empreinte entière (`hash_is!`) : oublier le début indexé parcourrait la table, des essais lisent
  les plans. Une clé de conversation est indexée par 8 octets de son BLAKE3.
- **Unicité sans index UNIQUE** : seul `contents.rs` insère, dans la transaction de sa recherche ; un
  déclencheur refuse un doublon, `check_integrity` le chercherait. Tout s'efface par identifiant :
  un doublon perdu n'emporterait pas l'autre.
- **Pas de compteur de références** : les index `messages_recipe` et `message_blobs_blob` disent si
  un contenu est cité, les clés étrangères empêchent de l'effacer avant.
- **Partie** : `blob_id` si le message la stocke à part, sinon l'empreinte seule.
- **Report du WAL** (tous les 256 Mo) hors du verrou d'écriture : seul le lot qui le déclenche attend.
- **Suppression prioritaire** : une suppression ou un gel annule le lot en cours, qui reprend du début.
- **`fdatasync`** : SQLite est compilé avec `-DHAVE_FDATASYNC` (`.cargo/config.toml`), sinon il appelle
  `fsync`. Même garantie sous Linux, 4 à 5 ms au lieu de 12 à 14 par validation. arcmail-meta ne
  compile pas sans ce réglage. Vérifié sur le binaire de l'image, au démarrage de `serve` :
  `strace -f -y -e trace=fsync,fdatasync` montre 9 `fdatasync` et aucun `fsync` sur `*.sqlite*`.
- Essayé sans gain : pages de 8 Kio (70 % d'octets écrits en plus), WAL de 1 Go, cache de 256 Mo.
- Essayé sans effet net sur les attentes : report tous les 32 Mo (voir « Attentes pendant une ingestion »).

## Files durables

La base, le journal et l'index sont trois fichiers : chaque file est remplie dans la transaction
de l'opération, puis livrée et acquittée. Un arrêt fait au pire livrer deux fois.

- **Journal** : les opérations qui changent l'état prennent des `NewEvent` (JSON de l'appelant).
  `subject` (archive, compte, gel) est ajouté par la base. Dédoublonner sur `uid`, stable même
  après une restauration. Un lot, une bascule ou une étape de purge sans effet n'inscrit rien ;
  ceux de `purge_step` ne sont inscrits que quand une archive se termine.
- **Index** : une ligne par message, raison la plus forte (retiré, nouveau, texte joint,
  présence), `generation` renouvelée à chaque demande. La marque de suppression ne remplit rien :
  la recherche doit filtrer sur les archives actives jusqu'à la purge.
- **Extraction** : un résultat par empreinte de partie, effacé avec son dernier usage.

## Mesures (machine de build partagée, disque lent, release)

Lots de 1000, un client. « Avant » : empreintes répétées dans six index. Écrit = WAL et base.

| messages | avant | maintenant | écrit par message | base |
|---|---|---|---|---|
| 500 000 | 2 277 msg/s | 4 236 msg/s | 8,7 Ko | 0,65 Go |
| 1 million | 1 305 | 2 643 | 13,2 Ko | 1,05 Go |
| 2 millions | arrêté à 1,5 (804) | 2 452 | 16,3 Ko | 1,86 Go |
| 3 millions | | 2 224 | 18,3 Ko | 2,66 Go |
| 5 millions | | 2 134 | 16,7 Ko | 4,27 Go |
| 10 millions | | 1 277 | 21,8 Ko | 8,33 Go |
| 15 millions | | 1 244 | 23,5 Ko | 12,5 Go |
| 20 millions | | 777 | 24,2 Ko | 16,7 Go |
| 25 millions | | 876 | 24,4 Ko | 20,8 Go |
| 30 millions | | 844 | 24,7 Ko | 25,0 Go |

À partir de 5 millions : débit de la dernière tranche de 5 millions, génération des messages comprise,
avec `fdatasync` et d'autres compilations sur la machine. Base plus grosse que la mémoire (15 Go).

- À 3 millions, à froid (médiane de 9) : listes 3 à 8 ms, très grosse conversation 12 ms, pour 27 à
  98 lectures. À chaud, moins de 0,5 ms.
- À 30 millions, médianes :

| lecture | à froid | lectures disque | à chaud |
|---|---|---|---|
| liste d'une archive, première page | 8,0 ms | 76 | 0,24 ms |
| liste d'une archive, page au milieu | 11,2 ms | 103 | 0,25 ms |
| liste d'un dossier | 7,2 ms | 74 | 0,26 ms |
| très grosse conversation | 12,3 ms | 121 | 0,27 ms |
| petite conversation | 2,8 ms | 30 | 0,09 ms |
| détail de 50 messages | 29 ms | 250 | 2,3 ms |
| statistiques d'une archive | 86 ms | 799 | 5,2 ms |
| statistiques du client | 89 ms | 800 | 7,7 ms |

  Les listes ne ralentissent pas avec la taille. Un dossier plein de longues conversations lit plus
  (710 lectures, 79 ms à froid, mesuré à 500 000) : leur taille est comptée, jusqu'à 1 000 messages chacune.
- Purge de 200 000 présences : 14,6 s (avant 27 s). 500 000 pendant une ingestion : 368 s.
- `check_integrity` : 220 s à 3 millions, dont 160 pour le contrôle interne de SQLite. Sauvegarde :
  20 s. À 30 millions : 2 h 01 et 5 min 09. D'où le contrôle espacé et interruptible
  (`docs/entretien.md`).
- Débit et purge mesurés avant le passage à `fdatasync`. Par lots de 50 : 565 msg/s, limités par
  trois validations par lot (lot, journal, index).
- Suppression d'une archive à 3 millions (tâche et marque, 100 essais) :

| pendant | médiane | p95 | pire | dont attente du verrou (médiane, p95) |
|---|---|---|---|---|
| rien | 9 ms | 363 ms | 0,98 s | 0 |
| ingestion par lots de 50 (synchronisation) | 14 ms | 417 ms | 0,74 s | 1,5 ms, 42 ms |
| ingestion par lots de 1000 (import massif) | 53 ms | 668 ms | 1,75 s | 3 ms, 287 ms |

  Une validation en cours ne s'interrompt pas : plus le lot est gros, plus l'attente est longue. Le
  reste est le disque, partagé : la première ligne donne son bruit.
- La même à 30 millions :

| pendant | médiane | p95 | pire | dont attente du verrou (médiane, p95) |
|---|---|---|---|---|
| rien | 8 ms | 12 ms | 39 ms | 0 |
| ingestion par lots de 50 (444 msg/s) | 13 ms | 478 ms | 1,09 s | 0,9 ms, 27 ms |
| ingestion par lots de 1000 | 49 ms | 378 ms | 0,86 s | 3 ms, 93 ms |

- Archive de 5 millions de présences : marquée supprimée en 4 ms. Avec une durée de conservation, le
  contrôle qui compte les messages bloqués prend 6,8 s ; sans, 0,4 ms.
- Sa purge pendant une ingestion par lots de 1000 : 1 h 29, soit 940 présences par seconde, pour
  690 msg/s ingérés en même temps. Attente d'un lot : médiane 0,6 s, p99 10,9 s, pire 14,7 s ; étape
  de purge la plus longue 15 s. Ordre de grandeur d'un report du WAL, que seul son déclencheur attend.
  `check_integrity` ne trouve rien après la purge.
- Index d'empreintes seuls, à la taille de 30 millions : 1,7 Go sur 8 octets, 3,8 Go entiers ;
  1 217 msg/s contre 381 en partant d'un cache vide.
- Refaire : `env ARCMAIL_LOAD_MESSAGES=3000000 cargo test -p arcmail-meta --release load:: --
  --ignored --nocapture` (reprend après un arrêt).

## Attentes pendant une ingestion

Banc `load::disk` (copie de la base de 19 millions de messages, 15 Go, machine de build sans autre compilation,
115 s par passage, un seul passage de chaque). Médiane / p99 / maximum, en millisecondes :

| | report à 256 Mo | report à 32 Mo |
|---|---|---|
| ouvrir un message | 10 / 181 / 917 | 5 / 163 / 787 |
| liste de 50 | 57 / 442 / 1242 | 37 / 582 / 1078 |
| écriture de 4 Ko et `fsync` à côté | 14 / 668 / 1966 | 14 / 605 / 1023 |
| durée d'un report (médiane, maximum) | 5 420, 9 650 (3 fois) | 60, 4 140 (36 fois) |
| ingestion | 511 msg/s, 25,3 Ko écrits par message | 569 msg/s, 27,6 Ko |

Des reports plus petits sont plus courts, mais les attentes ne tombaient pas pendant les reports : à
256 Mo, toutes celles de plus d'une seconde tombaient pendant la validation d'un lot. L'écart est dans le
bruit, pour 9 % d'octets écrits en plus : 256 Mo est gardé. Pendant que d'autres compilaient sur le même
disque, des `fsync` ont attendu jusqu'à 10 s avec les deux réglages.

## Limites

- `body_text` n'est pas conservé (index de recherche seulement).
- Les doublons écrits en trop dans un pack et les restes d'un arrêt ne sont pas comptés dans
  `dead_bytes`. Un pack qui ne contient que cela est effaçable.
- `check_integrity` parcourt toute la base : à lancer en tâche de fond.
- La base n'est pas chiffrée (voir ARCHITECTURE.md). Les empreintes y sont sans clé : qui la lit peut y
  chercher un fichier qu'il possède.
- `X.sqlite.avant-migration` est l'ancienne base telle quelle, restes de suppressions compris, jusqu'à son
  effacement.
- Aucune source de temps externe : une horloge fausse dès la toute première écriture est crue,
  comme une confirmation donnée à tort.
