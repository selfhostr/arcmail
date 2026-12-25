# Contributing to arcmail

Bug reports, fixes and improvements are welcome. If you are not sure something is wanted, open an issue first: a paragraph is enough.

The code comments, the detailed documents in `docs/` and the interface are in French for now. Issues and pull requests in English or French are both fine.

## Layout

| Folder | What it holds |
|---|---|
| `crates/` | The Rust workspace: storage, metadata, search, IMAP, engine, API and command line |
| `web/` | The two web interfaces (React, pnpm workspace) |
| `outlook/` | The add-in for classic Outlook on Windows |
| `thunderbird/` | The Thunderbird extension |
| `docs/` | One document per part, starting with [ARCHITECTURE.md](../docs/ARCHITECTURE.md) |

## Build and test

```bash
docker compose build                                   # the whole image

cargo test --workspace                                 # Rust 1.98 or later
cargo clippy --workspace --all-targets

cd web && pnpm install
pnpm typecheck && pnpm lint && pnpm test && pnpm build
```

Keep `.cargo/config.toml`: SQLite must be compiled with `-DHAVE_FDATASYNC` and `-DSQLITE_ENABLE_DBPAGE_VTAB`, and `arcmail-meta` refuses to build without it.

Some comments and documents mention scripts in `dev/` (end-to-end tests against a mail server, demo instance): they drive our own build machine and are not published.

## Rules

- An archive must never lose or change a message. Anything that deletes or rewrites data comes with a test that fails without the check.
- One topic per pull request, branched from `main`, with Conventional Commits titles.
- A bug fix comes with a test that fails without the fix.
- `docs/openapi.json` is generated: `UPDATE_OPENAPI=1 cargo test -p arcmail-api`, then `pnpm gen` in `web/packages/api`.
- Never commit secrets, real mail or real hostnames. Use `example.com` and `192.0.2.0/24`.

## Security

Report vulnerabilities privately, as described in [SECURITY.md](SECURITY.md).
