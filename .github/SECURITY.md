# Security policy

arcmail holds the mail of whole organizations and the IMAP passwords used to copy it. We take reports about it seriously.

## Supported versions

| Version | Supported |
|---|---|
| Latest tagged release (`latest` image) | Yes |
| Older tags | No, upgrade |

## Reporting a vulnerability

**Please do not open a public issue for a security problem.**

Report it privately through GitHub's private vulnerability reporting: open the repository's **Security** tab, then **Report a vulnerability** (<https://github.com/selfhostr/arcmail/security/advisories/new>).

Include what you can of: the affected component, steps to reproduce or a proof of concept, the impact as you understand it, and the version you tested. Never attach real mail.

This is a volunteer-maintained project; there is no bug bounty. The advisory stays private until a fix is released, and reporters are credited unless they prefer not to be.

## Scope

In scope: sign-in, sessions, two-factor authentication and API tokens; the separation between clients and between mailboxes; the rendering of hostile messages; imports and attachment extraction; encryption and the operation journal; anything that deletes from an archive or from a mail server; the Outlook and Thunderbird add-ins; the defaults of the image and of `compose.yaml`.

Out of scope: an attacker who already controls the host or holds the master key, and what is documented as a limit: databases and the search index are not encrypted, and arcmail has no TLS of its own.

## Notes for operators

- Both ports speak plain HTTP. Put a reverse proxy with TLS in front, and keep the administration port behind a VPN or an address filter.
- Export the recovery key and store it away from the server and from the backups.
- Put the data and the backups on encrypted disks.
