# Extension Thunderbird

Chercher dans son archive depuis Thunderbird : les résultats sont de **vrais messages** dans la liste de Thunderbird (dossier « Dossiers locaux / Arcmail / Résultats de recherche »). Lire, trier, filtrer, répondre, transférer, imprimer et glisser vers un dossier de la boîte sont ceux de Thunderbird. Windows, macOS, Linux.

Versions : Thunderbird **153 ESR** et plus. Essayée pour de vrai sous Linux avec 153.9.0 ESR et 162.0.

## Ce qu'elle fait

- Bouton « Arcmail » de la barre d'outils (ou Ctrl+Maj+Y). La première fois, un onglet demande l'adresse ; ensuite, une petite fenêtre. Recherche rapide (mots puis Entrée), recherche avancée (de, à, dates, pièce jointe, archive, dossier). 50 résultats, puis « Afficher plus ». Une nouvelle recherche arrête la précédente.
- Un compte qui voit plusieurs clients choisit d'abord lequel ; le choix est retenu et son nom accompagne l'état.
- Un message n'entre dans la liste qu'entier : il est téléchargé, vérifié, puis importé.
- « Remettre dans un dossier » (menu contextuel des résultats, sélection comprise) : l'original est repris au serveur et remis marqué lu, à sa date. Dans un dossier local, à l'octet près ; dans une boîte IMAP, avec une ligne `X-Mozilla-Keys` en tête, le reste intact. Un message déjà dans le dossier n'est pas remis deux fois.
- Rien ne modifie l'archive. Chaque message montré est une lecture, inscrite au journal d'accès d'Arcmail.

## Construire

`dev/thunderbird` (sur la machine de build) : essais unitaires, contrôle par `@thunderbirdops/webext-linter`, `thunderbird/dist/Arcmail-Thunderbird-<version>.xpi`. `dev/thunderbird e2e 162.0 153.9.0esr` : essais dans de vrais Thunderbird (parcours complet puis déploiement par stratégie), contre `dev/demo --name thunderbird --port 21476`. La version est dans `thunderbird/src/manifest.json`.

## Installer, déployer, mettre à jour, désinstaller

- **Depuis le fichier** : Thunderbird accepte un paquet non signé. Menu ≡ > « Modules complémentaires et thèmes », roue dentée > « Installer un module depuis un fichier », choisir le `.xpi`, « Ajouter ».
- **Par stratégie** (`policies.json` dans le dossier `distribution` de Thunderbird, ou stratégie de groupe) :

```json
{ "policies": {
  "ExtensionSettings": { "arcmail@selfhostr.io": {
    "installation_mode": "force_installed",
    "install_url": "file:///chemin/Arcmail-Thunderbird-0.1.3.xpi" } },
  "3rdparty": { "Extensions": { "arcmail@selfhostr.io": { "ServerUrl": "https://archives.example.ch" } } }
} }
```

L'adresse imposée (le port de consultation) l'emporte sur le réglage ; mal écrite, elle est signalée. Sans `http://` ni `https://`, c'est `https://` : le clair s'écrit en toutes lettres, et l'extension le signale. La permission d'accès reste demandée à la personne, d'un clic, au premier usage : Thunderbird n'a pas de stratégie pour l'accorder.

- **Mettre à jour** : installer le `.xpi` de version supérieure par-dessus (ou changer `install_url`). Pas de mise à jour automatique.
- **Désinstaller** : « Modules complémentaires », « … » > Supprimer. « Vider les résultats » d'abord : sinon le dossier « Arcmail » garde les derniers résultats.

## Permissions

| Permission | Pourquoi |
|---|---|
| accès à l'adresse du serveur, et à elle seule | chercher et télécharger |
| `webRequest`, `webRequestBlocking` | le serveur refuse une recherche dont l'en-tête `Origin` n'est pas le sien ; l'extension le pose sur ses propres requêtes vers lui |
| `accountsRead`, `accountsFolders` | lister les dossiers, créer « Arcmail » |
| `messagesRead`, `messagesImport` | importer et retrouver les résultats |
| `messagesMove` | copier un message remis vers la boîte IMAP |
| `messagesDelete` | retirer ses propres résultats de son dossier |
| `messagesTags`, `messagesTagsList`, `messagesUpdate` | les marquer, et retirer la marque d'une copie mise ailleurs |
| `menus` | « Remettre dans un dossier » |
| `storage` | adresse, liste de ce qui a été importé |

