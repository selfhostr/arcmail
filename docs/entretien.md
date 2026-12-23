# Entretien

Code : `crates/engine/src/maintenance/`. Une file par client (`Chore::Maintenance`), une tâche à la
fois, dans un fil de faible priorité. La sauvegarde couvre toute l'instance. Automatique dès que le
moteur est démarré ; chaque tâche se lance aussi à la main.

| Tâche | Quand | Ce qu'elle garantit |
|---|---|---|
| Sceau | chaque jour UTC terminé, jours manqués compris | le journal du jour ne peut plus changer sans que `verify` le voie ; preuve externe si réglée, réessayée chaque heure |
| Contrôle | chaque jour, dans la fenêtre | base, journal et dossier des packs comparés ; tout pack relu en entier au moins une fois par période ; des messages au hasard reconstruits et comparés à leur empreinte ; chaque message cherché dans l'index |
| Compaction | idem | la place des contenus supprimés est rendue ; un contenu supprimé quitte le disque au plus `max_dead_days` après sa purge |
| Recompression | idem | les packs scellés passent en profil fort, un par un |
| Sauvegarde | chaque jour, si une destination est réglée | copie complète et cohérente, moteur en marche |

Une anomalie lève une alerte qui nomme les messages touchés, et le rapport daté du contrôle reste
dans `journal/scrub/`, son empreinte dans le journal. Rien n'est corrigé sans demande. Un échec est
retenté après 15 minutes, puis de moins en moins souvent, et reste visible (`maintenance_status`).
Une date à venir, laissée par une horloge qui avançait, ne compte pas : la tâche est due aussitôt.

**Base.** Relue en entier à chaque contrôle, sauf si la lecture dure plus d'une demi-heure : elle prend
alors au plus un cinquantième du temps, et revient au moins tous les 30 jours ; `database_checked_at`, dans
le rapport, dit de quand elle date. À la main, la base est toujours relue. La lecture s'arrête d'elle-même si
le moteur s'arrête, si le client est supprimé, ou si l'archivage remplit 4 Gio de WAL pendant ce temps (il ne
peut pas être reporté sous un lecteur) : le contrôle est alors partiel, et recommence le lendemain.

**Index.** Seule réparation faite d'office, l'index étant reconstructible : par tranches de
`index_batch`, chaque message visible et hors file d'indexation doit s'y trouver avec toutes ses
archives, sinon il est remis en file, et l'état de la tâche dit combien. Le passage reprend où il
s'est arrêté. Non vérifié : un texte de pièce absent d'un message présent.

**Réécritures.** Le nouveau pack est écrit à part, relu en entier, mis en place, puis inscrit avec
tous ses contenus dans une seule transaction ; l'ancien n'est effacé que si plus rien ne le cite. Un
arrêt à n'importe quelle étape laisse l'un ou l'autre complet. Il faut la place des deux copies.

## Réglages

`Engine::set_maintenance_settings`, gardés dans `maintenance.json`. L'heure (`scrub_hour`), l'adresse
d'horodatage et son mot de passe sont dans les réglages généraux.

| Réglage | Défaut | |
|---|---|---|
| `window_hours` | 6 | durée de la fenêtre quotidienne ; 24 : toujours |
| `load_percent` | 50 | part du temps passée à travailler ; l'archivage passe toujours avant |
| `compaction.dead_percent` | 30 | part morte qui déclenche la réécriture |
| `compaction.max_dead_days` | 30 | délai au-delà duquel un seul contenu mort suffit |
| `recompression.*` | niveau 19, blocs de 4 Mio | choisi sur mesures (`docs/bench.md`) ; pas de dictionnaire de compression, il garderait des fragments de messages supprimés pour 1 % de place |
| `scrub.period_days` | 30 | période de relecture complète |
| `anchors.export_dir` | aucun | dossier qui reçoit une copie de chaque sceau |
| `backup.destination`, `backup.keep_days` | aucune, 30 | dossier existant hors des données ; durée de garde |

## Sauvegarder et restaurer

Deux jours sans réussite lèvent l'alerte `BackupLate` ; sans destination réglée ni copie récente faite
à la main, `BackupNotConfigured` le rappelle, sans gravité. Les deux sont calculées à la lecture des
alertes de l'instance : elles se voient même si la tâche de fond est morte ou désactivée.

