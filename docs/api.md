# API (`arcmail-api`)

REST sous `/api/v1`, description OpenAPI 3.1 dans [`openapi.json`](openapi.json), servie sur `/api/v1/openapi.json`. Régénérer : `UPDATE_OPENAPI=1 cargo test -p arcmail-api committed_openapi` (un test échoue si le fichier est périmé).

```sh
API=http://127.0.0.1:8485/api/v1   # administration ; 8484 : consultation seulement
# Premier démarrage (sinon `arcmail init`) : le jeton est dans <data>/setup-token.
curl -X POST $API/setup -H 'content-type: application/json' -d @premier-admin.json
TOKEN=$(curl -s -X POST $API/auth/login -H 'content-type: application/json' -d @connexion.json | jq -r .token)
curl -H "Authorization: Bearer $TOKEN" $API/tenants
curl -H "Authorization: Bearer $TOKEN" -X POST $API/tenants/$T/search \
     -H 'content-type: application/json' -d '{"text":"facture","limit":20}'
curl -H "Authorization: Bearer $TOKEN" -OJ $API/tenants/$T/messages/12/raw
curl -H "Authorization: Bearer $TOKEN" -X POST --data-binary @boite.mbox \
     -H 'content-type: application/octet-stream' "$API/tenants/$T/archives/1/import?format=mbox"
# Un export Arcmail (ou un ZIP de .eml et .mbox) se renvoie tel quel avec format=zip.
curl -H "Authorization: Bearer $TOKEN" -X POST $API/tenants/$T/export -o export.zip \
     -H 'content-type: application/json' -d '{"format":"eml","archive":1}'
```

`connexion.json` : `{"login":"…","password":"…"}`. Un fichier évite le mot de passe dans `ps`.

## Décisions

- Jeton `arc_…` (intégration, lié à un client) ou session `arcs_…` (mot de passe). CORS fermé ; origines nommées une à une, `*` refusé, jamais avec les cookies.
- Origines et relais de confiance sont des réglages (`PATCH /settings`), pris en compte sans redémarrage. Les options de `serve` ne servent que tant que la liste est vide.
- Erreurs : `{"error":{"code","message","details"?}}`. Codes stables : `unauthorized`, `bad_credentials`, `bad_code`, `code_required`, `challenge_expired`, `second_factor_required`, `forbidden`, `not_found`, `invalid_value`, `invalid_json`, `invalid_query`, `retained`, `legal_hold`, `conflict`, `sync_running`, `sync_blocked`, `login_taken`, `last_admin`, `rate_limited`, `too_large`, `busy`, `timeout`, `disk_full`, `damaged`, `import_failed`, `imap_*`, `internal`.
- Interdit et absent restent indiscernables (`not_found`) quand le moteur les confond.
- Téléchargements : `attachment`, `nosniff`, CSP `sandbox`, et type générique hors d'une liste sûre (ni HTML, ni SVG, ni XML).
- Un corps n'est rendu que par `…/render`, nettoyé, avec sa propre CSP (voir [render.md](render.md)).
- La recherche est un `POST` : les mots cherchés ne finissent pas dans les journaux d'un relais.
- Import : `format=eml`, `mbox` ou `zip` (voir [transfer.md](transfer.md)) ; `mbox_variant` pour un mbox venu d'ailleurs.
- Un fichier importé est écrit dans `<data>/tmp` (0700) après contrôle des droits, un ZIP y est extrait ; l'export y est préparé puis part en zip avec son manifeste. `tmp` est vidé au démarrage.
- Client parti : l'import ou l'export en cours est annulé (et journalisé). Les autres appels au moteur finissent ; leur nombre reste borné.
- Un corps JSON arrive en 60 s au plus, même là où la réponse n'a pas de délai (export, restauration).
- Droits relus après la réception d'un corps JSON, puis chaque seconde pendant un import ou un export, envoi du zip compris : retirés, la requête s'arrête.
- Partage entre clients : un quart des appels simultanés, la moitié des transferts et de la mémoire des téléchargements au plus chacun. Au-delà, `busy` pour lui seul. L'authentification a ses propres places.
- Un import ou un export s'arrête (`disk_full`) quand il reste moins de 1 Gio sur le disque : plein, il arrêterait l'archivage de tous.
- Donner un droit sur un compte inconnu est refusé : il vaudrait pour un compte créé plus tard.
- `/healthz` : vivant. `/readyz` : prêt ; les alertes critiques seulement avec le jeton d'un administrateur de l'instance.

