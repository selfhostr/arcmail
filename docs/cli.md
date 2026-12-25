# Ligne de commande (`arcmail`)

```sh
arcmail init --data-dir data --login admin@example.ch --tenant "Fiduciaire"  # affiche la clé de secours
arcmail serve --data-dir data                                                # 8484 et 8485 sur 127.0.0.1
arcmail login admin@example.ch
arcmail accounts add --name Compta --host imap.example.ch --user compta@example.ch
arcmail archives create 1 Principale
arcmail sync start 1
arcmail search 'facture "mars 2026"'
```

Un serveur IMAP signé par une autorité privée : `accounts add … --ca-file autorite.pem`, ou `accounts update <id> --ca-file autorite.pem`. Le fichier (PEM, sans clé privée) s'ajoute aux autorités du système et remplace une empreinte épinglée par `--pin`. Le conteneur est en lecture seule : y passer le fichier par l'entrée standard, `docker compose exec -T arcmail arcmail accounts update <id> --ca-file /dev/stdin < autorite.pem`.

## Sur la machine du serveur

| Commande | Effet |
|---|---|
| `serve` | `--listen`, `--port` (consultation, 8484), `--admin-port` (8485), `--admin-listen`, `--web-dir`, `--log-format text\|json`, `--cors-origin`, `--trusted-proxy` (ou `ARCMAIL_*`). Arrêt propre sur SIGTERM. 448 connexions en consultation et 64 en administration ; coupées après 30 s sans requête complète ou 60 s sans rien lire de la réponse. |
| `init` | dossier, clé maître, premier administrateur, client facultatif |
| `key export` | affiche la clé de secours |
| `doctor` | droits des fichiers, clé, bases, journal, alertes (clients contrôlés seulement serveur arrêté) |

`import` et `export` acceptent `--data-dir` (serveur arrêté), avec `--login` ou un jeton : les droits valent aussi en direct.

`import` prend un `.eml`, un mbox, un ZIP (dont un export Arcmail) ou un dossier (`.eml` et `.mbox`, ou Maildir). Vers un serveur, un dossier part en lots : un fichier illisible est listé sans arrêter les autres, et relancer après une coupure ne crée aucun doublon. `--mbox-variant mboxo|mboxrd` déséchappe un mbox venu d'ailleurs ; un export Arcmail est reconnu et rendu à l'identique sans option. En direct, la commande ne rend la main qu'après l'indexation et l'extraction des pièces jointes, souvent bien plus longues que l'import ; vers un serveur, elles se font ensuite en arrière-plan.

## Reprendre un MailStore

`migrate mailstore <dossier> --users|--user NOM --state <suivi>` (`--dry-run`, `--map`, `--expected`, `--report`, `--quick`, `--reverify`, `--into-existing`, `--data-dir`), puis `migrate status --state <suivi>`. Code 7 tant que tout n'est pas vérifié sans écart. Voir [migration-mailstore.md](migration-mailstore.md).

## Vers un serveur

`login`, `logout`, `status`, `settings`, `tenants`, `users`, `tokens`, `accounts`, `cleanup`, `archives`, `folders`, `sync`, `search`, `message`, `import`, `export`, `holds`, `retention`, `journal [--verify]`, `failures`. Détail : `arcmail <commande> --help`.

- Adresse : `--url`, `ARCMAIL_URL`, sinon celle de `login`, sinon `http://127.0.0.1:8485`. La ligne de commande parle au port d'administration ; envoyée à la consultation, elle le dit (`login` y est refusé).
- Jeton : `--token-file`, `ARCMAIL_TOKEN`, sinon la session de `login`, gardée dans `~/.config/arcmail/cli.json` (0600, refusé s'il est lisible par d'autres) et envoyée seulement au serveur qui l'a délivrée.
- `login` vers une autre machine en `http://` avertit et demande confirmation ; `--allow-cleartext` pour un script.
- Aucun mot de passe ni jeton en argument : saisie masquée, `--password-stdin` ou `--password-file`.
- Double authentification : `login` demande le code (ou `--code`, code de secours accepté) ; `tokens create` de même. Une activation imposée se fait dans l'interface web. Téléphone perdu et personne pour la retirer : `arcmail two-factor reset <identifiant> --data-dir data`, sur la machine du serveur. `settings set --require-two-factor off|admins|all`.
- `--json` partout. `--tenant` s'il y a plusieurs clients.
- `search` sort en code 7, avec un avertissement, tant que l'index ne couvre pas tout.
- `accounts delete` et `archives delete` montre le compte, le nombre de messages, la rétention et les gels, puis demandent le nom (`--yes` pour un script).