Pas d'« experiment ».

## Décisions

- **Remise en IMAP par un dossier de passage** : un import direct daterait la réception du jour de la remise, et un téléphone ou un webmail classerait un vieux mail en tête. L'original est donc importé dans « Arcmail / Remise en cours », copié par Thunderbird (date gardée), puis la copie de passage est effacée une fois l'arrivée constatée, et seulement si elle est à nous (étiquette et registre). Après un échec elle reste : la tentative suivante la reprend, sans doublon.
- **Réglage dans un onglet** : Thunderbird n'affiche sa question de permission que dans sa fenêtre principale ; demandée depuis une petite fenêtre, elle n'apparaît jamais (vu avec 162).
- **Session** : la page de connexion du serveur, dans une petite fenêtre ; la double authentification marche d'office. L'extension ne voit ni mot de passe, ni cookie, ni jeton. Le cookie est de séance : après un redémarrage de Thunderbird, on se reconnecte.
- **Ce qui est effacé** : seulement un message de notre dossier qui porte l'étiquette « Arcmail » **et** figure dans la liste des imports. Le courrier glissé là par la personne reste ; un résultat copié ou déplacé ailleurs perd l'étiquette. Le ménage se fait à chaque recherche, par « Vider les résultats » et au démarrage de Thunderbird. Fermer la petite fenêtre ne retire rien.
- **Publier sur addons.thunderbird.net** (rien n'est publié) : un compte, l'envoi du `.xpi`, une description, des captures et une revue manuelle ; justifier `webRequest` et `messagesDelete`. Le code n'est ni assemblé ni minifié : pas de sources à joindre.

## Limites

- Les résultats sont **enregistrés sur le disque** du poste (Dossiers locaux) jusqu'au ménage suivant ; la place est rendue au compactage.
- Dossiers locaux : Thunderbird ajoute ses lignes `X-Mozilla-…` en tête de la copie locale. La remise par le menu repart de l'original du serveur.
- Glisser vers une boîte IMAP est une copie faite par Thunderbird : il ajoute une ligne `X-Mozilla-Keys` en tête, le reste est l'original. La remise par le menu fait de même ; l’original à l’octet près reste dans l’archive.
- La date de réception d'un message remis en IMAP est celle de son en-tête `Date`, pas l'heure exacte de sa première réception.
- « Déjà dans ce dossier » se juge sur ce que Thunderbird connaît du dossier : même date, objet, expéditeur et `Message-ID`. Après une coupure en pleine remise, ouvrez le dossier avant de recommencer.
- Après une remise en échec, sa copie de passage reste dans « Arcmail / Remise en cours » jusqu'à la réussite suivante.
- Deux messages de même `Message-ID` : un seul est montré (Thunderbird refuse le second) ; la fenêtre le dit.
- Pas de filtre sur l'objet seul : le serveur n'en a pas.
- Un message contenant un octet nul ne peut pas être envoyé en IMAP (le protocole l'interdit) : la remise le dit au bout de trois minutes.
- Pas encore de parcours de l'arborescence de l'archive (étape 2) ; on peut chercher dans un dossier avec des mots.
- Sur un serveur en `http`, mot de passe et mails passent en clair sur le réseau local.

## À essayer devant son Thunderbird

Il faut un identifiant Arcmail et l'adresse du serveur. Notez chaque écart.

1. Installez le fichier. Un bouton « Arcmail » (une arche) apparaît en haut.
2. Cliquez-le, tapez l'adresse, « Se connecter », « Autoriser », puis connectez-vous.
3. Tapez un mot, Entrée. La liste de Thunderbird montre les résultats.
4. Ouvrez-en un avec une image et une pièce jointe. Vérifiez la date, l'expéditeur, les accents.
5. « Répondre » puis « Transférer » (sans envoyer).
6. Clic droit > « Remettre dans un dossier ». Le mail arrive dans le dossier, lu, à sa date.
7. Glissez un résultat vers un dossier de votre boîte, puis regardez-le depuis un autre appareil.
8. Glissez un de vos propres mails dans « Résultats de recherche », refaites une recherche : il doit rester.
9. « Afficher plus », puis « Vider les résultats ».
10. Coupez le réseau et cherchez : un message court, et « Réessayer » marche au retour.
11. Fermez et rouvrez Thunderbird : les résultats ont disparu ; une nouvelle connexion est demandée.
