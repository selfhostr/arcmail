# Nettoyage de la boîte

Supprime du serveur mail les messages déjà archivés et plus vieux qu'une durée choisie. C'est la seule fonction d'Arcmail qui détruit du courrier sur un serveur mail : dans le doute, elle ne supprime pas et le dit. Désactivée par défaut, compte par compte.

## Activer

Un administrateur du client demande un aperçu (rien n'est écrit sur le serveur), le lit, puis retape l'adresse du compte. L'aperçu vaut une heure et une fois. Changer la durée, les dossiers ou les drapeaux passe par le même chemin. Refusé sans sauvegarde automatique réglée, sans archive active, si le serveur n'a pas UIDPLUS, ou si l'heure est à confirmer.

## Ce qui part

Un message part si **tout** est vrai au moment de le faire (`engine/src/cleanup/rules.rs`, un seul juge pour l'aperçu, le tri et la transaction qui précède la suppression) :

| Règle | Raison affichée sinon |
|---|---|
| présent dans chaque archive active du compte qui suit ce dossier, même dossier, même UID, même UIDVALIDITY | `not_archived`, `paused`, `ambiguous` |
| relu et déchiffré à l'instant, empreinte bonne | `damaged` |
| taille du serveur, Message-ID et INTERNALDATE égaux à ceux de l'archive, relus juste avant | `size`, `message_id`, `date` |
| relu aussi **dans la sauvegarde** la plus récente, faite après son archivage, sceau vérifié | `not_backed_up` |
| archivé depuis 24 heures au moins | `fresh` |
| INTERNALDATE plus vieille que la durée, à l'heure de confiance ; l'en-tête `Date` ne compte jamais | `recent` |
| ni brouillon, ni drapeau (réglable), ni `\Deleted` posé par un autre | `draft`, `flagged`, `deleted` |
| dossier exclu ni de l'archive, ni par la personne ; aucun échec d'archivage | `excluded`, `failed` |

Un message sans Message-ID, ou qui en a deux, reste toujours.

## Déroulement d'un passage

1. Retirer les drapeaux qu'un arrêt aurait laissés, avant toute autre chose.
2. Parcourir la boîte en `EXAMINE` et trier. Beaucoup plus de messages que l'aperçu confirmé (la moitié en plus, 100 au moins) : tout s'arrête jusqu'à une nouvelle confirmation.
3. Par lots de 50, du plus vieux au plus récent, 2 000 par passage : relire l'archive et la sauvegarde, `SELECT`, comparer l'UIDVALIDITY, relire taille, date, drapeaux et Message-ID, écrire l'intention en base, `UID STORE +FLAGS.SILENT (\Deleted)`, `UID EXPUNGE` de ces seuls UID, vérifier qu'ils sont partis, inscrire.

Ni `EXPUNGE` seul, ni `CLOSE`. Expunge refusé : les drapeaux sont retirés. Connexion coupée : une nouvelle connexion constate ce qui est parti et retire le reste, au besoin au passage suivant ou après un redémarrage.

Une panne (serveur injoignable, sauvegarde illisible) fait échouer le passage, avec une alerte, et il est retenté. Une **incohérence** (UIDVALIDITY changée, réponse incomprise, message marqué par un autre effacé en même temps que les nôtres) le suspend jusqu'à un nouvel aperçu. Changer le serveur ou l'identifiant du compte, et restaurer une sauvegarde, aussi.

Couper : le bouton du compte, la pause de l'archive ou du compte, ou l'interrupteur d'instance (`mailbox_cleanup`). Relu avant chaque commande qui écrit ; nos drapeaux sont retirés même une fois coupé.

## Traces

Journal : `cleanup_enabled`, `_changed`, `_confirmed`, `_disabled`, `_held`, `_removed` (compte, dossiers par numéro, UIDVALIDITY, UID et empreintes), `_unknown`. L'archive montre la date de suppression sur chaque message. L'archive devient alors la seule copie : supprimer l'archive, le compte ou le client, ou raccourcir la rétention, est refusé (`only_copies`) tant que la personne n'a pas accepté ce nombre.

Si le client supprime aussi les vieux mails de son archive (`docs/vieux-mails.md`), un mail retiré du serveur finit par disparaître partout. L'aperçu de cette option compte ces mails à part (`only_copies`). Un mail en cours de suppression du serveur n'est jamais supprimé de l'archive.

## Où est le code

`crates/imap/src/cleanup.rs` est le seul endroit qui sait écrire sur un serveur mail : le permis d'écriture ne se construit que là, la connexion de synchronisation refuse toute commande hors de sa liste, et un essai parcourt les sources (`nothing_else_in_the_project_can_write_to_a_mail_server`).

## Limites

- Entre notre `\Deleted` et l'expunge (un aller-retour), un autre client peut déplacer le message, qui garde alors le drapeau dans son nouveau dossier, ou lancer un `EXPUNGE` qui l'efface avant nous. Il est archivé et sauvegardé dans les deux cas.
- Un message marqué `\Deleted` par un autre et effacé par lui pendant notre expunge ressemble à un serveur qui efface trop large : le nettoyage est suspendu pour rien, sans perte.
- Dossier renommé ou renuméroté entre une coupure et la reprise : nos drapeaux ne sont plus joignables. Dit par une alerte, les messages comptent comme « peut-être supprimés ».
- Restaurer une sauvegarde d'avant l'activation : l'instance ne sait pas ce qui a été supprimé depuis, le journal d'origine le sait.
- Un serveur qui annonce une taille fausse garde tout (raison `size`).
- Gmail : un expunge retire le libellé, le message reste dans « Tous les messages » selon le réglage du compte.
- La place n'est rendue que selon le serveur (Dovecot `mdbox` attend sa purge, Exchange garde une corbeille cachée).
