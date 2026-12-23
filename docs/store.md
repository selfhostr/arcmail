# Format des packs, version 1

Entiers en petit-boutiste, UUID en 16 octets dans l'ordre du texte, zones réservées à zéro. Tailles en octets.
Un pack : en-tête (128), [dictionnaire], blocs, [copie du dictionnaire], index, fin (240), sans trou. Les trois derniers n'existent que s'il est scellé : ses 240 derniers octets portent alors la signature de fin et un MAC juste. Le dictionnaire n'existe que si le drapeau le dit.
Algorithmes : BLAKE3, XChaCha20-Poly1305 IETF (`draft-irtf-cfrg-xchacha`, comme libsodium), zstd (RFC 8878).

**Sous-clés** (32 octets) : `BLAKE3.derive_key(contexte, clé du client)`, la clé du client faisant 32 octets. Contextes en ASCII. Chiffrement : `arcmail.store v1 2026-12-21 chiffrement des trames`. Authentification (`MAC` = BLAKE3 à clé) : `arcmail.store v1 2026-12-21 authentification des en-tetes`.

| En-tête du pack | | Fin de pack | |
|---|---|---|---|
| 0 (8) | `89 "ARCMPK" 0A` | 0 (128) | copie de l'en-tête |
| 8 (2) | version = 1 | 128 (8) | position de l'index |
| 10 (2) | drapeaux : bit 0 = dictionnaire | 136 (8) | longueur de la trame index |
| 12 (4) | réservé | 144 (8) | position de la copie du dictionnaire, ou 0 |
| 16 (16) | PackId | 152 (8) | nombre de blocs |
| 32 (16) | TenantId | 160 (8) | nombre de contenus |
| 48 (8) | ArchiveId, signé | 168 (32) | BLAKE3 du fichier sans ces 240 octets |
| 56 (8) | création, secondes Unix, signé | 200 (32) | MAC de 0..200 |
| 64 (32) | MAC de 0..64 | 232 (8) | `89 "ARCEND" 0A` |
| 96 (32) | BLAKE3 de 0..96, sans clé | | |

**Trame** (dictionnaire, bloc, index) : en-tête de 48 octets en clair, puis données chiffrées et sceau Poly1305 (16).

| Position | Contenu |
|---|---|
| 0 (4) | `A7 "ARC"` |
| 4 (1) | type : 1 bloc, 2 dictionnaire, 3 index |
| 5 (1) | codec : 0 brut, 1 zstd, 2 zstd + dictionnaire du pack |
| 6 (2) | réservé |
| 8 (8) | longueur des données chiffrées, sceau compris |
| 16 (24) | nonce aléatoire |
| 40 (8) | 8 premiers octets du BLAKE3 de 0..40 |

XChaCha20-Poly1305, AAD de 74 octets : `"arcmail-store-v1"` (16), version (2), TenantId (16), PackId (16), position de la trame dans le fichier (8), octets 0..16 de l'en-tête de trame.

**Clair d'une trame**
- Répertoire : nombre n (4, jamais 0), puis n × { BLAKE3 du contenu (32), `BlobKind` (1), longueur (8) }. `BlobKind` : 1 recette de message, 2 partie ; `docs/mime.md` dit comment en refaire un mail.
- Bloc : répertoire, jamais compressé, puis les données : les contenus bout à bout, passés ensemble par le codec (une seule trame zstd). Leur longueur en clair est la somme de celles du répertoire. `BlobLocation` = position de la trame + rang dans le répertoire, à partir de 0.
- Dictionnaire (codec 0) : BLAKE3 du dictionnaire (32), dictionnaire. S'il commence par `37 A4 30 EC`, c'est un dictionnaire zstd entraîné ; sinon ses octets servent d'historique brut (« raw content »). Les bibliothèques zstd le devinent seules.
- Index (codec 0) : nombre de blocs (4), puis pour chacun position (8), longueur de la trame (8), répertoire.

