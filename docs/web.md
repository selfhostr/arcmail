# Interfaces web

Deux interfaces, deux ports, un seul processus et une seule image.

| Port | Réglage | Interface | API servie |
|---|---|---|---|
| 8484 | `ARCMAIL_PORT` | consultation des archives (`web/apps/mail`) | lecture, recherche, téléchargement, export, session |
| 8485 | `ARCMAIL_ADMIN_PORT` | administration à distance (`web/apps/admin`) | toute l'API |

Le port de consultation refuse (404) toute route d'administration : on peut l'ouvrir aux utilisateurs et garder l'autre derrière un pare-feu ou un VPN. La ligne de commande parle au port d'administration.

## Principes

L'interface vient de celle de Plimail (MIT, mêmes auteurs) : mêmes composants, sans ce qu'une archive n'a pas. Thème sombre par défaut, thème clair aussi ; ordinateur d'abord, pleine largeur ; le moins de texte possible, un « i » avec info-bulle quand il faut expliquer ; boutons en icônes avec info-bulle ; états en pastilles colorées, texte au survol.

## Ce qui n'existe pas dans une archive

Rien ne modifie un mail : pas d'écriture, réponse, brouillon, envoi, corbeille, indésirables, déplacement, étiquettes, marquage lu, suivi, report, réactions, règles, calendrier, contacts, discussion, assistant, PGP. Pas de compteur de non-lus : le nombre de messages du dossier à la place, discret. Les drapeaux d'origine (lu, suivi) sont une information, jamais un bouton.

À la place : télécharger le `.eml`, télécharger une ou toutes les pièces, imprimer, voir l'original et les en-têtes, exporter une sélection, un dossier ou une archive (EML ou MBOX), et dire jusqu'à quand un message est conservé.

## Dossiers

```
web/
  packages/tokens   couleurs, tailles, rayons (copie de Plimail)
  packages/ui       toutes les briques communes : boutons, icônes, cadre (colonne de gauche, barre du bas,
                    menu du profil), fenêtres, menus, info-bulles, notifications, états vides, erreurs, chargement
  packages/api      types tirés de docs/openapi.json, appels, session, faux serveur (msw) et données d'essai
  apps/mail         consultation
  apps/admin        administration
```

Une brique utile aux deux applications va dans `packages/ui`. Aucune application n'importe l'autre. Textes en français, regroupés dans un `strings.ts` par dossier d'écran, sans moteur de traduction pour l'instant.

## Session

Cookie `HttpOnly`, `SameSite=Strict`, `Secure` derrière TLS : `arcmail_web` sur un port, `arcmail_admin` sur l'autre (les cookies ne distinguent pas les ports). Une session ouverte sur le port de consultation ne vaut rien sur le port d'administration, même recopiée. Toute requête par cookie qui n'est pas un GET porte l'en-tête `X-Arcmail-Client: web` et une origine égale à l'hôte. Le JavaScript ne voit jamais le jeton. Les jetons `Authorization: Bearer` marchent comme avant, sur les deux ports, dans la limite des routes du port.

## Corps d'un mail

`GET /tenants/{t}/messages/{m}/render?theme=dark|light&remote_images=0|1` rend une page complète, déjà nettoyée par le serveur, avec sa propre CSP (aucun script, aucun formulaire, aucune origine extérieure). Elle s'affiche dans un cadre `sandbox` sans `allow-scripts`, comme `BodyFrame` de Plimail. Images distantes bloquées, avec un bouton pour cette vue seulement. Images jointes (`cid:`) servies par Arcmail.

## Firefox

Firefox résout le nom d'un lien survolé ou qui prend le focus, `x-dns-prefetch-control` ou non. Le corps y perd donc ses `href` dès qu'il est posé (`BodyFrame.tsx`) : l'adresse passe dans `data-arcmail-href`, le lien garde son rôle, sa place au clavier, son info-bulle et répond à Entrée. Elle revient le temps d'un clic droit, pour « Copier le lien ». Une règle du mail écrite pour `a:link` ne s'applique plus.

## PDF

Le lecteur de Chromium exécute les scripts d'un PDF à l'affichage, et ne marche pas dans un cadre `sandbox`. `pdfScripts.ts` cherche un script, flux d'objets compris ; s'il en trouve un, ou si un de ces flux ne se lit pas, l'aperçu attend un accord. Les scripts d'un PDF n'ont obtenu aucune requête réseau dans les essais.

## Safari (WebKit)

Sans `allow-scripts`, WebKit n'appelle aucun écouteur posé par la page dans le cadre du corps (WebKit 218086), et les scripts restent interdits. La page pose donc un bouton transparent sur chaque lien (`LinkSpots.tsx`) : avertissement, adresse au survol et clavier y marchent. Deux limites : une fois le curseur dans le texte du mail, les raccourcis d'Arcmail ne répondent plus avant un clic ailleurs, et les liens d'une image à zones (`area`) sont inertes. La fin d'une impression n'est pas dite : la feuille reste cachée jusqu'à la suivante. Un PDF s'ouvre dans un onglet, pas dans la fenêtre d'aperçu : le blob hérite du `frame-ancestors 'none'` de la page ; `'self'` (`crates/api/src/site.rs`) le rendrait au cadre, à essayer sur un Mac.

## Écrans

**Consultation** : connexion (même écran que Plimail : un panneau de papier plié avec le nom et une phrase, au-dessus du formulaire en fenêtre étroite ; clair ou sombre selon l’ordinateur ; l’étape du code a la même forme) ; colonne de gauche (bouton Rechercher, clients si plusieurs, comptes, archives si plusieurs, dossiers) ; liste, une ligne par mail ; lecture du seul message ouvert et de ses pièces jointes ; recherche avec filtres ; profil (thème, mot de passe, déconnexion).

