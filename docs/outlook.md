# Complément Outlook

Chercher, lire et remettre des mails archivés sans quitter Outlook. Pour **Outlook classique pour Windows** (32 ou 64 bits, Microsoft 365, 2024, 2021, 2019, 2016), sur Windows 64 bits. Le nouvel Outlook n'accepte plus les compléments COM, et un complément web ne marche pas sur un compte IMAP sans Microsoft 365 : ni l'un ni Outlook sur le Web ne sont pris en charge.

## Ce qu'il fait

Onglet « Arcmail » du ruban. On tape des mots dans « Rechercher », puis Entrée : Outlook va sur le dossier « Arcmail > Résultats de recherche » et les messages trouvés y arrivent, les 50 plus récents, comme de vrais messages. Lecture, tri, double-clic, Répondre, Transférer, Imprimer et glisser vers un dossier de la boîte sont ceux d'Outlook. À côté du champ : « 12 sur 340 », « en cours », « manquant(s) », « partiel ». « Remettre dans un dossier » copie la sélection sans glisser. « Parcourir » ouvre encore l'interface du serveur dans une fenêtre, en attendant les dossiers de l'archive dans Outlook. Rien ne modifie l'archive ; chaque message repris est une lecture, inscrite au journal d'accès.

Un compte qui voit plusieurs clients a une liste « Client » à côté du champ, une fois connecté : le choix est retenu par utilisateur Windows, son nom précède l'état, et en changer relance la recherche.

