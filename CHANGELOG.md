# Changelog

## Unreleased

### Security
- ammonia 4.2.7 (RUSTSEC-2026-0716). arcmail was not affected: the tags involved were already refused.
- Nightly checks of dependencies and of the published image, CodeQL, locked NuGet packages.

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
