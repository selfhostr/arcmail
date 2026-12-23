# Passer de MailStore Server à Arcmail

Chemin : MailStore écrit un fichier EML par mail sur disque, `arcmail migrate mailstore` les reprend et vérifie, utilisateur par utilisateur. MailStore et les fichiers exportés sont seulement lus.

## Avant de commencer

- Ne rien effacer dans MailStore, ne pas l'éteindre.
- Un disque pour l'export (au moins la taille de la plus grosse archive d'utilisateur) et la place des données chez Arcmail.
- La suppression des vieux mails de l'archive coupée (`arcmail expiry status`) : sinon la migration refuse de partir.
- Un jeton d'**administrateur du client** pour les longues migrations : `arcmail tokens create migration --role admin`, puis `ARCMAIL_TOKEN=…`. Une session de `login` peut expirer en route.

## 1. Dans MailStore (MailStore Client, en administrateur)

Les libellés ci-dessous sont ceux de la documentation anglaise.

1. Administrative Tools > Compliance > Compliance General : débloquer **Archive Access** (mot de passe redemandé). Sans cela, les archives des autres ne sont pas exportables. Le rebloquer à la fin.
2. Administrative Tools > Users and Archives > Archives : sélectionner tout, copier, coller dans un fichier `nombres.tsv`. C'est ce que MailStore annonce par utilisateur.
3. Export Email > Directory (File System) (« Répertoire (système de fichiers) ») : choisir l'archive d'**un** utilisateur, format **EML** (le MSG n'est pas lu), un dossier cible, « Retain folder structure » coché, « Update existing export » coché.
4. Lancer l'export. Pour un très gros utilisateur, il peut être relancé : seuls les fichiers absents sont écrits.

On obtient `dossier choisi/utilisateur/boîte/dossiers…`. Un utilisateur peut avoir plusieurs boîtes, d'adresses différentes.

## 2. Essai à blanc

```sh
arcmail migrate mailstore /export --users --dry-run --map noms.csv
```

`--users` : le dossier contient un dossier par utilisateur (celui que MailStore vient de remplir). `--user NOM` : le dossier **est** celui d'un utilisateur, ses boîtes au premier niveau. L'essai montre ce qui a été compris : utilisateurs, boîtes, dossiers, nombres, tailles, ce qui ne sera pas importé. Le lire avant de continuer.

`noms.csv`, facultatif, une ligne `nom MailStore;adresse`. Sans lui le compte porte le nom MailStore, sans adresse : rien n'est deviné. Deux noms sur la même adresse sont refusés.

## 3. Importer et vérifier

```sh
arcmail migrate mailstore /export --users --state /srv/suivi --map noms.csv \
    --expected nombres.tsv --report bilan.csv
```

Par utilisateur : un compte sans serveur et une archive « Import seulement » nommée `MailStore`, chaque boîte étant un premier niveau de dossier (une archive par boîte aurait obligé à deviner ce qui est une boîte, pour le même résultat à la lecture). Chaque fichier envoyé est ensuite **relu depuis l'archive** et son empreinte comparée.

- `--state` : le suivi (chemins, empreintes, bilans ; aucun contenu). Le garder d'un passage à l'autre, hors de l'export.
- Coupure, erreur, export complété : relancer la même commande. Rien n'est doublé, ce qui est vérifié n'est pas relu.
- `--quick` : compare les empreintes notées à l'archivage sans relire (plus rapide, preuve plus faible).
- `--reverify` : relit les fichiers et l'archive, même déjà vérifiés.
- Compte déjà présent avec ce nom ou cette adresse : refusé pour cet utilisateur, sauf `--into-existing`.
- Sans serveur en marche : `--data-dir DOSSIER --login …` (serveur arrêté).

## 4. Lire le tableau

`arcmail migrate status --state /srv/suivi --expected nombres.tsv` le remontre à tout moment.

| État | Sens |
|---|---|
| vérifié | chaque fichier retrouvé à l'octet près, nombre égal à celui annoncé |
| ÉCHEC | des fichiers ne sont pas dans l'archive : chemin et raison listés |
| ÉCART | le nombre trouvé diffère de celui de MailStore |
| INCOMPLET | passage interrompu : relancer |
| NON IMPORTÉ | annoncé par MailStore, pas encore passé |

Le code de sortie vaut 0 seulement si tout est « vérifié », 7 sinon. Un fichier vide, un `.msg` ou un fichier hors de tout utilisateur sont des échecs. « À regarder » (pas d'en-tête, multipart sans fin) : archivé tel quel, à contrôler.

`--expected` accepte le collage de l'écran Archives (`nom`, `nombre`, colonnes suivantes ignorées, séparateurs de milliers admis ; **forme supposée**, à contrôler sur le premier collage) ou un CSV `utilisateur;dossier;nombre` avec ce titre (dossier comme dans le tableau : `boîte/Inbox`).

Quand un utilisateur est « vérifié », son dossier d'export peut être effacé à la main pour faire de la place, puis on exporte le suivant.

## 5. Avant d'éteindre MailStore

1. Tableau complet avec `--expected` d'une copie **fraîche** de l'écran Archives : tout « vérifié ». Si MailStore archive encore, arrêter ses profils d'archivage, réexporter, relancer.
2. Ouvrir quelques mails anciens, avec pièces jointes et accents, dans Arcmail.
3. Sauvegarde Arcmail faite et contrôlée (`backup run`, `backup verify`).
4. Arrêter MailStore sans le désinstaller ni effacer ses bases pendant quelques semaines.

## Ce que l'archive contient

Les octets du fichier exporté, sans rien retirer. **Ce n'est pas l'original à l'octet près** : MailStore ajoute des en-têtes `X-MailStore-*` et peut avoir reconstruit un message venu d'Exchange ou d'Outlook. Le même mail archivé ensuite par IMAP ne sera donc pas dédoublonné avec lui (deux messages) ; ses pièces jointes identiques ne sont stockées qu'une fois.

Ces en-têtes, quand ils sont en fin (ou au tout début) du bloc d'en-têtes :

- `X-MailStore-Folder-UTF7` : rend aux dossiers leur vrai nom (MailStore remplace `" > < | : \ /` par `_`), seulement s'il concorde avec l'arborescence exportée ;
- `X-MailStore-Date` : date de réception d'un mail sans `Received`, si elle est à moins de 48 h de `Date` ;
- `X-MailStore-Flags` : **non repris**, leur sens n'est pas documenté. Ils restent dans le fichier archivé ; lu/non lu et drapeaux sont donc absents d'Arcmail.

Un export refait peut écrire ces en-têtes autrement : un fichier dont le contenu a changé est archivé une seconde fois.

## Supposé, faute d'un MailStore sous la main

Constaté sur un export réel : la forme `utilisateur/boîte/dossiers`. **Supposé** : le contenu et les noms des fichiers, la forme des en-têtes `X-MailStore-*` (un seul exemple public), l'export de plusieurs utilisateurs d'un coup, le collage de l'écran Archives. Commencer par **un** petit utilisateur et regarder l'essai à blanc.

## Par IMAP, sans disque : à essayer, rien n'est construit

Le serveur IMAP intégré de MailStore est en lecture seule et chiffré, mais la documentation ne dit pas qu'il montre les archives des autres. Essai, sur le vrai MailStore :

1. Activer « IMAP Server (SSL) » dans MailStore Server Service Configuration.
2. Prendre un compte qui a accès à d'autres archives (administrateur, Archive Access débloqué ; avec MFA interne, un mot de passe d'application ; impossible avec Microsoft 365, Google ou ADFS).
3. S'y connecter avec Thunderbird (port 993), désactiver « N'afficher que les dossiers auxquels je suis abonné ».
4. Les dossiers « Archive of <utilisateur> » apparaissent-ils ? Comparer les nombres de deux dossiers, regarder la date de réception et les drapeaux, ouvrir un message et comparer sa source avec l'export EML.

S'ils apparaissent, un compte IMAP ordinaire d'Arcmail par connexion, avec des dossiers inclus par utilisateur (`Other Archives/Archive of X/*`), reprendrait tout sans disque. Il manquerait à Arcmail de quoi vérifier contre la source, et un essai sur un serveur d'essai.
