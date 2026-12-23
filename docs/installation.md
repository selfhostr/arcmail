# Installation et exploitation

Il faut Docker avec Compose. Les commandes se lancent dans le dossier du dépôt, où se trouve `compose.yaml`. L'image publiée est `ghcr.io/selfhostr/arcmail:latest` (ou `codefloe.com/selfhostr/arcmail:latest`), pour amd64 ; `docker compose build` la reconstruit depuis le dépôt.

Le conteneur tourne sous l'utilisateur 10001, sans capacités Linux. Les données sont dans le volume `arcmail-data`, monté sur `/data`. Deux ports, ouverts sur `127.0.0.1` seulement : **8484** pour consulter les archives, **8485** pour administrer (et pour la ligne de commande).

## Première installation

```sh
docker compose run --rm arcmail init --login admin@example.ch --tenant "Fiduciaire"
docker compose up -d
docker compose ps        # « healthy »
```

`init` demande le mot de passe (10 caractères au moins), crée l'administrateur et le client, et affiche la clé de secours. Il se lance **avant** `up` : un dossier de données n'est ouvert que par un processus à la fois.

Sans `init`, le serveur démarré écrit un jeton valable 24 h, à présenter à `POST /api/v1/setup` (port 8485) :

```sh
docker compose exec arcmail cat /data/setup-token
```

Ensuite, la ligne de commande s'emploie dans le conteneur :

```sh
docker compose exec arcmail arcmail login admin@example.ch
docker compose exec arcmail arcmail accounts add --name Compta --host imap.example.ch --user compta@example.ch
docker compose exec arcmail arcmail archives create 1 Principale
docker compose exec arcmail arcmail sync start 1
docker compose exec arcmail arcmail status
```

La session de `login` est gardée dans le conteneur et disparaît quand il est recréé. Réglages, sauvegarde et journal sont décrits dans [cli.md](cli.md). Pour `import` et `export` sur de gros dossiers ou un Maildir, monter les fichiers dans un conteneur à part, serveur arrêté, lisibles par l'utilisateur 10001.

## Clé de secours

La clé maître chiffre les clés des clients. Sans elle, ni les données ni les sauvegardes ne sont lisibles. Elle est dans `/data/master.key` et **n'est jamais dans les sauvegardes**. La réafficher :

```sh
docker compose exec arcmail arcmail key export
```

