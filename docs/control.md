# control : clients, accès, droits, clés

`<data_dir>/control.sqlite` (WAL, `synchronous=FULL`, `secure_delete`, 0600). Migrations numérotées ; une base plus récente que le code est refusée. SQL portable vers Postgres (les PRAGMA, `VACUUM` et le point de contrôle du WAL sont propres à SQLite).

## Schéma
| Table | Contenu |
|---|---|
| `meta` | empreinte de la clé maître, clé d'instance emballée, jeton de démarrage, purge en attente |
| `tenants` | nom, dates, auteur de la suppression, clé emballée (NULL une fois supprimé) |
| `users`, `memberships`, `account_grants` | Argon2id, admin d'instance, rôle par client, comptes lisibles |
| `sessions`, `api_tokens`, `token_accounts` | empreinte BLAKE3 du secret, expiration, révocation ; port d'ouverture d'une session (une session `web` est refusée en administration) |
| `throttle`, `known_sources` | limitation des connexions |
| `settings`, `secret_settings` | réglages en JSON ; réglages chiffrés |
| `second_factors`, `recovery_codes` | secret TOTP chiffré, dernier pas accepté ; empreintes des codes de secours |
| `challenges` | état entre le mot de passe et le code |
| `security_events` | retraits à inscrire au journal de chaque client |

## Ce qui attend le disque
Tout, sauf trois écritures (`write_relaxed`, `synchronous=NORMAL`) : les compteurs d'essais, la session neuve et la date de dernière utilisation d'un jeton. Sur un disque chargé par une ingestion, une connexion attendait sinon deux synchronisations, et tenait pendant ce temps le verrou dont `authenticate` a besoin. Une coupure de courant peut perdre ce qui a été écrit ainsi depuis la dernière écriture synchronisée ou le dernier report du WAL : des essais manqués ne sont plus comptés, une session ouverte est à rouvrir, une date d'utilisation recule. La base reste cohérente. Mesuré pendant une ingestion (banc `load::disk` d'arcmail-meta, un passage de chaque, médiane / p99 / maximum) : connexion à 61 / 706 / 1943 ms avant, 35 / 54 / 77 ms après.

**Règle pour tout ajout** : ce qui retire un accès ou consomme un secret attend le disque. Cela vaut pour le second facteur : code de secours consommé, code à usage unique déjà accepté (son compteur), activation et retrait. Après une coupure, un code qui a servi ne doit pas resservir. Une connexion qui consomme un code l'écrit donc par `write`, avant ou avec la session, jamais par `write_relaxed`.

## Droits (refus par défaut)
| Action | Admin instance | Admin client | Auditeur | Utilisateur |
|---|---|---|---|---|
| Administrateurs, clé maître, réglages, créer et supprimer des clients | oui | non | non | non |
| Voir le client | oui | oui | oui | oui |
| Lire les mails | non | tous | tous | comptes listés |
| Journal | non | oui | oui | non |
| Voir les utilisateurs | oui | oui | oui | non |
| Gérer les utilisateurs | oui | oui | non | non |
| Supprimer une archive ou un compte, rétention, gel, vieux mails | oui | oui | non | non |
| Comptes mail, import, nettoyage de la boîte, jetons d'API | non | oui | non | non |

Les droits ne valent que chez le client du rôle, sauf pour l'admin d'instance, qui supprime partout sans rôle et sans rien lire. L'admin d'instance peut s'ajouter à un client : c'est explicite et visible, ce n'est pas une barrière contre quelqu'un qui tient déjà le serveur et la clé. Un admin client n'agit sur le mot de passe d'un utilisateur que si celui-ci n'existe que chez lui. Un jeton d'API est lié à un client (intégration Plimail), n'administre jamais l'instance, ne gère ni utilisateurs ni jetons même avec le rôle admin, et survit à son créateur. Le dernier admin d'instance actif est intouchable ; le dernier admin d'un client n'est retirable que par l'admin d'instance.

## Clés
Clé maître (32 octets) → emballe (XChaCha20-Poly1305, données associées = usage, client, version) une clé par client et une clé d'instance. Les secrets (mots de passe IMAP) sont chiffrés avec une sous-clé, liés à la portée et à l'objet ; le résultat est à stocker par l'appelant.

Source : `ARCMAIL_MASTER_KEY`, sinon `ARCMAIL_MASTER_KEY_FILE`, sinon `<data_dir>/master.key`, créé au premier démarrage. Une clé absente ou fausse bloque le démarrage ; aucune n'est régénérée. Une base vide à côté d'un dossier `tenants/` rempli est refusée aussi.