- `cleanup status|preview|enable|disable|run|history <compte>` : nettoyage de la boîte (`docs/nettoyage.md`). Durée : `--keep-months`, `--keep-days` ou `--keep-nothing`. `enable` montre l'aperçu puis fait retaper l'adresse du compte (`--address` pour un script) ; `run` attend la fin et sort en code 7 si le passage s'est arrêté. `settings set --mailbox-cleanup false` coupe toute l'instance.
- `expiry status|preview|enable|disable|history` : suppression des vieux mails de l'archive (`docs/vieux-mails.md`). Durée : `--years`. `enable` montre l'aperçu puis fait retaper le nom du client (`--name` pour un script). Option active, `import` exige `--accept-expiry` et `migrate mailstore` refuse de partir.
- Si des messages n'existent plus que dans l'archive, `accounts|archives|tenants delete` et `retention set` demandent en plus de retaper leur nombre (`--only-copies` pour un script ; `--yes` ne suffit pas).

## Entretien et sauvegarde

`maintenance status|run <tâche>|report <nom>|replace-journal|settings`, `backup status|run|resume`. Avec `--data-dir` (serveur arrêté), `run` travaille au premier plan ; `backup run --to` choisit le dossier. `backup resume` reprend un dossier que l'instance a trouvé vide, ou qui servait à une autre copie d'elle ([entretien.md](entretien.md#sauvegarder-et-restaurer)).

Sur la machine seulement : `backup list <dossier>`, `backup verify <dossier>`, `backup restore <dossier> <dossier vide>`. La clé maître n'est pas dans la sauvegarde : la donner par `--key-file` (clé de secours) ou `ARCMAIL_MASTER_KEY_FILE`.

`sync ack-sizes <archive>` confirme avoir vu les messages dont la taille différait de celle annoncée.

## Heure du serveur et perte acceptée

Administrateur de l'instance seulement, vers un serveur.

- `key rotate` (serveur arrêté) : change la clé maître et montre la nouvelle clé de secours dès qu'elle est en service. Une erreur veut dire que rien n'a changé ; ce qui reste à finir est un avertissement. L'ancienne relit encore les sauvegardes d'avant. Clé fournie par un secret séparé : `--new-key-file <fichier>`.
- `clock show [--all]`, `clock accept [--all]` : montre l'heure du serveur, fait retaper « heure juste » (`--yes` pour un script). `--all` confirme chaque client qui l'attend ; code 7 si l'un échoue.
- `rules show`, `rules confirm` : après une restauration ; il faut retaper le nom du client et la confirmation (script : `--name`, `--confirmation`).
- `loss show <pack>`, `loss accept <pack>`, `loss list` : `accept` montre d'abord ce qui est perdu, puis demande le nom du client (`--yes` pour un script). Les alertes nomment le pack. `backup run --data-dir` liste les pertes acceptées.

## Client refusé

- `tenants list` montre pourquoi un client est refusé.
- `refused restore <id> [--snapshot]` : par le serveur ; avec `--data-dir` (serveur arrêté), `--from` choisit le dossier de sauvegarde.
- `refused loss|abandon <id>`, `refused abandoned` : `abandon` montre la perte puis demande le nom (`--yes` pour un script). Rétention ou gels illisibles : `--yes` ne suffit pas, il faut retaper le nom et la confirmation affichée (script : `--name` et `--confirmation`).
- `refused report <id>` : le rapport de la dernière restauration faite par le serveur.
- `backup access` : après une restauration, qui peut se connecter et quels jetons sont suspendus ; `--settle` dit que c'est relu, `--keep <jeton>` garde un jeton, les autres sont révoqués.
- `backup restore --accept-damage` (et `refused restore --accept-damage`) remet tout ce qui est sain quand le support de sauvegarde s'est abîmé, et liste les messages touchés ; sortie 7.
- `backup restore --earlier-copies` reprend, pour chaque client absent, sa dernière bonne copie et en dit la date.
- `backup run --data-dir`, `backup verify`, `backup restore` et `refused restore` rendent le même verdict : 0 seulement si rien ne manque par rapport à la dernière sauvegarde, 7 (« INCOMPLÈTE ») s'il manque quelque chose, 1 (« NON CONFORME ») pour un dégât non accepté ([entretien.md](entretien.md#sauvegarder-et-restaurer)). `verify` juge la sauvegarde nommée elle-même : une ancienne saine donne 0, et les plus récentes sont citées « à voir ». `list` et `status` montrent les clients absents.
- Dernière sauvegarde illisible : `verify` et `restore` s'arrêtent et en proposent une autre, à nommer par `--snapshot`.

## Codes de sortie

| Code | Sens |
|---|---|
| 0 | réussi |
| 1 | erreur (dont contrôle `doctor` ou `journal --verify` en échec) |
| 2 | usage |
| 3 | authentification ou droits |
| 4 | introuvable |
| 5 | refusé : rétention, gel, conflit |
| 6 | serveur injoignable |
| 7 | fait en partie : messages en échec à l'import, à l'export ou à la synchronisation ; migration non vérifiée |