**Lire sans ce code** : `crates/store/tests/lecteur_independant.py`, écrit d'après cette page, relit et vérifie un pack. Il suit les trames depuis 128 jusqu'à la copie du dictionnaire ou l'index, ou jusqu'à la fin du fichier si le pack n'est pas scellé.

**Limites vérifiées avant d'allouer** : contenu 1 Gio, bloc visé 64 Mio, dictionnaire 16 Mio, trame 1 Gio + 64 Mio et jamais plus que le fichier, 2^24 contenus par pack.

## Décisions

- **Positions** : `append` rend la position définitive tout de suite (le bloc en cours commence à la fin du fichier), mais elle ne vaut qu'après un `flush` réussi.
- **Tout est vérifié deux fois** : chaque bloc est redécodé en mémoire avant d'être écrit (barrette défaillante, bogue de zstd), et l'empreinte du clair est recalculée à chaque lecture, cache compris.
- **Copies de l'en-tête et du dictionnaire** au scellement : ce sont les deux seules zones dont la perte condamnerait tout le pack.
- **Dégât au milieu** : sans index, le balayage se recale sur la prochaine trame, même après un secteur que le disque refuse de lire. Un octet faux ne perd que son bloc. L'en-tête de trame n'a qu'une somme de contrôle sans clé : le type d'une trame qui ne se déchiffre pas n'est jamais cru.
- **Reprise** : `resume` coupe la fin illisible, mais refuse si cela toucherait un bloc que la base connaît. Sans la base, il refuse aussi si un index nomme un bloc perdu ou si le disque refuse de lire.
- **Empreinte du fichier sans clé** : un tiers peut la contrôler (`head -c -240 x.pack | b3sum`), le journal peut l'ancrer.
- **Dictionnaire** : il contient des morceaux de mails. Un dictionnaire par client, jamais partagé.
- **Versions futures** : les 12 premiers octets et la somme de contrôle en 96..128 ne bougeront pas. Les packs de `crates/store/tests/fixtures` doivent rester lisibles pour toujours ; ne pas les régénérer.

## Limites

- Pas de code correcteur : un bloc abîmé est détecté et nommé, pas réparé. Il faut une sauvegarde.
- Un pack scellé dont la fin est coupée net ressemble à un pack non scellé : la base doit savoir lesquels sont scellés (`VerifyReport::sealed`).
- Sur un pack non scellé, un dernier bloc abîmé ressemble à une écriture coupée (`Part::Tail`) : seule la base tranche.
- **Quelqu'un qui écrit sur le disque sans la clé** ne peut ni lire, ni fabriquer, ni déplacer un contenu. Il peut effacer un pack, le couper après un bloc, ou le remplacer par une ancienne version de lui-même : le fichier paraît alors sain. Deux fichiers échangés aussi, sauf par `PackPool` : `PackReader::open` ne compare pas le nom à `info().pack`. La base doit retenir de chaque pack scellé sa taille et son `file_hash`, et les comparer à `verify`.
- L'en-tête d'un pack non scellé n'a pas encore de copie. S'il est abîmé, `open` échoue ; les blocs restent déchiffrables à partir des identifiants connus de la base, mais l'outil n'est pas écrit.
- Le dictionnaire non plus : s'il est abîmé avant le scellement, tous les blocs compressés avec lui sont perdus.
- Un fichier plus court que 128 octets vient d'un crash pendant `create` : il n'a jamais rien contenu.
- La relecture de contrôle de `rewrite` peut venir du cache du noyau, pas du disque. Un scrub ultérieur couvre ce cas.
- Après une erreur d'écriture, continuer dans un nouveau pack, sans reprendre l'ancien avant un redémarrage.
- La taille des blocs et leur nombre sont visibles sans clé, comme les identifiants de l'en-tête.
- Un contenu passe entier en mémoire ; écrire une pièce jointe demande jusqu'à quatre fois sa taille.
- Valeurs de `Compression::FAST` et `STRONG` provisoires, en attente du benchmark. Le format n'en dépend pas.
