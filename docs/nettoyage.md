# Nettoyage de la boîte

Supprime du serveur mail les messages déjà archivés et plus vieux qu'une durée choisie. C'est la seule fonction d'Arcmail qui détruit du courrier sur un serveur mail : dans le doute, elle ne supprime pas et le dit. Désactivée par défaut, compte par compte.

## Activer

Un administrateur du client demande un aperçu (rien n'est écrit sur le serveur), le lit, puis retape l'adresse du compte. L'aperçu vaut une heure et une fois. Changer la durée, les dossiers ou les drapeaux passe par le même chemin. Refusé sans sauvegarde automatique réglée, sans archive active, si le serveur n'a pas UIDPLUS, ou si l'heure est à confirmer.

## Ce qui part

Un message part si **tout** est vrai au moment de le faire (`engine/src/cleanup/rules.rs`, un seul juge pour l'aperçu, le tri et la transaction qui précède la suppression) :

| Règle | Raison affichée sinon |
|---|---|
| dossier à la personne, ni public ni partagé : voir plus bas | `shared` |
| présent dans chaque archive active qui suit ce dossier, celles des autres comptes du client réglés sur la même boîte (même serveur, même identifiant) comprises, même dossier, même UID, même UIDVALIDITY | `not_archived`, `paused`, `ambiguous` |
| relu et déchiffré à l'instant, empreinte bonne | `damaged` |
| taille du serveur, Message-ID et INTERNALDATE égaux à ceux de l'archive, relus juste avant | `size`, `message_id`, `date` |
| relu en entier **sur le serveur** juste avant, mêmes octets que l'archive, sans octet nul (interdit en IMAP, il trahit un fichier mal relu) | `content` |
| relu aussi **dans la sauvegarde** la plus récente, faite après son archivage, sceau vérifié | `not_backed_up` |
| archivé depuis 24 heures au moins | `fresh` |
| INTERNALDATE plus vieille que la durée, à l'heure de confiance ; l'en-tête `Date` ne compte jamais | `recent` |
| ni brouillon, ni drapeau (réglable), ni `\Deleted` posé par un autre | `draft`, `flagged`, `deleted` |
| dossier exclu ni de l'archive, ni par la personne ; aucun échec d'archivage | `excluded`, `failed` |

Un message sans Message-ID, ou qui en a deux, reste toujours. Un UID que le serveur a réutilisé (`docs/imap.md`) en désigne deux dans l'archive : son message reste (`ambiguous`).

Quand le serveur rend autre chose que l'archive (`content`), rien ne dit laquelle des deux versions est la bonne : la synchronisation suivante archive aussi celle du serveur, et l'alerte des mails peut-être abîmés les compte. Un message archivé avec des octets nuls est tenu pour un échec (`failed`) tant qu'une bonne version n'est pas venue.

**Sauvegarde.** Elle ne prouve quelque chose que si elle se restaurerait : `control.sqlite`, qui porte les clés, et la base du client sont comparés au manifeste. À chaque passage jusqu'à 256 Mio ; au-delà, une fois par sauvegarde, tant que ni la taille, ni la date, ni le fichier ne changent.

## À qui est un dossier

`LIST` rend aussi les dossiers publics de l'entreprise et ceux que d'autres partagent. Ils sont archivés comme les autres, mais jamais nettoyés : l'aperçu les nomme (« Dossiers partagés »). Un dossier est à la personne si rien ne permet d'en douter (`imap/src/ownership.rs`) :

1. `INBOX` l'est toujours.
2. Le serveur annonce ses espaces (`NAMESPACE`) : le préfixe le plus long décide. Hors de tout espace annoncé, ou à égalité entre deux, le dossier est écarté. Annonce refusée, double ou illisible : seule `INBOX` se nettoie.
3. Annoncé ou non, rien ne prouve que le serveur a annoncé tous les autres espaces (Dovecot en cache avec `hidden = yes`) : les noms usuels sont écartés aussi, sans tenir compte de la casse (`Public`, `Public Folders`, `Shared`, `Dossiers partagés`, `Öffentliche Ordner`…, `#…`, `~…`), à la racine, sous `INBOX` ou sous le préfixe de la personne. Un dossier personnel qui s'appelle ainsi reste plein : c'est le prix du doute.
4. Le serveur dit nos droits (`MYRIGHTS`) et nous donne celui d'administrer `INBOX` : un dossier où nous ne l'avons pas est écarté. Sinon ses réponses n'apprennent rien et sont ignorées.

**Vérifier sur un vrai MDaemon**, avec un compte qui voit un dossier public où il a le droit « Delete » :

```
openssl s_client -quiet -crlf -connect mail.example.ch:993
a1 LOGIN compte@example.ch motdepasse
a2 NAMESPACE
a3 LIST "" "*"
a4 MYRIGHTS INBOX
a5 MYRIGHTS "Public/Factures"
```

`a2` doit citer, dans ses deux dernières listes, le préfixe de chaque dossier de `a3` qui n'est pas à la personne (réglables dans MDaemon : « Public IMAP folder prefix », « Shared IMAP folder prefix »). Puis demander un aperçu : ces dossiers doivent être nommés sous « Dossiers partagés » et ne rien compter sous « À supprimer ». S'il en manque un, l'ajouter aux dossiers à ne pas toucher et le signaler.

**Ce qui reste.** Un espace partagé que le serveur n'annonce pas, sans droits lisibles, et au nom inhabituel (`Équipe/Plans`) passe pour un dossier de la personne. Rien dans IMAP ne le trahit. L'aperçu nomme chaque dossier qui sera vidé, avec son compte et sa période : un nom qui n'est pas à la personne s'ajoute aux dossiers à ne pas toucher.

## Déroulement d'un passage

1. Retirer les drapeaux qu'un arrêt aurait laissés, avant toute autre chose.
2. Parcourir la boîte en `EXAMINE` et trier. Beaucoup plus de messages que l'aperçu confirmé (la moitié en plus, 100 au moins) : tout s'arrête jusqu'à une nouvelle confirmation.
3. Par lots de 50, du plus vieux au plus récent, 2 000 par passage : relire l'archive et la sauvegarde, `SELECT`, comparer l'UIDVALIDITY, relire taille, date, drapeaux et Message-ID, puis le contenu entier de ceux qui restent en lice et comparer son empreinte, écrire l'intention en base, `UID STORE +FLAGS.SILENT (\Deleted)`, `UID EXPUNGE` de ces seuls UID, vérifier qu'ils sont partis, inscrire.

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
- Un serveur mail sauvegardé pendant cet aller-retour, puis restauré, rend le message avec notre `\Deleted`. Il est archivé et sauvegardé.
- Dossier renommé ou renuméroté entre une coupure et la reprise : nos drapeaux ne sont plus joignables. Dit par une alerte, les messages comptent comme « peut-être supprimés ».
- Restaurer une sauvegarde d'avant l'activation : l'instance ne sait pas ce qui a été supprimé depuis, le journal d'origine le sait.
- La même boîte réglée sous deux identifiants (alias, avec et sans domaine) ou deux noms de serveur passe pour deux boîtes, et chez deux clients différents aussi : chacune n'attend que ses propres archives.
- Un serveur qui annonce une taille fausse garde tout (raison `size`), de même qu'un serveur qui ne rend pas deux fois les mêmes octets (`content`).
- Chaque message supprimé est téléchargé une seconde fois, un groupe de 8 Mio à la fois. Écarté pour son contenu, il n'est retenté qu'après une nouvelle sauvegarde.
- Gmail : un expunge retire le libellé, le message reste dans « Tous les messages » selon le réglage du compte.
- La place n'est rendue que selon le serveur (Dovecot `mdbox` attend sa purge, Exchange garde une corbeille cachée).
