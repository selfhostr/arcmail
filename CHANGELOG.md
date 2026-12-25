# Changelog

## 0.1.1 (2026-12-25)

**Security release: update as soon as possible.** With 0.1.0, one message prepared by any sender can restart the server in a loop. Read "When updating" first.

### Security
- **Critical.** A small message with very many attachments could exhaust the memory and restart the server in a loop, for every client. Any sender could trigger it; no mail was lost. Indexing now reads no more attachments and text than the search index keeps.
- **High.** A message with an unbounded number of recipients could exhaust the memory and restart the server, for every client, and again when its folder was opened. Any sender could trigger it. Recipients, their length and header lines are now capped; the original message is unchanged.
- **High.** Messages built to be costly could exhaust the memory when a folder was listed or searched, or when they were indexed again after a restore, and could hold up archiving for every client during a search. Any sender could prepare them. Lists, search results and excerpts are now bounded, archiving and search no longer share their threads, and memory is reserved before messages are rebuilt.
- **High.** One small message could occupy text extraction for hours. Extraction time per message is now limited, messages take turns, and attachments given up are listed with the other extraction failures.
- A PDF that may contain a script is no longer previewed without asking. In Chromium, the script ran as soon as the preview opened.
- In Firefox, over plain HTTP, printing a message or hovering a link let the sender's name server know. Neither does any more.
- **High.** A mail server chosen by a client administrator, or a compromised one, could stop the whole instance, for every client. What a mail server may send is now capped.
- **High, clean-up only.** The clean-up of a mailbox also emptied public folders and folders shared by other people. It now touches only folders that belong to the person (`NAMESPACE`, access rights, usual names) and lists the others in the preview. They are still archived.
- **Closed by default: internal addresses.** Without a setting, arcmail now connects only to public addresses, for IMAP and for the timestamp service. See "When updating".
- The limit on connection tests also covers synchronizations of a mailbox that never connected with its current settings.
- The journal of each client now records rights given, changed or removed, passwords replaced by someone else, accounts disabled or deleted, API tokens and successful sign-ins.
- ammonia 4.2.7 (RUSTSEC-2026-0716). arcmail was not affected: the tags involved were already refused.
- Dependencies updated, including Node 26 and Babel 8 to build the web interfaces.
- Nightly checks of dependencies and of the published image, CodeQL, locked NuGet packages.
- After a full restore, all sessions are closed, API tokens are suspended and every user who can sign in is listed, until an instance administrator reviews them (Server screen, or `arcmail backup access`).
- What is deleted now leaves the database file, not only the archive (SQLite may keep fragments of a few bytes, see `docs/meta.md`). Text left behind by earlier deletions is wiped once, in the background, by the first integrity check after the update. New backups no longer contain it; older ones do until they expire.
- `arcmail key rotate` changes the master key while the server is stopped. Keep the old recovery key for as long as you keep older backups.
- `verify` reports a deleted or replaced timestamp token.
- Links and special files in the backup folder are never followed, and only sealed manifests are trusted.
- `arcmail key rotate` shows the new recovery key as soon as it is in use. On a nearly full disk it used to report a failure although the key had changed, and never showed the new one. Free space, and a `master.key` that cannot be replaced (mounted on its own), are now checked first.
- Backup manifests are bounded in size and number of entries, so that a forged one can no longer exhaust the memory.
- Documented: content hashes in the databases are unkeyed. Whoever reads a backup can tell whether a file they already have is archived. Encrypt the backup disk.
- **The image has no shell, no package manager and no system tools**, and the compose file mounts it read-only. See "When updating".
- The server forbids its own memory dumps, which would contain the keys, even when the container is started without `ulimits`.
- New passwords need at least 12 characters (it was 10). Existing passwords keep working.
- The administration proposes API tokens that expire in one year. "Never" is still a choice.
- Outlook add-in 0.2.4 and Thunderbird extension 0.1.3: an address typed without `http://` or `https://` is now `https://`. Plain `http://` still works when written, with a visible warning.

### Backups
- Shared pack copies are read again in turn, all of them at least once per check period. A damaged copy is rebuilt from the original and reported in the Server screen.
- `backup restore --accept-damage` (and `refused restore --accept-damage`) restores everything that is still sound from a damaged backup, and lists the messages affected.
- A folder that was used before and is now empty (disk not mounted) is no longer treated as a new one: backups stop with an alert until the disk is back or an administrator decides. An empty folder never proves that a client has no copy.
- A restored instance does not write to the backup folder of the original until an administrator confirms (Server screen, or `arcmail backup resume`).
- One verdict for a backup that is made, checked or restored, the same in the command line, the API and the web interface. "Fidèle" and exit code 0 now mean that nothing is missing compared with the latest backup. A lost journal, a client taken from an earlier copy or an incomplete `backup run --data-dir` used to exit with 0; they now exit with 7.
- `backup restore` no longer falls back to an older backup when the latest one cannot be read. It names both and waits for `--snapshot`. When an older backup is chosen, the output says how much older it is and how many messages are missing.
- The files that belong to a single backup (databases, journals, open packs) are read again in turn too. A backup that rots on its disk is named.
- A network share that stops responding no longer holds up the server status.

