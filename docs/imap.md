# arcmail-imap

## Décisions
- **Lecture seule** : LIST, STATUS, EXAMINE, UID SEARCH, UID FETCH avec `BODY.PEEK[]`. Un test relit toutes les commandes envoyées. Seul `cleanup.rs`, sur sa propre connexion, sait écrire : voir `docs/nettoyage.md`.
- **async-imap ne sert que d'analyseur** (`async_imap::imap_proto`). Sa `Session` avale les `NO` d'un FETCH, réserve sans limite la taille annoncée et journalise en `trace` le mot de passe et les mails. Le découpage (`wire.rs`) est à nous : longueurs vérifiées avant réservation, profondeur bornée, panique de l'analyseur rattrapée (`INTERNALDATE NIL`).
- **Tout est borné, commande par commande** : 1 Mio par ligne (16 pour une recherche), 16 Mio par réponse, 64 Kio pour CAPABILITY, 20 000 dossiers, 1 000 octets et 100 niveaux par nom, 100 drapeaux et 4 Kio par message (le surplus est laissé, dit au journal ; le message est gardé). Un nom démesuré compte comme illisible : signalé, les autres dossiers sont archivés.
- **Débit minimal** : une réponse commencée apporte au moins 60 Kio par minute, sinon la connexion est refaite. Huit lectures trop lentes de suite, et le dossier attend le passage suivant.
- **Rien de neuf ne coûte qu'une demande** (`trust_status`) : l'état de tous les dossiers est demandé d'un coup (`STATUS` envoyés par vingt, sans extension), sur une seule connexion. Ne s'ouvrent que ceux dont la numérotation a changé, qui ont un échec à retenter, ou dont UIDNEXT ne suit pas exactement le dernier UID archivé. Refus, réponse double, illisible ou pour un autre dossier : le dossier s'ouvre. Connexion perdue pendant la demande : tout s'ouvre, et on ne la fait plus à ce serveur. Rien ne prouvant que ces états disent vrai, le moteur rouvre tout une fois par jour et au démarrage.
- **UID réutilisés** : un serveur remis à une sauvegarde (instantané, dossier restauré) garde l'UIDVALIDITY et redonne des UID déjà vus. UIDNEXT au plus égal au dernier UID traité, sans message au-delà, le prouve : vu à chaque passage. S'il est déjà repassé au-dessus, chaque ouverture compare taille, date et Message-ID des 10 derniers messages archivés que le serveur a encore, cherchés parmi les 200 derniers, avant d'archiver quoi que ce soit de neuf : ensuite, plus rien ne le montrerait. Deux différences sur trois disent un autre message. Le point de reprise est alors oublié (`rewind`) et le dossier relu depuis le début. L'ancien message et le nouveau restent tous deux archivés, sous le même UID. Au journal (`mail_server_rewound`), dans le bilan (`rewound`), et en alerte une semaine (`MailServerRewound`).
- **Relire n'est pas retélécharger** : jusqu'au plus grand UID archivé, seules la taille, la date et le Message-ID sont demandés, par 500 (environ 200 octets par message) ; ce qui est déjà archivé tel quel est passé. Ce contrôle coûte deux questions par dossier ouvert, et quelques Kio, quelle que soit sa taille.
- **Autre boîte** : hôte, port ou identifiant changés, tous les points de reprise du compte sont oubliés, de la même façon. Un lot de l'ancienne boîte encore en route ne les rétablit pas (`IngestBatch::resumed`).
- **Octet nul** : interdit en IMAP, il trahit un fichier mal relu. Le message est redemandé ; sain cette fois, c'est cette version qui est gardée. Abîmé deux fois pareil, il est archivé tel quel, compté avec les tailles fausses, et inscrit parmi les échecs : l'ouverture complète du jour le redemande (100 par dossier au plus, au hasard), et une bonne version s'ajoute à la première.
- **UIDNEXT n'est jamais une limite** : la dernière recherche va jusqu'à `*`.
- Lots bornés par RFC822.SIZE (50 messages, 32 Mo) ; un message plus gros est lu seul, jusqu'à 128 Mo. Ce qui dépasse de moitié sa taille annoncée est redemandé seul, avec la place du plus gros message permis.
- **Lots répartis, livraison ordonnée** : un meneur par dossier planifie et télécharge, les connexions libres prennent les lots suivants. Le sink les reçoit dans l'ordre des UID, seul endroit où le checkpoint avance ; le téléchargement continue pendant l'écriture.
- **Mémoire** : `max_buffered_bytes` (128 Mo) pour tout le compte ; un seul lot de tête peut le dépasser, ce qui évite l'interblocage. `shared_memory` (`MemoryPool`) ajoute une limite commune à tous les comptes : part égale pour ce qui est pris d'avance, place libre pour les lots de tête, et un seul dépassement à la fois, tous comptes confondus. Un lot de tête d'un 256e de la limite (1 Mio) passe toujours : quelques gros messages lents n'arrêtent pas le courrier des autres. Hors compte : la seconde lecture d'un message de taille fausse.
- **Taille différente de RFC822.SIZE** (celle de la réponse, sinon celle lue pour former le lot) : le message est relu ; deux lectures identiques, il est archivé, compté (`size_mismatches`, une fois par contenu) et signalé avec dossier et UID. `strict_size` rétablit le refus.
- **Message fautif** : refus, contenu vide ou absent, deux lectures différentes, trop gros, ou trois coupures quand il est demandé seul. Il est enregistré en échec, retenté au passage suivant, et le dossier continue.
- **Identifiants refusés** : arrêt immédiat. Un `NO` n'est réessayé que si le serveur dit être saturé (`[LIMIT]`, `[UNAVAILABLE]`, `[INUSE]`, « too many »).
- Dossier renommé : relu sous son nouveau nom, le sink déduplique. Dossier disparu : rien n'est retiré.
- TLS : certificats du système, autorité en plus, ou empreinte SHA-256 épinglée (qui remplace toute autre vérification). Fournisseur `ring`.

