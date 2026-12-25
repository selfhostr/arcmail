<p align="center">
	<img src="https://img.shields.io/badge/status-alpha-orange.svg?style=for-the-badge">
	<a href="https://github.com/selfhostr/arcmail/stargazers">
		<img src="https://img.shields.io/github/stars/selfhostr/arcmail.svg?style=for-the-badge">
	</a>
	<br><br>
	<picture>
		<source media="(prefers-color-scheme: dark)" srcset="docs/assets/logo-dark.svg">
		<img src="docs/assets/logo-light.svg" width="300" alt="arcmail">
	</picture>
</p>

arcmail is a self-hosted mail archive that comes as a pre-built Docker image. It copies IMAP mailboxes into
a compressed, encrypted archive, where every message can be found again years later.

- [Quick Setup](#quick-setup)
- [Full Setup](https://selfhostr.io/arcmail/docs/)
- [Screenshots](https://selfhostr.io/arcmail/docs/screenshots/)

## Project Goal

Mailboxes fill up, and deleting old mail is not an option. We wanted to keep a few months on the mail
server and everything else in an archive that we run ourselves, that answers fast on millions of messages,
and that never removes anything from the server before it is archived and backed up.

## Features

- Read-only IMAP copy, several archives per mailbox, several separate clients per server
- Optional clean-up per mailbox: keep the last months on the mail server, find the rest in the archive
- Full-text search, attachments included, and every message returned byte for byte
- Deduplicated, compressed and encrypted contents, with one key per client
- Retention periods, legal holds, a chained operation journal, daily checks and backups
- Two web interfaces (reading and administration), roles, two-factor sign-in, REST API and command line
- Add-ins for classic Outlook and Thunderbird, in the [releases](https://github.com/selfhostr/arcmail/releases)

## Quick Setup

1. [Install Docker](https://docs.docker.com/install/)
2. Create a compose.yaml file similar to this:

```yml
services:
  arcmail:
    image: ghcr.io/selfhostr/arcmail:latest   # or codefloe.com/selfhostr/arcmail:latest
    restart: unless-stopped
    stop_grace_period: 60s
    mem_limit: 4g
    pids_limit: 2048
    ports:
      - '127.0.0.1:8484:8484'   # reading
      - '127.0.0.1:8485:8485'   # administration
    volumes:
      - arcmail-data:/data
    # Nothing but the volume and /tmp can be written, and no privilege can be gained.
    read_only: true
    tmpfs: ['/tmp:size=256m,mode=1777,noexec,nosuid,nodev']
    cap_drop: [ALL]
    # A memory dump would contain the keys.
    ulimits:
      core: 0
    security_opt: ['no-new-privileges:true']

volumes:
  arcmail-data:
```

This is the bare minimum configuration required. See the [documentation](https://selfhostr.io/arcmail/docs/) for more.

3. Create the administrator and the first client, then start

```bash
docker compose run --rm arcmail init --login admin@example.com --tenant "My company"
docker compose up -d
```

The first command asks for a password (at least 12 characters) and prints the **recovery key**. Store it away from the server: without
it, neither the data nor the backups can be read.

4. Open arcmail

Administration is on [http://127.0.0.1:8485](http://127.0.0.1:8485), reading on
[http://127.0.0.1:8484](http://127.0.0.1:8484). Put a reverse proxy with TLS in front before opening them to others.

## Limits

- Alpha. The interface is in French only for now.
- IMAP with a password only: no OAuth2, so no Microsoft 365 and no Gmail with OAuth.
- Message contents are encrypted on disk, the databases and the search index are not: subjects, addresses and words
  are readable there. Use an encrypted disk.
- No TLS of its own, no OCR, amd64 image only.
- It helps with legal retention but holds no certification.

## Contributing

Pull requests are welcome against `main`. See [CONTRIBUTING.md](.github/CONTRIBUTING.md).

The code is also mirrored on [CodeFloe](https://codefloe.com/selfhostr/arcmail).

## Getting Support

1. [Found a bug?](https://github.com/selfhostr/arcmail/issues)
2. [Documentation](https://selfhostr.io/arcmail/docs/)

## License

MIT
