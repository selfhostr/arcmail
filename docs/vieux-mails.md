# Suppression des vieux mails

Option par client : « supprimer de l'archive les mails de plus de X ans ». **Coupée par défaut** : sans elle, rien n'est jamais supprimé tout seul. X est un nombre entier d'années, 1 au moins. Dans le doute, le mail reste et le compte rendu dit pourquoi.

## Activer

Un administrateur, du client ou de l'instance, demande un aperçu (rien n'est écrit), le lit, puis retape le nom du client. L'aperçu vaut une heure et une fois. Changer X, ou relever une suspension, passe par le même chemin. Refusé si l'heure ou les règles sont à confirmer (`docs/entretien.md`).

L'aperçu dit combien de mails partiraient, leur taille, leur période, combien n'existent plus que dans l'archive (le nettoyage de la boîte les a retirés du serveur mail), et combien restent, par raison. Les sauvegardes déjà faites gardent ces mails jusqu'à leur expiration : l'aperçu le rappelle (`notice`).

## Ce qui part

Tout se juge par présence (un mail dans un dossier d'une archive), dans la transaction qui supprime (`meta/src/expiry.rs`, un seul juge pour l'aperçu et le passage). Une présence part si **tout** est vrai :

| Règle | Raison affichée sinon |
|---|---|
| le serveur ou le fichier importé a donné une date de réception | `missing_date` |
| cette date n'est ni future, ni d'avant 1990, et l'expéditeur n'annonce pas une date plus récente que X ans | `doubtful_date` |
| elle a plus de X ans, jour pour jour, à l'heure de confiance | (trop récent, non compté) |
| ni l'archive, ni le compte, ni le client n'est gelé | `legal_hold` |
| la rétention du client, s'il en a réglé une, est finie | `retention` |
| le nettoyage de la boîte n'est pas en train de supprimer ce mail du serveur | `server_deletion` |

Le même mail dans une autre archive, ou reçu plus récemment dans un autre dossier, y reste : ses octets ne partent qu'avec sa dernière présence. Archives en pause comprises.

## Déroulement

Un passage par jour, dans la boucle de purge de l'archive supprimée à la main : mêmes fonctions pour retirer les présences, vider l'index, effacer les packs et compacter. Par lots de `purge_batch` (500), une transaction chacun : présences, empreintes, bilan et événement, ou rien. Les lectures ne sont pas bloquées, et l'archivage passe devant.

- Un gel posé, une rétention allongée ou l'option coupée comptent dès le lot suivant.
- Un passage ne supprime jamais plus que ce qu'il a compté au départ.
- Beaucoup plus de mails que prévu : tout s'arrête (`held`, alerte `ExpiryHeld`) jusqu'à un nouvel aperçu. « Prévu » : ceux de l'aperçu qui restent à supprimer, moitié en plus et 100 au moins ; et, pour ceux qui vieillissent d'un jour à l'autre, le plus grand de : un vingtième du client, la moitié de l'aperçu, 100. Ajouter une boîte pleine d'anciens mails, ou en importer beaucoup, suspend donc l'option.
- Arrêt brutal : le passage est clos à l'ouverture, le suivant reprend aussitôt.
- Restaurer une sauvegarde suspend l'option jusqu'à une nouvelle confirmation.

Journal : `expiry_enabled`, `_changed`, `_confirmed`, `_disabled`, `_held`, et un `_removed` par lot (archive, nombre, octets, période, empreinte des empreintes). Bilan : `GET …/expiry` et `…/expiry/runs`.

## Un mail supprimé ne revient pas

Il est souvent encore sur le serveur mail, ou dans le fichier d'où il venait. Deux moyens de ne pas le reprendre :

| | Garder une empreinte (retenu) | Filtrer par âge à l'archivage |
|---|---|---|
| Autre dossier, autre serveur, UIDVALIDITY changée | reconnu : l'empreinte est celle des octets | manqué si le serveur donne la date du jour au mail déplacé |
| Vieux mail jamais vu | archivé, puis jugé par un passage, compté et journalisé | jamais archivé, en silence |
| Coût | 40 octets par mail supprimé | aucun |

L'empreinte ne peut écarter qu'un mail déjà jugé, compté et inscrit au journal : c'est la plus sûre. La table `expired_messages` garde l'empreinte et la date, rien du contenu. Un mail écarté est compté (`expired`) dans la synchronisation et l'import, jamais en silence. L'empreinte n'écarte plus rien si l'option est coupée, si X devient plus grand que l'âge du mail, si l'archive est gelée, ou si le mail existe encore ailleurs et revient avec une date récente. Dans les trois premiers cas, les dossiers sont relus depuis le début à la synchronisation suivante : les mails encore sur le serveur s'archivent de nouveau, le reste n'est pas retéléchargé (`docs/imap.md`).

Un import volontaire pendant que l'option est active est refusé (`expiry_active`), même à blanc ; `accept_expiry` (CLI `--accept-expiry`) l'autorise en connaissance de cause. La migration MailStore, elle, demande de couper l'option d'abord.

## Limites

- Supprimé de l'archive, pas du serveur mail : c'est le rôle du nettoyage de la boîte, qui garde alors ces mails faute de copie archivée (`not_archived`).
- Les sauvegardes déjà faites gardent les mails jusqu'à leur expiration.
- Un serveur qui rend des octets différents pour le même mail le fait revenir ; le passage suivant le supprime s'il est toujours vieux.
- Un mail sans date de réception ne part jamais tout seul.
- La place d'un pack en partie vivant revient avec la compaction (`docs/entretien.md`), pas aussitôt.