## Lecture à l'écran

Mêmes droits que la lecture d'un message (`UNAAAN`) ; la liste de tous les comptes comme la recherche (`UNAAAA`, vide sans compte lisible).

- `GET …/messages/{m}/render?theme=dark|light&remote_images=0|1&invert=0|1` : page HTML. En-têtes `x-arcmail-remote-images` (images distantes retirées que `remote_images=1` chargerait), `x-arcmail-light-only`, `x-arcmail-truncated`, repris en `<meta name="arcmail-…">`. Cadrable par la même origine seulement.
- `GET …/messages/{m}/headers` : `{"headers":[{"name","value"}],"truncated"}`, décodés, dans l'ordre. Le brut : `…/raw`.
- `GET …/attachments/{n}?inline=1` : affiché seulement si le contenu est un PNG, JPEG, GIF, WebP, BMP, PDF ou du texte (servi `text/plain`) ; sinon téléchargement. La CSP `sandbox` empêche le lecteur PDF de certains navigateurs en navigation directe : passer par `fetch` et un `blob:`.
- `GET …/messages/{m}/attachments.zip` : pièces et messages joints, sans les images du corps ; noms assainis et distincts. 2000 pièces et 512 Mio au plus (`too_large`), 404 sans pièce. Préparé dans `<data>/tmp`, sans jamais tenir toutes les pièces en mémoire ; 507 `disk_full` si la place manque.
- `GET /tenants/{t}/messages?account=&cursor=&limit=` : tous les messages lisibles, des plus récents aux plus anciens, une ligne par présence. Préféré à `POST /search` à texte vide : il ne dépend pas de l'index de recherche, rend les mêmes lignes qu'un dossier et ne compte pas de total.
- Listes et recherche : objet coupé à 1000 octets, `from` et `to` à 20 adresses, la fiche a tout. Une page trop lourde s'arrête avant `limit` : suivre `next` jusqu'à son absence. Mémoire réservée jusqu'à la fin de l'envoi, sinon 503 `busy`.
- Les lignes de liste portent `to` (20 au plus), `thread_key` et `thread_count` (au plus 1000) ; les dossiers, `messages`.

### Journal d'accès

Les consultations restent regroupées : une ligne par appelant et archive toutes les cinq minutes, avec leur nombre. Ce nombre compte une ouverture, pas ses requêtes : le rendu, les en-têtes et une pièce affichée (`inline=1`) ne comptent pas si le même appelant a consulté ce message dans les cinq minutes. Les lectures explicites (détail, brut, texte, téléchargement, ZIP) comptent toujours.

## Installation, clients et comptes

- `GET /setup` : `{"needed"}`, sans jeton, sur le port d'administration ; rien d'autre.
- `GET /tenants/{id}/deletion-check` : ce qui bloque la suppression d'un client (`held`, `blocked`, `first_possible`, `rules_unconfirmed`, `clock_unconfirmed`), en nombres et dates. Administrateur de l'instance, avec ou sans rôle chez lui.
- `GET /tenants/{id}/account-directory` : `id`, `name`, `address` des comptes, pour qui lit tout ou gère les utilisateurs chez ce client (l'administrateur de l'instance sans rôle compris). La fiche d'un client porte leur nombre (`accounts`) pour les mêmes.
- `server` d'un compte (hôte et identifiant IMAP) : rendu aux seuls administrateurs du client et de l'instance, jamais sur le port de consultation ; `null` sinon. `imap` dit à tous si le compte se relève.
- `manageable` sur un utilisateur : l'appelant peut changer son mot de passe, le désactiver ou le supprimer.

