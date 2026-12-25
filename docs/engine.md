# arcmail-engine : le moteur

Assemble les autres crates. Un `Engine` par dossier de données (`engine.lock`, erreur `DataDirLocked`), un `TenantHandle` par client ouvert. Tout est bloquant sauf ce qui est marqué `async` : depuis un serveur, passer par `spawn_blocking`.

## Écriture d'un lot, et ce qui reste après une coupure

| Étape | Coupure juste après |
|---|---|
| 1. Empreintes, `split` + `inspect`, `join` comparé aux octets reçus (sinon message stocké tel quel) | rien n'est écrit |
| 2. Pack créé, puis inscrit en base **vide** | fichier vide inconnu : effacé à l'ouverture |
| 3. Contenus nouveaux ajoutés, `flush` (fsync) | octets en trop dans le pack ouvert : relus, réécrits et réutilisés au lot suivant |
| 4. Transaction `ingest_batch` : positions, messages, point de reprise, échecs, événement, file d'index | **le lot est archivé**, ses files repartiront |
| 4 bis. Coupure pendant le premier lot d'un pack, un bloc du milieu jamais écrit | rien n'en est cité : le pack est écarté, le lot rejoué |
| 5. Pack plein : scellé, puis inscrit scellé | fichier scellé, base non : inscrit à la reprise |
| 6. Journal : ligne avec `op`, fsync, puis acquittement | dernier `op` du journal relu : rien n'est livré deux fois |
| 7. Index : validation, pièces à extraire notées, puis acquittement | lot réindexé, sans effet |
| 8. Extraction : essai compté, sous-processus, texte rangé, état en base (redemande l'index) | refaite ; abandon visible après 3 essais |

Avant 4, rien n'est annoncé et la source renverra le lot. Une erreur d'écriture abandonne le pack jusqu'au redémarrage ; le lot suivant en ouvre un autre.

**Suppression** : contrôle, marque et événement en une transaction, l'archive a disparu. Puis pas de purge (`purge_batch` présences par transaction) ; à la fin, packs ouverts scellés, packs morts effacés : fichier, puis ligne. Coupure entre les deux : ligne retirée à l'ouverture. Mesuré sur 100 000 messages (pas de 500, disque de la machine de build, machine partagée) : disparition 15 ms, purge de la base et des packs 55 s, 80 s avec l'index. **Compte** : une tâche ouverte, puis le compte et toutes ses archives marqués en une transaction, ou rien, puis ses droits retirés dans la base de control ; la tâche encore ouverte fait finir ce retrait à l'ouverture. **Client** : plus aucune opération, contrôle, clé détruite (irréversible), dossier effacé, sinon au démarrage suivant.

**Ouverture** : packs comparés à la base. Absent mais cité, ou abîmé : alerte critique ; plus aucun mail neuf ne s'appuie sur ses contenus, et ils sont réécrits si la source les renvoie. Inconnu : effacé s'il est vide, ou si chacun de ses contenus vient d'être relu ailleurs ; sinon alerte et on n'y touche pas. Base ou dossier d'un client absent ou vide (volume non monté, par exemple) : client refusé (`TenantUnavailable`), jamais recréé vide ; le remettre ou l'abandonner : [entretien.md](entretien.md#client-refusé). Seule exception, une création coupée par un arrêt : `creating.json`, dans le dossier de données, la désigne, et l'ouverture suivante la termine. Scellé en base mais sans fin valide, d'une autre taille ou d'une autre empreinte (ancienne version remise en place) : alerte critique. Index abîmé : refait en fond, par pas, quand la file est vide ; un arrêt reprend où il en était.

## Verrous (toujours dans cet ordre)

0. `creating` : une création de client à la fois, avant d'ouvrir le client. `backing_up` : une sauvegarde, une restauration de client ou un abandon à la fois, avant d'ouvrir le client aussi.
1. `closed` (lecture par opération, écriture pour fermer ou supprimer le client) ; jamais imbriqué.
2. `managing` : gels, rétention, comptes, création d'archive, suppression et pas de purge.
3. `Slot` d'une archive : de la première écriture du lot à la fin de sa transaction, et pendant l'effacement d'un de ses packs. Deux archives écrivent donc en parallèle. Seule la suppression d'un compte en tient plusieurs, sous `managing`.
4. `files` : partagé pour lire un pack, exclusif pour effacer un fichier.

Entre archives, c'est la transaction qui tranche : un contenu ou un message cru présent mais purgé entre-temps donne `MissingBlob` ou `MissingMessage`, il est écrit et le lot rejoué (6 essais ; après 3, tout est réécrit). Deux synchros qui reçoivent la même pièce peuvent l'écrire deux fois : une seule est citée, l'autre est de la place morte.

## API

`Engine` : `open(&Path, MasterKeySource, EngineConfig)`, `start()` (dans tokio : files, purge, planificateur), `async shutdown()`, `control() -> &Control` (connexion, utilisateurs, réglages), `alerts(&Access)`, `create_tenant(&Access, &str) -> TenantId`, `tenant(&Access, TenantId) -> TenantHandle`, `delete_tenant(&Access, TenantId)`. Client refusé : `restore_tenant(&Access, TenantId, &Path, Option<&str>) -> TenantRestoreReport`, `tenant_loss(&Access, TenantId) -> TenantLoss`, `abandon_tenant(&Access, TenantId, &str) -> AbandonedTenant`, `abandoned_tenants(&Access)`.

`TenantHandle`, chaque méthode commence par `&Access` et rend `Result<_, EngineError>` :

- Comptes : `create_account(&AccountSettings, Option<&Secret>) -> AccountId`, `update_account(id, &AccountSettings, Option<&Secret>)` (`None` garde le mot de passe, refusé si le serveur ou l'identifiant change), `accounts()`, `account(id) -> AccountView`, `async test_account(id) -> ConnectionInfo`, `account_deletion_check(id) -> DeletionCheck`, `delete_account(id)`.
- Archives : `create_archive(AccountId, &NewArchive) -> ArchiveId`, `update_archive(id, &NewArchive)`, `set_archive_paused(id, bool)`, `archives(Option<AccountId>)`, `archive(id)`, `folders(id)`, `deletion_check(id) -> DeletionCheck`, `delete_archive(id)`.
- Lecture : `list(&ListScope, Option<Cursor>, u32) -> Page<MessageSummary>`, `message(id) -> MessageView`, `raw_message(id) -> Vec<u8>`, `body_text(id) -> String`, `attachment(id, ordinal) -> Attachment`, `search(&SearchRequest) -> SearchPage` (`complete` faux : index en retard, à afficher).
- Synchronisation : `sync_now(ArchiveId) -> SyncTicket` (`async wait()`), `cancel_sync(id) -> bool`, `sync_status(id) -> SyncStatus`, `sync_runs(id, before, limit)`.
- Nettoyage de la boîte (`docs/nettoyage.md`) : `cleanup_status(id)`, `preview_cleanup(id, &CleanupRules) -> CleanupTicket` (`async wait()`), `enable_cleanup(id, aperçu, adresse)`, `disable_cleanup(id) -> bool`, `run_cleanup(id) -> CleanupTicket`, `cleanup_runs(id, limit)`. Un seul aperçu ou passage à la fois par compte (`CleanupRunning`), deux pour toute l'instance.
- Vieux mails (`docs/vieux-mails.md`) : `expiry_status()`, `preview_expiry(années) -> ExpiryPreview`, `enable_expiry(aperçu, nom du client)`, `disable_expiry() -> bool`, `expiry_runs(limit)`. Un pas de `Chore::Purge` après l'autre, une fois la purge vide. `check_import(archive, accepté)` et `import` rendent `ExpiryActive(années)` tant que `ImportOptions.accept_expiry` est faux.
- Supprimer sans lire : l'administrateur de l'instance, même sans rôle chez le client, supprime archives et comptes, pose et lève les gels, règle la rétention et les vieux mails. Il nomme ce qu'il supprime par `account_directory()`, `archive_name(id)` et `account_name(id)` ; tout ce qui lit le courrier lui reste fermé.
- Dernières copies : `delete_archive`, `delete_account`, `set_retention_policy` (pour raccourcir) et `Engine::delete_tenant` rendent `OnlyCopies(n)` si `n` messages n'existent plus que là ; les variantes `…_confirmed` prennent le nombre accepté, inscrit au journal.
- Conformité : `retention_policy()`, `set_retention_policy(RetentionPolicy)`, `add_hold(HoldTarget, &str) -> i64`, `release_hold(i64)`, `holds()`, `read_journal(range, &Filter, limit)`, `verify_journal()`.
- Suivi : `stats()`, `account_stats(id)`, `archive_stats(id)`, `failures(archive, before, limit)`, `retry_failure(archive, id)`, `extraction_failures(after, limit)`, `jobs(before, limit)`, `alerts()`, `acknowledge_size_mismatches(archive, seen)`, `backlog()`, `check_integrity()`, `run_pending()`.
- Transfert : `sink() -> TenantSink`, `async import(archive, &Path, TransferFormat, &ImportOptions, &CancelFlag, progress)`, `export(&ExportRequest, &Path, &CancelFlag)`, `export_zip` (même chose droit dans un ZIP, effacé s'il échoue). Les chemins ne doivent jamais venir du réseau. Exporter une recherche exige un index complet, sinon `IndexIncomplete` ; s'il est refait en cours d'export, celui-ci s'arrête et son rapport le dit (`export_zip` rend alors une erreur et aucun ZIP, comme pour toute liste illisible en route).

Erreurs à traduire : `NotFound` (absent, supprimé **ou interdit**, indiscernables), `Forbidden` (client visible, rôle insuffisant), `Retained(check)`, `LegalHold`, `OnlyCopies(n)`, `CleanupRunning`, `ExpiryActive(années)`, `ClockUnconfirmed` et `RulesUnconfirmed`, `Conflict`, `Invalid`, `IndexIncomplete`, `SyncAlreadyRunning`, `SyncBlocked`, `DiskFull`, `Damaged` ; le reste est interne. L'exécutable doit commencer par `if argv[1] == arcmail_extract::WORKER_ARG { return arcmail_extract::run_worker() }`.

Un chemin du serveur n'est rendu qu'à l'administrateur de l'instance : pour les autres, `alerts`, `jobs`, `sync_status`, `sync_runs` et l'état de l'entretien le remplacent par « chemin masqué ».

`Access::local_operator()` est réservé à la ligne de commande et au moteur : jamais pour une requête venue du réseau.

## Décisions et limites

- Un message IMAP refusé est retenté à chaque passage, puis clos après 5 essais, même s'il a disparu du serveur : il reste listé par `failures` (`permanent`). Il ne fait pas échouer la synchronisation, qui le compte.
- Un mail archivé à une autre taille que celle annoncée par le serveur, avec des octets nuls, ou que le serveur rend ensuite autrement, est compté dans sa synchronisation (`SyncCounters.size_mismatches`) et dans l'alerte `SizeMismatch` de l'archive. Écrit en base dès le lot archivé, car il ne sera plus relu. L'alerte reste, même après un arrêt, jusqu'à `acknowledge_size_mismatches` avec le nombre affiché : ceux arrivés entre-temps donnent `Conflict`. Seul un arrêt entre l'écriture du lot et celle du compte laisse l'écart aux seuls logs.
- Un fichier d'import illisible est un échec sans dossier (`Failure.folder` vide). Il se referme quand un import complet finit par lire ce chemin.
- Après une purge, l'index est réécrit jusqu'à ce que ses anciens segments aient quitté le disque : une fusion de fond de Tantivy peut les tenir encore. Au bout de cinq minutes, alerte.
- Après une erreur d'écriture de l'index : fermé, rouvert à son dernier état validé, et la file rejoue la suite.
- Identifiants refusés : le compte entier est bloqué, y compris après redémarrage, jusqu'à ce que ses réglages de connexion changent ou qu'un essai de connexion réussisse. Une synchro à la fois par compte.
- Places de synchronisation (`max_concurrent_syncs`) : seul client de l'instance, il les a toutes. À plusieurs, un client en laisse toujours une aux autres, et n'en garde que la moitié dès qu'un autre attend. Deux clients aux très grosses premières copies peuvent donc encore faire attendre un troisième. Nettoyage : deux places, une au plus par client, rendues au bout d'une demi-heure.
- Essais de connexion (`probes.rs`) : 10 par minute et 60 par heure et par client (`TooManyTries`). Comptent les essais demandés, et toute connexion ratée d'un compte qui n'a encore jamais marché avec ses réglages : synchronisation (échec `postponed`), aperçu, nettoyage. Un compte qui a marché n'est jamais retenu, même en panne.
- `texts.sqlite` garde le texte des pièces, compressé et chiffré : l'index n'en garde pas, et chaque réindexation veut le document complet. Le résultat est rangé par empreinte, mais une image, un son ou une vidéo n'en laisse pas : les mêmes octets arrivés ensuite sous leur vrai nom sont lus. Une pièce qu'une version d'avant a écartée ainsi reste introuvable par son texte jusqu'à ce que l'index soit refait : serveur arrêté, effacer `tenants/<client>/index`. Reconstructible : d'une autre version ou d'une autre structure, il est refait avec un avertissement, puis tout est réindexé.
- Les trois essais d'une pièce ne comptent que ce qui vient d'elle ou d'un arrêt du processus : une erreur d'écriture (disque plein, base occupée) les rend, sinon elle serait abandonnée alors que l'index se dit complet.
- Les consultations sont comptées par auteur et par archive en mémoire, puis mises en file toutes les 5 minutes : un arrêt brutal perd au plus cet intervalle. Exports, imports et refus passent aussitôt par la file durable.
- Un refus de suppression répété à l'identique (auteur, cible, raison) n'écrit que sa première ligne. Les suivants sont comptés en mémoire et donnent une ligne `…_repeated` par intervalle, avec `count`, `since` et `until`. L'arrêt normal les écrit ; un arrêt brutal perd le compte du dernier intervalle, jamais la première ligne.
- Un sous-processus partage les verrous de fichiers du moteur entre `fork` et `exec`. Les verrous du dossier de données et du dossier de sauvegarde sont donc rendus explicitement, et le journal, les packs et l'index, rouverts dans le même processus, insistent jusqu'à 5 s (`locks.rs`).
- Heure de confiance (voir meta) : comparée à l'ouverture, toutes les demi-heures par la boucle d'entretien, avant chaque contrôle de suppression, et avant de dater une entrée du journal si la dernière comparaison a plus d'une minute. Le journal est daté et scellé avec elle. Un écart lève `ClockUnconfirmed`. Une suppression que l'horloge seule empêche rend `EngineError::ClockUnconfirmed`, pas `Retained`. L'administrateur de l'instance lit l'heure (`clock`), puis la confirme telle qu'il l'a lue (`accept_clock`) ; c'est par client et au journal (`clock_accepted`, `clock_dates_corrected`). Après une correction de dates, l'index garde l'ancienne pour les messages sans date de réception, jusqu'à leur prochaine indexation.
- Un export relit les droits (`Control::reread`) à chaque page, au plus une fois par seconde au milieu d'une page, et avant de réussir. Droits réduits (`Access::covers`) : `Forbidden` ; illisibles : l'erreur de la base. L'export entier est alors en échec. Une session fermée sans perte de droits ne se voit pas ici : l'API la contrôle.
- Alertes en mémoire : l'ouverture refait les contrôles qui les lèvent. Les erreurs passagères disparaissent au premier succès.
- Messages téléchargés et pas encore archivés : `sync_memory` (256 Mo) pour toutes les synchronisations, plus un seul lot en dépassement. Par compte, 128 Mo au plus.
- Un lot est gardé en mémoire ; `ingest_bytes` borne le total, comptez quatre fois plus au pire.
- Extraction par lots de 32 pièces au plus, 5 s au plus : les textes d'un lot, leurs états en base et leur sortie de file tiennent chacun en une transaction, l'attente du disque dominait. Une pièce déjà essayée passe seule. Les messages qui n’attendent que leur texte sont réindexés par lots entiers, ou au bout de dix secondes.
- Un expéditeur choisit ce que coûte son mail. Bornes, toutes prises avant de lire :
  - reconstruire un message prend deux fois sa taille dans une réserve commune (`room.rs`) : 512 Mio pour l'index et l'extraction, 256 pour les recherches ;
  - 8 fils de calcul au plus quel que soit le nombre de cœurs, et autant à part pour les recherches ;
  - extraction : 500 pièces par message, lues en une fois, 2 minutes par message (`message_extract_time`). Au-delà la pièce est en échec, « temps d'extraction de ce message dépassé », et n'est reprise que si elle arrive dans un autre message. Un message qui a pris un pas entier attend que les autres soient passés ;
  - recherche : le texte de pièces que l'index a retenu (1 Mio par résultat, 128 Mio en tout), chaque pièce une fois, et 10 s. Passé ce temps les résultats restent, sans extrait. La recherche dans l'index, elle, ne s'interrompt pas : 8 ms par mail de 512 Kio fait d'un seul mot, pour une expression de 32 fois ce mot.
- Mémoire : un seul client indexe à la fois ; les corps gardés pour l'index ont un budget commun ; les caches des bases d'un client qui n'importe pas sont rendus à chaque tour du planificateur ; les empreintes d'un gros import passent sur disque. Le cache de blocs (256 Mo) est commun à tous les clients.
- Accroches pour l'entretien : `EngineConfig::journal_setup` (ancres redonnées à chaque ouverture), `Tenant::packs`, `Chore`. Une réécriture doit inscrire son nouveau pack dans la même transaction `relocate` que ses déplacements : un pack scellé sans contenu est effacé.