La garder hors du serveur (gestionnaire de mots de passe, papier en lieu sûr), jamais à côté des sauvegardes. La clé peut aussi être fournie par un secret séparé du volume : voir [control.md](control.md#clés).

## Sauvegarde

1. Dans `compose.yaml`, retirer les `#` des deux blocs `backups`, puis `docker compose up -d`.
2. Régler la destination, lancer, vérifier :

```sh
docker compose exec arcmail arcmail login admin@example.ch
docker compose exec arcmail arcmail maintenance settings set --backup-destination /backups
docker compose exec arcmail arcmail backup run
docker compose exec arcmail arcmail backup status       # attendre la réussite
docker compose exec arcmail arcmail backup verify /backups --key-file /data/master.key
```

La sauvegarde est ensuite quotidienne. Les packs y sont chiffrés, mais **les bases contiennent sujets, adresses et noms de fichiers en clair** : protéger le support.

Un volume sur le même disque ne protège pas d'une panne de ce disque. Pour un autre support, remplacer `backups:/backups` par un dossier de l'hôte (`/mnt/sauvegardes/arcmail:/backups`) qui appartient à l'utilisateur du conteneur :

```sh
sudo install -d -o 10001 -g 10001 -m 0700 /mnt/sauvegardes/arcmail
```

Serveur arrêté :

```sh
docker compose stop
docker compose run --rm arcmail backup run --data-dir /data --to /backups
docker compose start
```

## Restauration

La restauration écrit dans un volume **neuf** : l'ancien n'est pas touché. La clé de secours est lue sur l'entrée standard, depuis un fichier `cle-de-secours.txt` à effacer ensuite.

```sh
docker compose stop
docker volume create arcmail-data-restaure
docker run --rm -i -v arcmail-data-restaure:/data -v arcmail-backups:/backups:ro \
  --entrypoint sh ghcr.io/selfhostr/arcmail:latest -c 'umask 077; cat > /tmp/cle &&
    arcmail backup restore /backups /data --key-file /tmp/cle --yes &&
    cp /tmp/cle /data/master.key' < cle-de-secours.txt
```

La sortie doit dire `fidèle`. En cas d'erreur, recommencer dans un autre volume. La sauvegarde la plus récente est prise ; `--snapshot <nom>` en choisit une autre. Les noms :

```sh
docker run --rm -v arcmail-backups:/backups:ro ghcr.io/selfhostr/arcmail:latest backup list /backups
```

Puis, dans `compose.yaml`, remplacer `name: arcmail-data` par `name: arcmail-data-restaure` et lancer `docker compose up -d`. Compose signale que le volume n'a pas été créé par lui : c'est attendu. Les messages sont lisibles aussitôt, la recherche se complète en fond. Ne supprimer l'ancien volume qu'après avoir vérifié le nouveau.

Avec un dossier de l'hôte, mettre son chemin à la place de `arcmail-backups`.

## Mise à jour

Une base migrée par une version plus récente est refusée par l'ancienne : **sauvegarder avant**, un retour en arrière passe par la restauration.

```sh
docker compose exec arcmail arcmail backup run          # puis attendre : backup status
docker tag ghcr.io/selfhostr/arcmail:latest arcmail:precedent
docker compose pull
docker compose up -d
docker compose ps                                       # « healthy »
```

L'arrêt laisse 30 secondes aux requêtes en cours, puis ferme le moteur.

## Les deux ports

| Port | Sert | À ouvrir |
|---|---|---|
| 8484 (`ARCMAIL_PORT`) | consultation : lecture, recherche, export, session. Tout le reste répond 404 | aux utilisateurs, derrière TLS |
| 8485 (`ARCMAIL_ADMIN_PORT`) | administration : toute l'API | derrière un VPN ou un filtre d'adresses, jamais à tous |

`ARCMAIL_ADMIN_LISTEN` donne à l'administration une autre adresse d'écoute que `ARCMAIL_LISTEN` (hors Docker, ou en réseau d'hôte). Une session ouverte sur 8484 ne vaut rien sur 8485.

## Relais inverse

Arcmail ne fait pas de TLS : placer un relais devant et ne jamais publier les ports directement. Avec Caddy sur l'hôte, l'administration réservée au réseau du VPN (`100.64.0.0/10` pour Tailscale) :

```
archives.example.ch {
    reverse_proxy 127.0.0.1:8484
}

admin.archives.example.ch {
    @dehors not remote_ip 100.64.0.0/10
    respond @dehors 403
    reverse_proxy 127.0.0.1:8485
}
```

Avec nginx, dans un `server` qui porte déjà le certificat :

```nginx
location / {
    proxy_pass http://127.0.0.1:8484;
    # `$http_host` garde le port : il doit égaler celui de l'origine vue par le navigateur.
    proxy_set_header Host $http_host;
    proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
    proxy_set_header X-Forwarded-Proto $scheme;
    # Imports et exports : gros fichiers, longues réponses.
    client_max_body_size 20g;
    proxy_request_buffering off;
    proxy_buffering off;
    proxy_read_timeout 1h;
}
```

Pour l'administration, un second `server` sur `127.0.0.1:8485`, avec `allow` et `deny all`.

**Déclarer le relais** (cookie `Secure`, et `X-Forwarded-Host` s'il ne garde pas `Host`), sinon tous les appelants partagent son compteur d'essais : vingt mots de passe faux bloquent toutes les connexions. Depuis le conteneur, un relais de l'hôte apparaît sous l'adresse de la passerelle du réseau :

```sh
docker network inspect arcmail_default -f '{{(index .IPAM.Config 0).Gateway}}'
docker compose exec arcmail arcmail login admin@example.ch
docker compose exec arcmail arcmail settings set --trusted-proxy 172.18.0.1   # l'adresse obtenue
```

`--trusted-proxy` remplace la liste : le répéter s'il y a plusieurs relais. Docker peut changer de passerelle après un `docker compose down` : à la première connexion, le log signale alors « X-Forwarded-For ignoré » avec l'adresse à déclarer. Un relais placé dans un conteneur du même réseau se déclare par sa propre adresse.

## Mémoire et processus

`compose.yaml` borne le conteneur à 4 Gio et 2 048 fils. Ordre de grandeur mesuré pendant une synchronisation : 0,45 Gio pour un client, 1,3 Gio pour quatre à la fois. Relever `mem_limit` quand beaucoup de clients synchronisent ou importent en même temps, ou si `docker inspect -f '{{.State.OOMKilled}}' <conteneur>` répond `true` ; relever `pids_limit` si les logs disent qu'un fil ou un processus n'a pas pu être créé.

Sans Docker, lancer le serveur avec `MALLOC_ARENA_MAX=2` (ligne `Environment=` d'une unité systemd) : sinon la glibc garde une réserve de mémoire par fil et le pic double presque.

## Santé et journaux

Le conteneur interroge `/readyz` sur les deux ports : il est « healthy » quand le serveur peut servir. Les alertes (disque, intégrité, sauvegarde en retard) ne le rendent pas malade : les suivre avec `arcmail status`. Contrôle hors ligne, serveur arrêté : `docker compose run --rm arcmail doctor`. Journaux : `docker compose logs arcmail`.