« Recherche avancée » (mots, de, à, dates, pièce jointe, dossier de l'archive) et « Afficher plus » (les 50 suivants) complètent le champ. Pas encore là : parcourir dans Outlook.

## Le fichier de résultats

Les résultats sont rangés dans un fichier de données Outlook, `%LOCALAPPDATA%\Arcmail\Outlook\Arcmail.pst` : **des copies lisibles des mails sur le PC**, non chiffrées, que la recherche de Windows peut indexer. Il n'est ni le magasin par défaut ni la cible d'une règle.

- Une nouvelle recherche et la fermeture d'Outlook retirent les résultats ; s'il ne reste rien d'autre, le magasin est détaché et le fichier effacé. « Réglages » > « Garder les résultats à la fermeture » les conserve.
- N'est effacé que ce que le complément a mis dans ce magasin et qui n'a pas changé (marque, registre `resultats.registre`, date de modification). Un mail que vous y glissez, ou un résultat modifié (catégorie, suivi, réponse), reste. Rien n'est jamais supprimé dans votre boîte.
- Effacé n'est pas écrasé : des traces peuvent rester sur le disque.
- Si une stratégie interdit les fichiers PST, le complément le dit et affiche les résultats dans une fenêtre Windows (ouvrir, remettre).

## Construire

`dev/outlook` (depuis Linux, sur la machine de build) : essais, compilation, `outlook/dist/Arcmail-Outlook-<version>.msi`, et affichage des tables du paquet. La version est dans `outlook/Directory.Build.props`.

## Installer, déployer, désinstaller

- Il faut .NET Framework 4.8 (présent depuis Windows 10 1903) et **Microsoft Edge WebView2 Runtime** (présent sur Windows 11 et avec Microsoft 365 ; sinon le complément le dit : installer l'« Evergreen Standalone Installer » de microsoft.com/edge/webview2).
- Un poste : ouvrir le MSI, « Installer » (droits d'administrateur), rouvrir Outlook. L'installation dit si .NET 4.8 manque ou si Outlook est ouvert (il n'est jamais fermé à votre place ; pour une mise à jour ou une désinstallation, fermez-le). Sur un Windows 32 bits, c'est Windows lui-même qui refuse le paquet (« pas pris en charge par ce type de processeur »).
- En silence : `msiexec /i Arcmail-Outlook-0.2.4.msi /qn` (aucune fenêtre ; si Outlook tourne pendant une mise à jour, code 3010 : redémarrer).
- Stratégie de groupe : copier le MSI sur un partage lisible par les ordinateurs ; « Configuration ordinateur > Stratégies > Paramètres du logiciel > Installation de logiciel », nouveau paquet « Attribué », chemin réseau. Il s'installe au démarrage suivant.
- Adresse du serveur : par défaut demandée au premier usage. Pour l'imposer, valeur chaîne `ServerUrl` (ex. `https://archives.example.ch`, le port de consultation ; sans `http://` ni `https://`, c'est `https://`, le clair s'écrit en toutes lettres et le complément le signale) sous `HKLM\Software\Policies\Arcmail\Outlook` (ou `HKCU\…`), par « Préférences > Paramètres Windows > Registre ». Elle l'emporte sur le réglage de l'utilisateur ; mal écrite, elle est signalée et rien d'autre ne la remplace.
- Empêcher Outlook de désactiver le complément : stratégie Office « Liste des compléments gérés » (modèles d'administration), `Arcmail.Outlook` = `1`.
- Désinstaller : « Applications installées » (le MSI rouvert dit seulement qu'il est déjà installé), ou `msiexec /x Arcmail-Outlook-0.2.4.msi /qn`, ou retirer le paquet de la stratégie. Restent, par utilisateur : `%LOCALAPPDATA%\Arcmail\Outlook` (session WebView2, journal) et `HKCU\Software\Arcmail\Outlook`.
- Mise à jour : installer le MSI de version supérieure, l'ancien est remplacé. L'interface, elle, vient du serveur.

## Si ça ne marche pas

Journal complet de l'installation, dans une invite de commandes « en tant qu'administrateur » :

```
msiexec /i "C:\chemin\Arcmail-Outlook-0.2.4.msi" /l*v "%TEMP%\arcmail-msi.log"
```

(`/x` à la place de `/i` pour la désinstallation.) Dans `arcmail-msi.log`, chercher `Return value 3` : la raison est dans les lignes juste au-dessus. Sans cette commande, un journal `MSI*.LOG` est tout de même écrit dans `%TEMP%`.

| Symptôme | Où regarder |
|---|---|
| Une fenêtre s'ouvre et se referme sans rien dire | paquet 0.1.0 (sans fenêtres) : prendre le dernier ; vérifier « Applications installées » |
| Installé, mais pas d'onglet Arcmail | Outlook classique (pas « nouvel Outlook ») ; Fichier > Options > Compléments, liste « désactivés » ; « Gérer : Compléments COM » |
| Aucun résultat, message à côté du champ, ou fenêtre vide | `%LOCALAPPDATA%\Arcmail\Outlook\arcmail.log` |
| Outlook plante | Observateur d'événements > Journaux Windows > Application, sources « .NET Runtime » et « Application Error » |

## Signature

Le MSI et les DLL (dont la petite bibliothèque qui regarde pendant l'installation si Outlook tourne, `installer/outlookcheck.c`) ne sont pas signés. Ouvert à la main, Windows affiche « Éditeur inconnu » (et SmartScreen peut avertir pour un fichier téléchargé). Par stratégie de groupe, rien n'est affiché. Outlook charge un complément non signé avec ses réglages d'origine, mais pas si l'organisation exige des compléments signés (Centre de gestion de la confidentialité), ni sous AppLocker ou WDAC réglés sur l'éditeur. Un certificat de signature de code lève ces limites (`osslsigncode` sait signer sous Linux ; pas en place).

## Comment c'est fait

- `outlook/src/Core` : tout ce qui se vérifie sous Linux (messages, adresse, déroulé d'une action, fichiers, dates) ; `outlook/src/AddIn` : COM, fenêtre, Outlook. Aucune bibliothèque d'Office ni VSTO.
- **Session** : la connexion se fait dans la page du serveur, dans une petite fenêtre (mot de passe, double authentification). Le complément lit alors le cookie de session, vérifie `auth/me`, et s'en sert pour `search` et `…/raw` depuis C#. Le cookie n'est écrit nulle part ailleurs. Session finie : la fenêtre revient et la recherche reprend.
- **Résultats** : téléchargés hors du fil d'Outlook (trois à la fois, les petits d'abord), rangés un par un entre deux gestes. Un message n'apparaît que converti et enregistré en entier.
- **Mode « dans Outlook »** : la page s'annonce sur `window.chrome.webview` et n'ajoute rien avant la réponse de l'hôte. Ce n'est pas un droit : le serveur ne sait pas d'où vient la page. L'hôte n'écoute que l'origine configurée et le document principal, vérifie chaque message, ne donne aucun objet à la page. Le corps d'un mail reste dans son cadre sans script (essai : `web/e2e/outlook.spec.ts`).
- **EML vers Outlook** (`OpenSharedItem` ne lit pas l'EML) : `IConverterSession::MIMEToMAPI`, puis, avant tout enregistrement, `PR_MESSAGE_FLAGS` = lu (donc pas un brouillon) et les dates de `Received` et `Date`. Remettre : `IMAPIFolder::CreateMessage` dans le dossier choisi. Ouvrir : un message bâti en mémoire, enregistré en `.msg` passager, ouvert par `OpenSharedItem` ; rien n'entre dans la boîte.

| Page vers hôte | Hôte vers page |
|---|---|
| `ready` ; `action` (open, reply, forward, restore ; client ; identifiants) | `hello` ; `navigate` (browse, search, advanced) |
| `chunk` (demande, rang, base64, dernier) ; `fail` | `fetch`, `next`, `cancel` ; `result` |

## Limites

- Confirmé dans un vrai Outlook classique avec la 0.1.0 : installation, chargement, ruban, WebView2, « Ouvrir dans Outlook » et « Remettre dans un dossier ». **Jamais essayé** dans un vrai Outlook : le fichier de résultats et tout ce qui en dépend (0.2.0), les dates, les accents, l'état lu, répondre et transférer.
- La recherche porte sur un client à la fois ; pas de filtre sur l'objet seul (le serveur n'en a pas).
- Compte IMAP : un message remis est envoyé au serveur par Outlook, qui le récrit à partir de MAPI ; les en-têtes de la copie sur le serveur peuvent différer de l'original (qui reste dans l'archive).
- Une signature S/MIME ou PGP peut ne plus se vérifier après conversion.
- Messages de 256 Mio au plus ; la conversion d'un très gros message retient Outlook le temps qu'elle dure.
- Sur un serveur en `http`, mot de passe et mails passent en clair sur le réseau local.
- Journal : `%LOCALAPPDATA%\Arcmail\Outlook\arcmail.log` (étapes, type, code et pile des erreurs, jamais leur texte ni celui d'un mail).
- Pas de paquet pour Windows 32 bits.

## Licences embarquées

SDK Microsoft WebView2 1.0.4402.50 : licence de type BSD à 3 clauses, textes installés avec le complément (`WebView2-LICENSE.txt`, `WebView2-NOTICE.txt`). Pour construire seulement : assemblages de référence .NET Framework (MIT), xunit (Apache 2.0), msitools (LGPL), mingw-w64 (le code lié dans `outlookcheck.dll` relève des exceptions de sa bibliothèque d'exécution).

## Essais devant un Windows avec Outlook classique

Déjà confirmé avec la 0.1.0 : installation, chargement, ruban, fenêtre de connexion (WebView2), « Ouvrir dans Outlook », « Remettre dans un dossier ». **Rien de ce qui suit n'a encore été essayé dans un vrai Outlook.** Notez chaque écart ; en cas d'erreur, joignez `%LOCALAPPDATA%\Arcmail\Outlook\arcmail.log`.

1. Installer : Outlook fermé, ouvrez le MSI, « Installer » ; puis Outlook : l'onglet « Arcmail » et l'arche sur « Parcourir ».
2. Chercher : un mot, Entrée ; connexion (avec le second code s'il est demandé), puis le dossier « Arcmail > Résultats de recherche » se remplit, Outlook restant utilisable. « N sur M » à côté du champ ; « Afficher plus » ajoute les suivants sans doublon.
3. Plusieurs clients : la liste « Client » apparaît ; en changer relance la recherche, le nom précède l'état ; le choix tient après un redémarrage.
4. Recherche avancée : chaque champ seul, puis un dossier de l'archive ; la fenêtre est lisible à 100 % et 150 % d'affichage.
5. Sur un résultat : accents, date, expéditeur, image et pièce jointe, état lu ; double-clic ; « Répondre » et « Transférer » sans envoyer ; imprimer.
6. Vers la boîte : glissez un résultat dans un dossier, et « Remettre dans un dossier » pour un autre. Glissez un mail à vous dans les résultats, cherchez autre chose : le vôtre reste, les anciens partent ; rien ne disparaît de la boîte.
7. Fermez Outlook (plus d'`OUTLOOK.EXE`), rouvrez : plus de résultats, votre mail du point 6 toujours là. Réseau coupé : « Serveur injoignable. », sans plantage.
8. Désinstallez par Paramètres > Applications : fichiers partis (`C:\Program Files\Arcmail Outlook`), onglet disparu. En mise à jour depuis une version précédente : une seule entrée reste.