**Sauvegarde.** Exporter la forme de secours (`ARCKEY1-XXXX-…`, somme de contrôle), la ranger hors du serveur. Elle a le même format que le fichier : la recopier dans `master.key` suffit. Perdre la clé = perdre toutes les archives. `master.key` dans `data/` part avec les copies du dossier : contre le vol d'un disque ou d'une sauvegarde, la fournir par secret séparé. Sauvegarder `control.sqlite` par l'API de sauvegarde de SQLite ou serveur arrêté, avec ses fichiers WAL.

**Rotation** (clé gérée) : sous verrou, écriture de `master.key.next`, réemballage en une transaction, renommage. Après un crash, l'ouverture garde l'ancienne clé ou termine le renommage selon l'empreinte en base. Clé externe : `rotate_master_key_to` après avoir enregistré la nouvelle. Refaire la copie de secours. La rotation ne change pas les clés des clients.

**Suppression d'un client** : clé écrasée, `VACUUM`, WAL tronqué. Si un lecteur bloque, c'est signalé et retenté à l'ouverture. Les sauvegardes antérieures gardent la clé : les données y restent lisibles avec la clé maître jusqu'à leur expiration. Les blocs libérés par le disque (SSD, instantanés) ne sont pas effacés.

## Réglages réseau
`cors_origins` (20 au plus, `http(s)://hote[:port]` en minuscules, ni chemin ni `*` ni `null`) et `trusted_proxies` (32 adresses au plus). Vides par défaut : l'API applique alors ses options de démarrage.

## Réseaux IMAP et horodatage
`imap_allowed_networks` (CIDR, 64 au plus) : vide, tout est permis ; rempli, la connexion IMAP n'est ouverte que vers une adresse résolue qui y figure. Un mot de passe d'horodatage n'est enregistré, et une adresse en `http://` distante refusée avec lui, que pour ne jamais partir en clair.

`mailbox_cleanup` (vrai par défaut) : faux coupe aussitôt tout nettoyage de boîte, chez tous les clients (`docs/nettoyage.md`).

## Connexion
Argon2id 19 Mio, t=2, p=1, re-haché si les paramètres changent. Utilisateur inconnu : même calcul. Essais comptés avant vérification : couple identifiant+origine (5 libres, puis 1 s doublé, 15 min), origine (20), identifiant (50, 60 s au plus, ignoré depuis une origine déjà connue). `source` doit être l'adresse vue par le serveur. Une réussite annule exactement son propre essai, compteur et délai ; ce qu'un autre essai a posé entre-temps reste.

`Access` est une photo des droits. Un travail long les relit (`authenticate`) et compare avec `Access::covers`.

## Double authentification
TOTP (RFC 6238, SHA-1, 6 chiffres, 30 s), un pas toléré avant et après ; un pas déjà accepté et ceux d'avant sont refusés. Dix codes de secours de 80 bits, à usage unique, gardés en BLAKE3. Activation par la personne : mot de passe, clé, premier code juste.

- Après le bon mot de passe, aucune session : un état de 5 min (10 pour une activation imposée), lié au port, à usage unique, fermé par 5 codes faux ou un changement de mot de passe. Le serveur ne dit rien du second facteur avant.
- Codes freinés à part des mots de passe, par couple, origine et compte (20 libres puis 15 min au plus, depuis une origine inconnue seulement) ; l'origine n'est « connue » qu'après une connexion complète. Qui connaît le mot de passe peut retarder de 15 min au plus la connexion du titulaire depuis un nouvel endroit.
- `require_two_factor` : `off` (défaut), `admins` (instance ou client), `all`. Il agit à la connexion suivante ; les sessions ouvertes et les jetons d'API continuent. Créer un jeton depuis une session demande un code neuf.
- Retirer celle d'un autre : mêmes droits que son mot de passe, jamais la sienne. En dernier recours `arcmail two-factor reset <identifiant> --data-dir …`. Sessions fermées, évènement `second_factor_removed` au journal des clients de la personne (tous s'il n'est nulle part).

## Limites
- Qui peut changer le mot de passe de quelqu'un et retirer son second facteur peut prendre son compte : les deux sont des droits d'administrateur, journalisés.
- Sans aucun client, un retrait n'a pas de journal : la trace du serveur seule.
- Une horloge qui a reculé de plus d'une heure après un code accepté : le dernier pas est oublié, ce code pourrait resservir une fois l'heure repassée.
- Un code TOTP n'arrête pas une page d'hameçonnage qui le relaie aussitôt.
- La mémoire d'Argon2 est consommée par essai : l'API doit borner les connexions simultanées.
- Qui peut écrire dans `control.sqlite` peut se donner des droits : seules les clés sont authentifiées.
- À la suppression d'un compte mail, appeler `remove_account_grants` (un identifiant réutilisé hériterait des droits).