Pas de conversations (les champs `thread_*` de l'API sont ignorés : le serveur liste déjà une ligne par mail), pas de couleur par compte, pas de vue « tous les messages ». `/t/<client>` (ouverture, ancien lien, « parcourir » d'Outlook) renvoie à la boîte de réception du premier compte visible, sinon à son premier dossier non vide ; dans ce compte, l'archive qui se synchronise passe avant les imports ; un compte où rien n'est à montrer laisse la place au suivant (`shell/arrival.ts`). La recherche porte sur tous les comptes visibles ; le compte ou le dossier se choisit dans les filtres.

**Administration** : première installation, puis trois pages et une barre en haut (Clients, Serveur, Réglages, « N à traiter », profil). Un administrateur de client et un auditeur n'ont que Clients.

- **Clients** (`/clients/<client>`) : la liste à gauche ; le client ouvert avec ses boîtes et ses utilisateurs ensemble. Choisir un utilisateur remplace « Qui peut la lire » par ses accès, case par case : chaque choix part aussitôt, les envois d'un utilisateur se suivent, un échec remet la case. `?archive=` ouvre le détail d'une copie, `?view=checks|journal` le journal et l'intégrité.
- **Serveur** : à traiter (chaque ligne a son geste, et la barre en compte le même nombre), copies en cours, sauvegardes, place, intégrité. L'API ne liste pas les sauvegardes passées : dernière réussie, en cours ou en échec, prochaine.
- **Réglages** : chaque champ s'enregistre au changement ; le rare sous « Avancé ». « Chaque nuit à » est à l'heure du serveur, les dates de la page Serveur à celle du navigateur.

Arcmail ne supprime aucun mail de lui-même tant que « Vieux mails de l'archive » est coupé (par défaut). Il n'y a pas d'écran de conservation : quand une conservation ou un gel retient une suppression, la fenêtre le dit et propose de le lever, comme un geste à part. Régler une durée ou poser un gel se fait en ligne de commande (`arcmail retention`, `arcmail holds`).

La suppression à la main (archive, boîte, client) redemande le nom. L'administrateur de l'instance supprime aussi les archives et les boîtes d'un client où il n'a pas de rôle, sans rien pouvoir y ouvrir. « Vieux mails de l'archive » est dans le « … » du client (`?expiry=1` depuis l'alerte) ; actif, il se voit en bas de la page du client. Voir [vieux-mails.md](vieux-mails.md).

Nettoyage du serveur mail : « … » d'une boîte relevée par IMAP (administrateur du client) ; une boîte où il est actif le dit sous son adresse ; ses alertes ouvrent la fenêtre (`?cleanup=`) ; l'interrupteur d'instance est dans Réglages › Copie des mails.

### Où est passée chaque fonction de l'ancienne administration

| Avant | Maintenant |
|---|---|
| Vue d'ensemble : verdict, à traiter, réessayer, corriger un mot de passe, alertes | Serveur › À traiter ; « N à traiter » dans la barre |
| Vue d'ensemble : copies en cours | Serveur › Copies en cours |
| Vue d'ensemble : place libre, messages, place utilisée, files d'attente | Serveur › Place |
| Vue d'ensemble et Sauvegardes : dernière, prochaine, état, clients absents, lancer | Serveur › Sauvegardes |
| Sauvegardes : clé de secours, restauration | Serveur › Sauvegardes › « Restaurer » ou « … » |
| Sauvegardes : destination, durée de garde | Réglages › Sauvegarde |
| Clients : créer, renommer, supprimer | « + » de la liste ; « … » du client |
| Clients : remettre, abandonner, rapport, confirmer les règles, abandonnés | client refusé ouvert ; « … » du client ; en-tête ; bas de la liste |
| Comptes : ajouter, modifier, essayer, supprimer | « Ajouter une boîte » ; « … » de la boîte |
| Archives : ajouter, nom et dossiers, pause, copier, arrêter, importer, exporter, supprimer | « … » de la boîte ou de l'archive dépliée ; « Importer » du client |
| Archive : progression, échecs, écarts de taille, passages, imports | détail de la copie |
| Utilisateurs d'un client : créer, ajouter, rôle, accès, mot de passe, désactiver, retirer, supprimer, admin d'instance | colonne Utilisateurs ; cases des boîtes |
| Utilisateurs de l'instance | Réglages › Connexion › Gérer |
| Jetons | bas de la page client, « Accès pour d'autres logiciels » |
| Conservation : journal, vérifications, sceaux, rapports, fichiers abîmés, pertes acceptées | « … » du client › Journal et intégrité ; Serveur › Intégrité |
| Conservation : lever la conservation ou un gel | fenêtre de suppression, quand ils la retiennent |
| Conservation : durée, clôture, poser un gel | retiré (ligne de commande) |
| Vieux mails de l'archive | « … » du client |
| Réglages : archivage, réseau, horodatage, copie des sceaux, heures d'entretien, période de relecture, recompression (oui ou non) | Réglages, le rare sous « Avancé » |
| Réglages : entretien automatique, mails vérifiés par passage, charge, compaction (seuils et regroupement), niveau, blocs et longue distance | retirés de l'écran (API et ligne de commande) ; un enregistrement depuis l'écran les laisse tels quels |
| Réglages : lancer une tâche d'entretien | Journal et intégrité › Entretien |
| Réglages : confirmer l'heure | Serveur › À traiter, seulement quand elle est à confirmer |

## Commandes

Rien ne tourne sur la machine de développement. `pnpm install`, `pnpm typecheck`, `pnpm test`, `pnpm build`, `fmt`. Captures : image Playwright, dossier `web/shots/` (ignoré par git) rapatrié tout seul, à regarder avec l'outil de lecture d'images.