## Deux ports

| | Consultation (8484) | Administration (8485) |
|---|---|---|
| `healthz`, `readyz` | oui (sans alertes) | oui |
| `auth/login`, `logout`, `me`, `password`, `second-factor/…` | oui | oui |
| lecture des clients, comptes, archives, dossiers, messages (page, en-têtes, texte, pièces, original), statistiques d'une archive, `search`, `export` | oui | oui |
| tout le reste (`setup`, `openapi.json`, import, suppression, réglages…) | 404 `not_served` | oui |

Les droits de [control.md](control.md) s'appliquent ensuite, identiques : le port ne fait que retirer. La liste est dans `port.rs` ; une route absente de cette liste n'existe pas en consultation, et l'essai `every_route_is_filed_under_a_port` échoue tant qu'elle n'est rangée nulle part. Jetons `arc_` : les deux ports. Session ouverte en consultation : refusée en administration, en cookie comme en `Bearer`.

## Double authentification

Règles dans [control.md](control.md#double-authentification).

- `POST /auth/login` rend 200 (session) ou, mot de passe juste, 202 `{step, challenge, expires_at}` sans cookie ni jeton. `step` : `code` ou `enroll`. Le `challenge` (`arcc_…`) n'ouvre que les routes ci-dessous, sur le même port.
- `step=code` : `POST auth/second-factor/verify {challenge, code}` (six chiffres ou code de secours) ouvre la session.
- `step=enroll` : `setup {challenge}` rend `{secret, uri, qr}`, puis `setup/confirm {challenge, code}` ouvre la session avec `recovery_codes`.
- Avec session : `GET auth/second-factor`, `enroll {password}`, `activate {code}`, `disable` et `recovery-codes {password, code}`. Un mot de passe ou un code faux y répond 422 : la session reste bonne.
- `POST /tenants/{t}/tokens` depuis une session : `code` neuf si la personne a la double authentification (422 `code_required`). Les jetons existants ne changent pas.
- `DELETE /users/{user}/second-factor` : la retirer à un autre. `two_factor` sur un utilisateur ; `require_two_factor` dans les réglages.

## Session d'un navigateur

- `POST /auth/login` avec `X-Arcmail-Client: web` : cookie `arcmail_web` ou `arcmail_admin` (`HttpOnly`, `SameSite=Strict`, `Path=/`), jeton absent de la réponse. `Secure` derrière un relais déclaré qui dit `X-Forwarded-Proto: https`, ou si l'`Origin` est en `https://`.
- Par cookie, tout sauf GET et HEAD exige l'en-tête et une `Origin` égale à l'hôte (`X-Forwarded-Host` d'un relais déclaré, sinon `Host`) : 403 `bad_origin`. La connexion par cookie l'exige aussi.
- Par cookie, une image de page (`Sec-Fetch-Dest: image`) ne lit qu'une pièce jointe, sinon 403 : un mail ne fait pas consulter l'archive par ses images distantes.
- `GET /auth/me` rend `login`, le nom de connexion de l'appelant (nul pour un jeton d'API).
- `Authorization: Bearer` l'emporte sur le cookie, même faux. `logout` et le changement de mot de passe effacent le cookie.
- Limite : derrière une connexion en clair, le cookie passe en clair, comme le mot de passe. Les essais de mot de passe d'un identifiant sont comptés pour les deux ports ensemble.

## Interfaces

`<ARCMAIL_WEB_DIR>/mail` à la racine de 8484, `admin` à celle de 8485. Hors `/api`, une adresse inconnue rend `index.html` (`no-cache`) ; `assets/` est gardé un an, un fichier absent y rend 404 ; les `.br` et `.gz` voisins, produits à la construction, sont servis. Les réponses de l'API ne sont volontairement pas compressées : une même réponse mêle des contenus d'expéditeurs et de tiers, que la taille compressée laisserait deviner. CSP sans script en ligne (`frame-src 'self' blob:` pour le corps d'un mail et un PDF). Côté API, rien n'encadre une réponse (`frame-ancestors 'none'`), sauf la page d'un mail par sa propre origine. Dossier absent : une page courte le dit, l'API répond.

## Pour les écrans

- Gel sur tout le client : `POST …/holds` avec `tenant: true` (un seul de `archive`, `account`, `tenant`). Il bloque la suppression des archives, des comptes et du client, les purges en cours et ce qui sera archivé ensuite. Chaque gel rendu porte `tenant`.
- Archive d'import : `POST …/accounts/{account}/archives` accepte `import_only`. Vrai, l'archive ne se synchronise jamais (ni planification, ni `POST …/sync`, qui rend 422) et `syncs` vaut `false` avec l'état `active`, ce qui la distingue d'une archive en pause. Absent : `false` pour la première archive du compte, `true` pour les suivantes. Le choix ne se change pas : `PUT` le refuse (422).
- Journal du plus récent au plus ancien : `GET …/journal?order=desc` ; `next` se repasse dans `from`, qui est alors le plus grand numéro voulu. Mêmes filtres et mêmes droits que la lecture ascendante. Chaque page relit au moins un mois du journal.
- Résultats de recherche : `hits[]` porte `to` comme les listes (20 au plus), pour montrer le destinataire d'un message envoyé.
- Export sans mémoire : `POST …/export` avec `"ticket": true` rend 201 `{"ticket","expires_in","size","messages","failures"}`, puis `GET …/export/{ticket}` envoie le ZIP (`attachment`). Le fichier porte la boîte, l'archive, le dossier et le jour (`Compta, Principale 2026-12-23.zip`), ou `Arcmail` et le jour pour une recherche ou un choix de messages. Le jeton sert une fois, 60 s, à la session qui l'a demandé et sur le même port ; `HEAD` est refusé, toute autre session reçoit 404. L'export est préparé par le `POST` (journal, droits, place, annulation : inchangés), écrit directement dans le ZIP sans arbre de fichiers, et garde sa place de transfert jusqu'au dernier octet ou à l'expiration ; les droits sont relus au `GET`. Sans `ticket`, le ZIP vient dans la réponse (ligne de commande).
- Export d'une sélection : `{"format", "messages": [id, …]}` au lieu de `archive` ou `search`, de 1 à 10 000 identifiants, sans `from` ni `to`. Les droits sont vérifiés message par message : un seul inconnu ou illisible et tout est refusé (404). Les doublons sont ignorés ; chaque archive a son dossier, comme pour une recherche.
- `POST /tenants/{t}/imap-test` (`{"server", "password"?, "account"?}`) : essaie sans rien enregistrer, port d'administration, gestion des comptes exigée. Sans mot de passe, celui de `account` ne sert que pour le même serveur et le même identifiant. Réseaux IMAP autorisés appliqués. Avec `accounts/{id}/test`, 10 essais par minute et 60 par heure et par client (429 `rate_limited`). Une synchronisation, un aperçu ou un nettoyage d'un compte qui n'a encore jamais marché avec ses réglages actuels compte aussi, s'il échoue.
- `GET /disk` (administrateur de l'instance) : `{"data":{"free_bytes","total_bytes","low"},"backup":…|null}`. Alerte `disk_low` sous un dixième du disque (20 Gio au plus, 2 Gio au moins), critique sous 1 Gio, sujet `data` ou `backup`.
- Nettoyage de la boîte (`docs/nettoyage.md`), administrateur du client, port d'administration : `GET …/accounts/{a}/cleanup` (réglage, blocages, dernier aperçu, dernier passage) ; `POST …/cleanup/preview` avec le réglage, 202, à suivre par le `GET` (`preview.state`) ; `PUT …/cleanup` `{"preview","address"}` applique le réglage de cet aperçu ; `DELETE` coupe ; `POST …/cleanup/runs` lance un passage, `GET` les liste. Alertes `cleanup_held` et `cleanup_failed`, sujet : le compte. `mailbox_cleanup` dans `/settings` coupe toute l'instance.
- Supprimer sans rôle : l'administrateur de l'instance supprime archives et comptes de tout client (`DELETE`, `deletion-check`, gels, rétention), sans pouvoir ouvrir ni la fiche ni un mail (404). Il trouve leurs noms et numéros dans `GET …/account-directory` (`archives`). `DELETE` d'une archive ou d'un compte exige `?confirm=` : son nom exact, sinon 422.
- Vieux mails de l'archive (`docs/vieux-mails.md`), administrateur du client ou de l'instance, port d'administration : `GET …/expiry` (réglage, suspension, blocages, dernier aperçu, dernier passage ; auditeur aussi) ; `POST …/expiry/preview` `{"years"}` compte sans rien supprimer ; `PUT …/expiry` `{"preview","name"}` applique la durée de cet aperçu, nom du client retapé ; `DELETE` coupe ; `GET …/expiry/runs` liste les passages. Alerte `expiry_held`. Option active, `POST …/import` rend 409 `expiry_active` sans `accept_expiry=true`, avant de recevoir le fichier ; les mails déjà supprimés pour leur âge y sont comptés dans `expired`, comme dans les synchronisations.
- Dernières copies : `deletion-check` (archive, compte, client) porte `only_copies`, le nombre de messages que le nettoyage a retirés du serveur mail et qui n'existent plus ailleurs. Le montrer, puis le redonner en `?only_copies=` avec le `DELETE` ; sans lui, 409 `only_copies` et le nombre dans `details`. `PUT …/retention` le demande dans son corps pour raccourcir la durée. Chaque emplacement d'un message porte `removed_from_server`.
- Alerte `credentials_refused` (par client, sujet : le compte) tant que les identifiants ne sont pas corrigés.
- `GET /tenants/{t}/jobs` : un import porte `progress` (`bytes`, `found`, `stored`, `deduplicated`, `already_present`, `failures`), lu pendant qu'il avance et gardé après une annulation (`error: "annulé"`). Les entrées illisibles d'un ZIP n'y sont pas comptées : elles sont dans la réponse de l'import.
- `GET /tenants/{t}/sync` : `[{"archive","sync":{"state","progress","last_run"},"failures"}]` pour chaque archive lisible.
- Une archive porte `syncs` : le serveur la synchronise de lui-même. Faux : en pause, ou compte sans serveur.

## Entretien et sauvegarde

`/tenants/{id}/maintenance` (état et demande), `/scrub-reports/{nom}`, `/journal/replace` (nom du client en confirmation), `/maintenance/settings`, `/backup`. Seul un client refusé se restaure par une route (voir plus bas) ; l'instance entière, sur la machine du serveur.

Le dossier de sauvegarde (et celui des sceaux) se règle par l'API, pour que tout se fasse dans l'interface : administrateur de l'instance seulement, chemin absolu d'un dossier existant, ni dans les données ni au-dessus. Reste vrai : qui détient cette session choisit où partent des bases dont objets et adresses sont en clair ; ne pas lui désigner un dossier publié.

Après une restauration complète, `GET /restored-access` (administrateur de l'instance) rend les utilisateurs et les jetons revenus avec elle, `null` sinon. Les jetons sont refusés (401, `suspended` dans leur liste) jusqu'à `POST /restored-access` `{"keep":[…]}`, qui révoque ceux qui n'y sont pas. Alerte `access_restored`.

## Heure du serveur et perte acceptée

Administrateur de l'instance seulement.

- Une suppression que seule l'heure du serveur empêche rend 409 `clock_unconfirmed` (`details` : `status` `ahead` ou `behind`, `gap_seconds`). Après un arrêt de plus de 7 jours, chaque client attend une confirmation.
- `GET /tenants/{id}/clock` puis `POST …/clock/accept` avec `{"shown": now}` ; `GET /clock` et `POST /clock/accept` font de même pour tous les clients, avec le résultat de chacun (`accepted`, `sound`, `failed`). `shown` à plus de 10 minutes : refusé.
- Après une restauration dont l'ancienne base ne disait plus tout, toute suppression rend 409 `rules_unconfirmed`. La fiche du client (`rules_unconfirmed`) et `GET /tenants/{id}/rules` disent pourquoi ; après avoir relu gels et rétention, `POST …/rules/confirm` avec `{"confirm": nom, "confirmation"}`.
- `GET /tenants/{id}/journal` rend `raw_ts`, l'heure du serveur quand elle s'écartait de `at` ; la perte et l'abandon d'un client rendent `clock_unconfirmed`.
- Pack perdu : `GET /tenants/{id}/packs/{pack}/loss` (422 s'il se relit), puis `POST …/loss/accept` avec sa `confirmation` (409 si la perte a changé) ; `GET /tenants/{id}/accepted-losses`. Rien n'est effacé.

## Client refusé

Administrateur de l'instance seulement ; `GET /tenants` lui montre `refused` avec la raison, sur le port d'administration seulement (`rules_unconfirmed` aussi).

- `POST /tenants/{id}/restore` (`{"snapshot"?}`) : depuis le dossier de sauvegarde des réglages, jamais un chemin reçu. Le rapport (`warnings`) dit les archives revenues, les gels et la rétention à refaire. La requête n'a pas de délai ; le dernier rapport se relit par `GET /tenants/{id}/restore` (administrateur de l'instance), même si l'appelant est parti ; `null` si le client n'a jamais été restauré.
- La raison du refus est gardée une minute, oubliée après une restauration ou un abandon.
- `GET /tenants/{id}/loss` puis `POST …/abandon` (`{"confirm": nom, "confirmation"}`) ; `GET /abandoned-tenants`.
- `GET /backup` nomme dans `missing` les clients absents de la dernière sauvegarde. `held` (`reason` : `emptied`, `restored` ou `taken`, `destination`) : rien n'est sauvegardé avant `POST /backup/resume` `{"destination"}`, le dossier montré ; alerte `backup_held`, erreur `backup_held` (409). `copies` compte les copies de packs relues, refaites et abîmées.

## Limites

- Un envoi est coupé (408 `upload_too_slow`) après 60 s de silence, ou sous 16 Kio/s en moyenne sur 60 s : 131 kbit/s, près de huit fois moins que la voie montante d'une ligne ADSL modeste (1 Mbit/s).
- Pas de TLS : mettre un relais devant, et le déclarer (réglage `trusted_proxies`, tous s'ils sont plusieurs). Sinon tous les appelants partagent le compteur d'essais du relais, et vingt mots de passe faux bloquent toutes les connexions ; le log le signale. IPv6 : compté par /64.
- L'administrateur d'un client choisit le serveur IMAP, réseau interne compris : `accounts/{id}/test` lui dit si une adresse répond.
- Filtres de recherche : 200 valeurs au plus chacun.
- Index en retard ou en reconstruction : la recherche rend `complete: false` et `warning` ; un export par recherche est refusé (`index_incomplete`).
- Un message ou une pièce est chargé en mémoire avant l'envoi (le ZIP des pièces part du disque) ; un export demande sur le disque la taille de son ZIP (deux fois pour un mbox d'une recherche ou d'une sélection, dont chaque dossier passe par un fichier d'attente).
- Import par l'API : un fichier par requête, `.eml`, mbox ou ZIP (un Maildir passe dans un ZIP). Un ZIP occupe le disque deux fois le temps de l'extraction.