- `allowed_networks` : contrôle sur chaque adresse résolue, à chaque connexion et reconnexion, celle-là même qui est jointe. Aucun octet ne part vers une adresse refusée. Vide : les adresses publiques seulement (`networks.rs`, règles dans [control.md](control.md#réseaux-autorisés-et-horodatage)).
- Un essai de connexion dure 30 secondes au plus.

## Attendu du sink
Un UID livré avec succès sort de `failed_uids` ; un changement d'UIDVALIDITY les efface.

## Limites
- Pas d'OAuth2, COMPRESS, CONDSTORE ni IDLE. Les drapeaux d'un message déjà archivé ne sont pas resynchronisés.
- Un mail reçu puis effacé pour de bon entre deux passages (15 minutes au départ) n'est jamais archivé.
- Un serveur qui annonce un UIDNEXT figé fait attendre ses nouveaux messages jusqu'à la prochaine ouverture complète, un jour au plus.
- UID réutilisés, non vu : UIDNEXT repassé au-dessus, et aucun message archivé sous ces UID pour en témoigner (supprimés de l'archive pour leur âge, jamais archivés, ou les 200 derniers tous partis du serveur). UIDNEXT retombé exactement où il était : vu au message suivant, ou à l'ouverture complète du jour. Un message neuf qui aurait la taille, la date à la seconde et le Message-ID de l'ancien passe pour lui ; le nettoyage le voit au contenu.
- Un soupçon (UIDNEXT plausible) que la relecture ne confirme pas n'est plus écouté pendant un jour dans ce dossier : un serveur qui décrit mal ses messages le ferait sinon relire à chaque passage.
- Un serveur qui recalcule UIDNEXT après chaque suppression (contraire à la RFC) ne fait rien perdre, mais il est signalé et relu chaque fois que son dernier message part, nettoyage compris.
- Un échec supprimé du serveur reste signalé à chaque passage : `core` n'a pas de moyen de le clore.
- Sur un lien qui coupe sans cesse, un message sain peut être enregistré en échec après trois coupures (repris au passage suivant).
- Un serveur qui tronque toujours un message au même endroit, avec une réponse bien formée, le fait archiver tronqué : seul l'avertissement le dit.

## Essais contre Dovecot
Voir l'en-tête de `crates/imap/tests/dovecot.rs`.