### When updating
- **No shell in the container any more.** `docker compose exec arcmail cat /data/setup-token` becomes `docker compose exec arcmail arcmail setup-token`. A restore no longer goes through `--entrypoint sh`: pipe the recovery key to `backup restore /backups /data --key-stdin --install-key --yes`. Scripts that ran `sh`, `cat` or `ls` in the container must mount the volume in another one.
- Add `read_only`, `tmpfs` and `ulimits` to your compose file (see Quick Setup). With a read-only container, `docker compose cp` can no longer put files in or take them out: mount a folder in a one-off container, or use the web interface.
- The command line session is kept in memory: sign in again after a restart of a read-only container.
- Add-ins: a server address set by policy without a scheme (`arcmail:8484`) now means `https://`. Write `http://arcmail:8484` if the server has no TLS.
- **A mail server on a private address (10.x, 172.16-31.x, 192.168.x, localhost…) stops synchronizing until an instance administrator adds it** in Settings, "Réseaux autorisés", or with `arcmail settings set --imap-network 192.168.1.20/32`. The mailbox says so. A list that is not empty closes everything else: add `0.0.0.0/0` and `::/0` to keep public servers. A list you had already filled works as before, except that a network that also contains public addresses no longer opens private ones. The same goes for a timestamp service on a private address.
- Clean-up: each message is now downloaded once more before it is deleted, and some folders may stop being cleaned, when nothing proves they belong to the person. The preview names them. If the server announces its namespaces but the answer cannot be read, only the inbox is cleaned.
- The first integrity check after the update also wipes what earlier deletions left in the databases: a few seconds for a small server, several minutes at tens of gigabytes, without stopping anything.
- Restoring an instance now takes two more steps before it is back to normal: review the accesses, then let backups resume. Both are listed on the Server screen.

### Fixed
- Thunderbird extension: the toolbar icon was nearly black on a dark theme.
- Clean-up: each message is read again on the mail server and compared with the archive just before it is deleted. A first reading damaged by the server, with the right size, could have cost the original. A message the server returns with null bytes is never deleted.
- A mail server put back to a backup hands out numbers arcmail has already seen. The messages received afterwards were skipped, for good, while the synchronization reported success. The folder is now read again without downloading what is already archived, both the old and the new message are kept, and an alert says so for a week.
- A mailbox moved to another server or user name no longer skips the beginning of the new mailbox when both use the same numbering.
- A message the server returns with null bytes is requested again. If it stays that way, it is archived as received, reported, and requested once a day: a sound version is added when one appears. When the clean-up finds that the server and the archive hold different contents, both are now archived and an administrator is told.
- Clean-up: a public folder the server does not announce, inside the prefix of the person's own folders, was emptied like the others. Usual names of shared folders are now set aside there too.
- Clean-up: a backup whose databases differ from its manifest no longer counts as proof. It could not have been restored.
- Clean-up: when a mailbox is set up in several accounts of a client, all of them must have archived a message before it is deleted.
- Deletion of old mail from the archive: once the option is turned off or lengthened, or the archive is put on hold, messages still on the mail server are archived again.
- A mail server announcing too low a `UIDNEXT` made arcmail skip messages while reporting success. Shortened messages could also go unnoticed.
- Slow mail servers, or very large first copies, no longer hold back the other clients of the instance.
- A successful connection test unblocks a mailbox whose password had been refused.
- A document first received labelled as an image could not be found by its text afterwards.
- A power cut during the very first batch of a pack no longer raises a critical alert when nothing was lost.

### Changed
- When nothing is new, a mailbox is checked over one connection and a few round trips instead of three connections and one round trip per folder. Every folder is still opened once a day.

### Performance
- Deleting an archive that holds messages with very many attachments no longer blocks new mail.
- Opening a message reserves memory from its size instead of the largest allowed one, so small messages are read many at a time.
- Search excerpts are built from the message body alone, attachments are no longer rebuilt, and the web interface loads results 50 at a time.
- The list of all mail of a client no longer slows down with the number of archives.
- Exports are written straight into the ZIP, without a file tree on disk. An export that fails, is cancelled or cannot read its message list leaves no ZIP.
- The web interfaces are served precompressed (Brotli and gzip). API responses are deliberately left uncompressed.

## 0.1.0 (2026-12-23)

First public version. Alpha: try it next to what you use today, not in its place.

### Archive
- Read-only copy of IMAP mailboxes, with several archives per mailbox and several separate clients per server.
- Every message comes back byte for byte. Contents are deduplicated per client, compressed and encrypted, with one key per client.
- Full-text search, attachments included (PDF, Office, OpenDocument, ZIP, attached messages).
- Import of EML, MBOX and Maildir, export to EML, MBOX and Maildir with a manifest. Migration from a MailStore export.

### Mail server clean-up
- Per mailbox, off by default: messages older than the period you choose are removed from the mail server once they are archived and backed up, after a preview.

### Control
- Two web interfaces, one to read and one to administer, on two ports, plus a REST API and a command line.
- Roles, API tokens and two-factor authentication.
- Retention per client, legal holds, deletion of an archive or a mailbox by typing its name.
- Chained operation journal, daily seals, periodic integrity checks, daily backups and verified restore.

### Add-ins
- Classic Outlook on Windows 0.2.3 and Thunderbird 0.1.2: search the archive, open a message, put it back in a folder.
