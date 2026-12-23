# arcmail-imap

## Décisions
- **Lecture seule** : EXAMINE, UID SEARCH, UID FETCH avec `BODY.PEEK[]`. Un test relit toutes les commandes envoyées. Seul `cleanup.rs`, sur sa propre connexion, sait écrire : voir `docs/nettoyage.md`.
- **async-imap ne sert que d'analyseur** (`async_imap::imap_proto`). Sa `Session` avale les `NO` d'un FETCH, réserve sans limite la taille annoncée et journalise en `trace` le mot de passe et les mails. Le découpage (`wire.rs`) est à nous : longueurs vérifiées avant réservation, profondeur bornée, panique de l'analyseur rattrapée (`INTERNALDATE NIL`).
- Lots bornés par RFC822.SIZE (50 messages, 32 Mo) ; un message plus gros est lu seul, jusqu'à 128 Mo.
- **Lots répartis, livraison ordonnée** : un meneur par dossier planifie et télécharge, les connexions libres prennent les lots suivants. Le sink les reçoit dans l'ordre des UID, seul endroit où le checkpoint avance ; le téléchargement continue pendant l'écriture.
- **Mémoire** : `max_buffered_bytes` (128 Mo) pour tout le compte ; un seul lot de tête peut le dépasser, ce qui évite l'interblocage. `shared_memory` (`MemoryPool`) ajoute une limite commune à tous les comptes : part égale pour ce qui est pris d'avance, place libre pour les lots de tête, et un seul dépassement à la fois, tous comptes confondus. Hors compte : la seconde lecture d'un message de taille fausse.
- **Taille différente de RFC822.SIZE** : le message est relu ; deux lectures identiques, il est archivé, compté (`size_mismatches`, une fois par contenu) et signalé avec dossier et UID. `strict_size` rétablit le refus.
- **Message fautif** : refus, contenu vide ou absent, deux lectures différentes, trop gros, ou trois coupures quand il est demandé seul. Il est enregistré en échec, retenté au passage suivant, et le dossier continue.
- **Identifiants refusés** : arrêt immédiat. Un `NO` n'est réessayé que si le serveur dit être saturé (`[LIMIT]`, `[UNAVAILABLE]`, `[INUSE]`, « too many »).
- Dossier renommé : relu sous son nouveau nom, le sink déduplique. Dossier disparu : rien n'est retiré.
- TLS : certificats du système, autorité en plus, ou empreinte SHA-256 épinglée (qui remplace toute autre vérification). Fournisseur `ring`.

- `allowed_networks` : contrôle sur chaque adresse résolue, à chaque connexion et reconnexion, celle-là même qui est jointe. Aucun octet ne part vers une adresse refusée.

## Attendu du sink
Un UID livré avec succès sort de `failed_uids` ; un changement d'UIDVALIDITY les efface.

## Limites
- Pas d'OAuth2, COMPRESS, CONDSTORE ni IDLE. Les drapeaux d'un message déjà archivé ne sont pas resynchronisés.
- Un serveur qui réutilise la même UIDVALIDITY après avoir recréé un dossier ferait sauter des messages (contraire à la RFC).
- Un échec supprimé du serveur reste signalé à chaque passage : `core` n'a pas de moyen de le clore.
- Sur un lien qui coupe sans cesse, un message sain peut être enregistré en échec après trois coupures (repris au passage suivant).
- Un serveur qui tronque toujours un message au même endroit, avec une réponse bien formée, le fait archiver tronqué : seul l'avertissement le dit.

## Essais contre Dovecot
Voir l'en-tête de `crates/imap/tests/dovecot.rs`.