**La clé maître n'est jamais dans la sauvegarde.** L'exporter (`export_master_key`) et la garder
ailleurs, sur papier par exemple : sans elle, tout est illisible. Le manifeste donne son empreinte de
contrôle. Après une rotation, garder l'ancienne clé tant que des sauvegardes d'avant existent.

La sauvegarde contient les packs chiffrés, mais **les objets, adresses et noms de fichiers sont en
clair** dans les bases : protéger le support. L'index et les textes extraits n'y sont pas, ils se
reconstruisent. Un pack scellé n'est copié qu'une fois, et une bonne copie n'est jamais remplacée
par une autre version : celle-ci va dans la sauvegarde elle-même. Une sauvegarde interrompue
n'apparaît pas et ne touche pas aux précédentes. Chaque nouvelle copie est relue comme le ferait une
restauration : incomplète (base incohérente, pack ou journal abîmé), elle est gardée, mais n'efface
aucune ancienne et ne compte pas comme une réussite. `BackupFailed` dit pourquoi, et aussi si une
ancienne ne se lit plus. Une archive ou un client supprimé quitte les sauvegardes `max_dead_days` +
`keep_days` après sa purge, à un ou deux passages près. Tant que l'heure d'un client est à confirmer
(`ClockUnconfirmed`, horloge en avance ou long arrêt), aucune n'expire. Chaque sauvegarde porte un
numéro d'ordre (`number`) : il dit laquelle est la plus récente, quoi que disent les dates. Un client
qui ne s'ouvre pas n'arrête pas les autres : voir [Client refusé](#client-refusé).

Pour restaurer :

1. `list_backups(dossier)`, puis `verify_backup(dossier, date, clé)` : tout est relu et comparé.
   Sans date, celle du plus grand numéro ; si la plus récente est illisible, il faut en nommer une
   autre. `warnings` dit si une date contredit l'ordre : l'horloge s'est trompée un jour.
2. `restore_backup(dossier, date, dossier vide, clé)` : copie, puis contrôle complet du résultat.
   En cas d'erreur, le dossier refuse de s'ouvrir ; recommencer dans un autre.
3. Fournir la clé maître à l'instance (`ARCMAIL_MASTER_KEY_FILE` ou `master.key`), puis démarrer.
   Les messages sont lisibles aussitôt, la recherche se complète en fond.

Un dégât que l'original avait déjà est signalé à part (`known_problems`) et n'empêche pas de
restaurer le reste. Un client absent de la sauvegarde est nommé (`missing`), et l'instance restaurée
le refuse. `restore_backup_with` avec `earlier_copies` reprend sa dernière bonne copie d'avant, et dit
laquelle (`earlier`) : le courrier arrivé depuis y manque.

**Restaurer fait réapparaître ce qui a été supprimé depuis la sauvegarde** : archives, comptes,
clients. Rien ne le dit dans l'instance restaurée, dont le journal s'arrête aussi à cette date. Les
gels et la rétention décidés depuis manquent de même. Juste après la restauration :

1. Relever les suppressions dans l'ancien journal, s'il se lit encore (`deletion_requested`,
   `account_deletion_requested`), ou dans les demandes reçues, à partir de la date de la sauvegarde.
2. Remettre d'abord les gels et la rétention, puis supprimer de nouveau : `delete_archive`,
   `delete_account`, `delete_tenant` (`arcmail archive delete`, etc.). C'est une suppression
   ordinaire : refusée sous rétention ou gel, inscrite au journal, purgée en fond.
3. Le contenu quitte ensuite les sauvegardes suivantes dans le délai habituel. Celle qui a servi à
   restaurer le contient jusqu'à son expiration : la restaurer encore le ramènerait encore.

La suppression des vieux mails (`docs/vieux-mails.md`) est suspendue dans l'instance restaurée, jusqu'à un
nouvel aperçu et une nouvelle confirmation.

Le nettoyage de la boîte (`docs/nettoyage.md`) s'appuie sur la dernière sauvegarde complète de la
destination réglée : il relit chaque message dedans avant de le supprimer du serveur mail. Après une
restauration il est suspendu partout, à confirmer de nouveau, et ses comptes sont tenus pour « peut-être
nettoyés » : l'instance ne sait plus ce qui a été supprimé depuis.

## Copie avant migration

Une nouvelle version peut changer le schéma des bases. Avant de migrer une base existante, le
serveur en fait une copie cohérente à côté, la relit, puis migre en une seule transaction :

- `<données>/control.sqlite.avant-migration`
- `<données>/tenants/<client>/meta.sqlite.avant-migration`

Sans la place (taille de la base et de son WAL) ou si la copie échoue, rien n'est migré : le client
reste fermé, avec l'alerte qui dit la place nécessaire et la place libre ; les autres s'ouvrent. Pour
`control.sqlite`, le serveur ne démarre pas. Libérer de la place et redémarrer suffit.

La copie est effacée après la première sauvegarde réussie (celle de la base de contrôle : quand
aucun client n'y manque). Sans destination de sauvegarde, elle reste. Il n'y en a qu'une par base :
une nouvelle migration la remplace. Celle de `control.sqlite` part aussi à la suppression d'un client
et au changement de clé maître, parce qu'elle garde les anciennes clés.

**Revenir à l'ancienne version**, tant que les copies sont là : arrêter le serveur ; pour chaque base
qui a une copie, effacer `X.sqlite`, `X.sqlite-wal` et `X.sqlite-shm`, puis renommer
`X.sqlite.avant-migration` en `X.sqlite` ; lancer l'ancien programme. Ce qui a été fait depuis la
mise à jour n'est plus dans la base : reposer les gels et les réglages de conservation, refaire les
imports ; la synchronisation reprend le courrier encore sur le serveur. Lancer ensuite un contrôle.
Une fois la copie effacée, revenir en arrière passe par la restauration d'une sauvegarde antérieure.

`dev/upgrade-test ANCIENNE NOUVELLE VOLUME` joue cette mise à jour et ce retour en arrière sur une copie, avec
les deux images, et compare gels, conservation, recherche et contenu des mails. À lancer avant chaque
version qui change un schéma.

## Heure du serveur

La rétention se compte avec une heure de confiance propre à chaque client, pas avec l'horloge seule
([meta.md](meta.md)).

| Situation | Effet |
|---|---|
| Moteur en marche, horloge avancée de plus de cinq minutes, d'un coup ou par petits pas | refusée, alerte `ClockUnconfirmed` ; la rétention continue au rythme du temps de marche |
| Machine en veille, puis réveillée | rien : la veille compte comme du temps passé |
| Machine virtuelle figée par son hôte plus de cinq minutes, ou horloge remise à l'heure plus d'une heure après le démarrage | l'heure est à confirmer |
| Serveur éteint, ou horloge avancée avant le démarrage ou dans l'heure qui suit | acceptée dans la limite d'une réserve de sept jours, que chaque heure de marche remplit de quatre heures |

Éteint chaque nuit et chaque week-end, un serveur ne manque jamais de réserve : il suffit qu'il tourne
un cinquième du temps. Deux semaines de fermeture demandent une confirmation. Une avance de plus d'un
jour, ou refusée, est au journal du client (`clock_advanced`, sa durée, acceptée ou non).

**Ce que cela protège** : une horloge ou une source de temps faussée ne libère pas une archive avant
l'échéance, au pire de sept jours, plus quatre heures par heure de marche pour qui redémarre la machine
sans cesse. Dix ans de rétention demandent donc au moins deux ans de marche, et chaque pas de plus d'un
jour laisse une trace.

**Ce que cela ne protège pas** : l'administrateur du système (`root`) peut toujours effacer le disque,
modifier la base ou remplacer le programme. Seuls une sauvegarde hors de sa portée et l'ancrage externe
des sceaux ([journal.md](journal.md)) prouvent alors ce qui manque.

## Client refusé

Un client dont la base ou le dossier manque, ou ne se lit pas, est refusé (`TenantUnavailable`),
jamais recréé vide. Vérifier d'abord que son volume est monté, puis redémarrer.

**Sauvegardes.** Celle des autres clients continue. Elle est incomplète, nomme le client
(`BackupReport::missing`), et `BackupFailed` reste levée. Les copies du client n'expirent plus tant
qu'il est refusé, ni pendant `keep_days` après son retour. Celles des autres expirent normalement : une
sauvegarde expirée est réduite à ce client, sous le nom `<date>-garde`. Elle garde aussi sa base de
contrôle, donc les noms des clients et des utilisateurs de ce jour-là. Si aucun client ne s'ouvre, rien
n'est publié.

**Le remettre** : `restore_tenant(client, dossier, date)`, moteur en marche, administrateur de
l'instance. Sans date, la plus récente qui le contient ; abîmée, elle est refusée et il faut en nommer
une autre. La copie est préparée et contrôlée à côté, puis prend sa place. L'ancien dossier va dans
`tenants/replaced/<client>-<date>`, jamais effacé : il a peut-être du courrier plus récent, et il
occupe sa place jusqu'à ce qu'on l'efface à la main. `warnings` nomme les archives revenues et les
règles reprises (ci-dessous). Une copie de plus de sept jours laisse son heure à confirmer
(`accept_clock`). Clé, utilisateurs et droits ne changent pas. Un arrêt en route : recommencer.
Un client supprimé ne revient pas ainsi, sa clé n'existe plus.

**Les règles de suppression** ne reculent pas avec la copie. Avant sa mise en place, elle reçoit de
l'ancienne base, même abîmée, les gels en vigueur et la plus longue des deux rétentions. Une archive ou
un compte dont la suppression était refusée le reste : si le courrier qui l'interdisait manque à la
copie, un gel est posé et dit jusqu'à quand. Tout est au journal. Si l'ancienne base ne se lit pas en
entier, rien ne se supprime chez ce client, purges en cours comprises (alerte `RulesUnconfirmed`),
jusqu'à ce que l'administrateur de l'instance relise gels et rétention, puis appelle `confirm_rules`.
La restauration complète et `earlier_copies` font de même avec les bases des sauvegardes plus récentes
du même dossier. S'il n'y en a pas, ce qui a été décidé depuis la sauvegarde est inconnu, sans alerte.

**L'abandonner**, s'il n'en existe aucune copie : `tenant_loss(client)` décrit la perte et rend une
phrase à montrer (`statement`) et une `confirmation` ; `abandon_tenant(client, confirmation)` détruit
la clé et efface le dossier. Refusé si une sauvegarde du dossier réglé le contient, si ce dossier ne
se lit pas, ou si un gel ou la rétention se lit encore et s'y oppose : une ligne abîmée n'en cache pas
une autre. Si rien ne le prouve mais que tout ne se lit pas, la phrase le dit : c'est à l'exploitant
d'en répondre. Refusé depuis plus de sept jours, le client ne
sait plus si l'heure est juste : si sa rétention est finie à la date du serveur, la phrase cite cette
date (`clock_unconfirmed`), et confirmer l'abandon la confirme. La trace reste dans `abandoned.json`, copié dans
chaque sauvegarde, et dans `abandoned_tenants()`.

## Pack perdu

Un pack que rien ne répare rend chaque sauvegarde incomplète : aucune ancienne n'expire, et le disque
de sauvegarde se remplit. Réservé à l'administrateur de l'instance :

1. Chercher d'abord une bonne copie dans les anciennes sauvegardes : après, elles expirent de nouveau.
2. `pack_loss(pack)` relit le pack et rend les messages et les archives touchés, avec une
   `confirmation` propre à cette perte.
3. `accept_pack_loss(pack, confirmation)` l'inscrit au journal du client. Refusé (`Conflict`) si la
   perte a changé entre-temps. Rien n'est effacé, et les alertes du client restent.

Les sauvegardes suivantes sont complètes, avec la perte dans leur rapport (`accepted_losses`). Une
perte plus grande n'est pas couverte. Un pack qui se relit de nouveau reprend sa place normale. Une
instance restaurée ne garde pas les acceptations.

Un journal qui refuse l'écriture rend aussi les sauvegardes incomplètes, jusqu'à son remplacement. Une
anomalie qui ne le bloque pas (horloge qui a reculé, rapport de contrôle perdu) reste signalée, sans
cet effet.

## Journal abîmé

L'archivage continue, mais plus rien n'est journalisé (`JournalBlocked`). `replace_journal`, réservé
aux administrateurs, garde l'ancien en entier sous `journal/replaced/` et en ouvre un nouveau, dont la
première entrée cite son empreinte et ses anomalies. `verify_journal` le rappelle pour toujours.

## Limites

- Un pack recompressé avant le retrait du dictionnaire se lit toujours. Il garde le sien, et les
  fragments de messages qu'il contient, jusqu'à la prochaine recompression, qui le réécrit sans.
- Un arrêt attend la fin du pack en cours de réécriture ; un arrêt forcé est sans danger.
- Le débit se règle entre deux packs, pas pendant.
