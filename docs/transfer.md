# arcmail-transfer : import et export

## Import

| Source | Dossiers | Drapeaux | Référence (avant `#b3=`) |
|---|---|---|---|
| Arbre `.eml` (les `.mbox` qu'il contient sont lus aussi) | arborescence ; `.eml` à la racine dans `Import` | aucun | chemin relatif |
| Maildir, Maildir++ | UTF-7 modifié ; racine dans `INBOX` | nom du fichier, `dovecot-keywords` | dossier + nom stable (sans `cur`/`new` ni drapeaux) |
| MBOX, fichier ou dossier Thunderbird | `Nom` et `Nom.sbd/` | `Status`, `X-Status`, `X-Mozilla-Status`, `X-Mozilla-Keys`, `X-Gmail-Labels` | chemin `@` position de la ligne `From ` |

- **Rien n'est corrigé.** La référence finit par une empreinte du contenu : relancer ne crée aucun doublon, et un autre message au même chemin n'est jamais pris pour « déjà présent ».
- **Date de réception** : Received lisible le plus haut, sinon rien. Options : date du fichier (EML, Maildir), date de la ligne `From ` (MBOX).
- **Liens symboliques** jamais suivis. Noms non UTF-8 lus en Windows-1252 et signalés.
- **Reprise** : `ImportReport.resume` (n'avance plus après un échec) à repasser dans `ImportOptions.resume`. Sans elle, tout est relu et rien n'est dupliqué. Compacter un mbox change les positions : les présences sont alors ajoutées à nouveau (contenu dédupliqué).
- **Rapport borné** : 100 000 éléments par liste (`failures`, `ignored`, `warnings`), puis une dernière ligne « et N autres ». Quelques Mo de messages vides compressés en donnaient des centaines de millions.
- **Annulation** : le lot en cours de constitution est envoyé, puis le rapport revient avec `cancelled`.

### MBOX

- Séparateur : ligne `From ` après une ligne vide avec une date ou suivie d'un en-tête ; sans ligne vide, il faut les deux.
- `>From ` d'un mbox d'origine inconnue : **laissé tel quel par défaut** (`Unescape::AsIs`). Retirer un `>` à tort détruit l'original, le garder reste réparable. Le rapport compte ces lignes (`escaped_lines_kept`). `--mbox-variant mboxo|mboxrd` (API : `mbox_variant`) si la variante est connue (Google Takeout et Dovecot écrivent en principe du mboxrd : vérifier sur un échantillon). Relancer avec une autre variante ajoute les messages changés à côté des premiers.
- Les messages de notre export se reconnaissent à leur ligne `From ` (voir Export) : toujours lus en mboxrd, sans suivre leur `Content-Length`, même dans un fichier seul et sans manifeste.
- `Content-Length` suivi seulement s'il tombe exactement sur un séparateur (mêmes règles) ou la fin du fichier : l'expéditeur le choisit, il ne doit rien pouvoir couper. S'il recouvre un autre début de message (permis dans un mboxcl2, ou message avalé), un avertissement donne la position.
- Octets avant le premier `From ` : signalés en échec. Fichier sans `From ` : ignoré et listé. Dernier message sans saut de ligne : importé, signalé « peut-être tronqué ». Une coupure sur une fin de ligne est indétectable.
- Les messages marqués supprimés (non compactés) sont importés avec `\Deleted`.

## Lots ZIP

Format d'envoi de la ligne de commande et de réimport d'un export. Un ZIP plutôt qu'un format maison : c'est déjà celui de l'export, l'utilisateur peut en fabriquer un, et chaque entrée porte son empreinte. Contrepartie : l'annuaire est à la fin, le serveur reçoit donc tout le lot avant d'importer (un lot coupé n'importe rien).

- La référence d'un message est son chemin dans le ZIP, comme dans le dossier : envoi par lots et import direct se reconnaissent, quel que soit le découpage.
- La ligne de commande fait des lots de 1000 fichiers ou 64 Mio au plus (un fichier plus gros part seul), dans un fichier temporaire anonyme, avec les noms des dossiers du manifeste. Un fichier illisible est listé en échec, les autres partent. Après une coupure, relancer la même commande.
- Forme reconnue au contenu : Maildir (`cur` avec `new` ou `tmp`), sinon arbre `.eml` et `.mbox`.
- Bornes à l'extraction : octets réellement décompressés (limite d'envoi du serveur), un million d'entrées et autant de dossiers, 256 octets de nom par entrée en moyenne, profondeur et longueur des noms, place et nombre de fichiers libres ; fichiers en 0600, liens non suivis. Une entrée abîmée, en double ou au chemin refusé figure dans `failures`, de même qu'un annuaire plus long qu'annoncé (outil sans ZIP64 au-delà de 65 535 fichiers).
- L'annuaire est lu entrée par entrée (`zip::unstable`, version figée) : le charger en entier laissait un seul envoi épuiser la mémoire du serveur. Contrepartie : un ZIP précédé d'autres données (auto-extractible) est refusé.
- Noms de dossiers repris d'un manifeste : 32 Mio au plus, le reste garde le nom des fichiers, avec un avertissement.

## Export

La cible doit être vide. Écriture dans un fichier temporaire puis renommage sans écrasement. Le disque n'est attendu qu'une fois (`syncfs`), avant le manifeste : un `fsync` par fichier portait 3 817 messages de 10 ko de 13 à 178 s. `arcmail-manifest.tsv`, écrit en dernier, liste chaque fichier (taille, BLAKE3), les noms d'origine des dossiers et les messages que la source n'a pas fournis ; `verify_manifest` recontrôle tout. Sans manifeste, l'export est incomplet. Le manifeste prouve la cohérence, pas l'origine : il n'est pas signé.

Par l'API, l'export va directement dans le ZIP, sans arbre de fichiers : le manifeste en est la dernière entrée et l'annuaire s'écrit après lui ; un export qui échoue ou qu'on arrête ne laisse pas de ZIP. Un mbox d'archive ou de dossier est parcouru dossier après dossier pour s'écrire d'un seul tenant ; celui d'une recherche ou d'une sélection passe par un fichier d'attente par dossier. Deflate au niveau par défaut.

- **EML** : `AAAAMMJJ-HHMMSS_sujet_empreinte.eml` (UTC), date du fichier = date de réception.
- **MBOX** : mboxrd, un fichier `Nom.mbox` par dossier. La ligne `From ` porte l'expéditeur `ARCMAIL-MBOXRD`, ou `ARCMAIL-MBOXRD-NOEOL` si le message ne finit pas par un saut de ligne : elle ne fait pas partie du message et suffit à le relire à l'identique. **Drapeaux perdus** (les écrire changerait les octets).
- **Maildir++** : drapeaux dans le nom, 26 mots-clés par dossier au plus. `.` et `/` d'un nom de dossier passent en base64 UTF-7 (lu par notre import ; d'autres serveurs peuvent afficher la forme codée).
- Noms sûrs sous Windows (`%XX`, noms réservés, casse). Le manifeste les rétablit à l'import.

## Migrer depuis MailStore

`arcmail migrate mailstore`, mode d'emploi : [migration-mailstore.md](migration-mailstore.md). Une couche au-dessus de l'import : un lot par dossier, avec un manifeste (noms des dossiers) et le fichier témoin `arcmail-mailstore` à sa racine. Ce témoin, et lui seul, fait lire `X-MailStore-Date` pour un mail sans `Received` ; `mailstore_folder` reprend les noms de `X-MailStore-Folder-UTF7` quand ils concordent avec les dossiers du disque. La référence d'un message est `empreinte du dossier/nom du fichier` : relancer ne double rien.
