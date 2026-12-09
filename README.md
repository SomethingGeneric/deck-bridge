# deck-bridge

A small, fast web UI over **Nextcloud Deck**, built so that a human and an AI agent can work the
*same* cards without either of them owning the data.

```
        ┌──────────────┐        ┌───────────────┐        ┌──────────────────┐
        │  browser     │◄──────►│  deck-bridge  │◄──────►│  Nextcloud Deck  │
        │  (you)       │  HTTP  │  (this repo)  │  REST  │  (the only store)│
        └──────────────┘        └───────────────┘        └──────────────────┘
                                        ▲                          ▲
                                        │                          │
                                 ┌──────┴───────┐                  │
                                 │  agent       │──────────────────┘
                                 │  (Deck API)  │
                                 └──────────────┘
```

## Why this exists

Nextcloud Deck is a good data model with a UI that is unpleasant to live in. The API is genuinely
fine, which is why an agent can drive it reliably. Rewriting the storage would mean migrating cards,
re-teaching the agent, and giving up the archive/comment/due-date semantics that already work.

So this project replaces **only the interface**. Every read and write goes to Deck over its public
REST API. There is no database, no sync loop, and therefore no way for the browser view and the
agent's view to disagree.

The design goal is narrow on purpose:

- one board on screen, columns you can drag between, cards you can open and edit
- due dates, labels, comments, archive - the fields that actually get used
- no notifications engine, no plugins, no theme system

## Features

- Kanban board with drag-and-drop between stacks (including empty ones)
- Inline card creation (`+` on a column header; Enter saves, Esc cancels)
- Card detail sheet: title, due date, description, labels (read-only in v1), comments
- Add comments from the UI (the same 1000-character limit the API enforces)
- Archive from the sheet; archived cards disappear from the board
- Client-side filter across title and description
- Session login (single shared password) so the app can sit behind a reverse proxy without exposing
  Nextcloud credentials to the browser

## The one API quirk worth knowing

Deck's documented "move card" endpoint is easy to get wrong. This is the correct call:

```http
PUT /index.php/apps/deck/api/v1.0/boards/{board}/stacks/{TARGET_STACK}/cards/{card}/reorder
Content-Type: application/json

{"order": 3}
```

The **target stack goes in the URL**. Putting `stackId` in the body is accepted with HTTP 200 and
silently ignored - the card does not move, which is a spectacular way to waste an afternoon. Cards
also cannot be moved with the generic card `PUT`; a partial update returns 400 and a full update
ignores the stack.

## Configuration

All configuration is environment variables:

| variable | required | meaning |
|---|---|---|
| `NC_URL` | yes | Nextcloud base URL, e.g. `https://next.example.com` |
| `NC_USER` | yes | account the bridge acts as |
| `NC_TOKEN` | yes | **app password** for that account (not the login password) |
| `BRIDGE_PASSWORD` | yes | password for this UI's own login |
| `BRIDGE_PORT` | no | listen port, default `8095` |

Create the app password in Nextcloud under *Settings → Security → App passwords*. Grant the account
access to the boards the bridge should see; the board list is whatever that account can read.

## Running it

Local:

```bash
cp .env.example .env      # fill it in, chmod 600
set -a; . ./.env; set +a
cargo run --release
```

As a service: see `deploy/deck-bridge.service`. It expects `/etc/deck-bridge/env` with the variables
above, owned by root and mode `600`, and the binary at `/usr/local/bin/deck-bridge`.

Reverse proxy: point a hostname at `127.0.0.1:8095` and terminate TLS there. The app sets
`HttpOnly; SameSite=Lax` cookies and does not trust `X-Forwarded-*` for auth decisions, so a plain
HTTP upstream behind a TLS-terminating proxy is fine.

## Security notes

- The browser never sees the Nextcloud credentials; only this service holds the app password.
- Sessions are in memory: restarting the bridge logs everyone out. That is deliberate for a
  single-user tool.
- The login password is compared in process and is not rate-limited. Put it behind a proxy you
  trust, or add rate limiting if you expose it to the internet.
- Descriptions are displayed as plain text, not rendered markdown, to keep user- and agent-authored
  content from becoming an XSS vector. Rendering markdown safely is a roadmap item.

## Roadmap

- [ ] label editing
- [ ] safe markdown rendering (sanitised)
- [ ] keyboard-only card moves
- [ ] board-level stats (cards per stack, overdue count)
- [ ] optional multi-user login mapped to Deck accounts

## Publishing the skills

`skills/` contains redacted notes on how the agent works with Deck - the API patterns that are not
obvious from the docs, the operational rules, and the failure modes worth remembering. They are
included because the *agent half* of this bridge is as much a part of it as the Rust half, and
because these lessons are cheap to share and expensive to rediscover.

Anything environment-specific (hostnames, IPs, account names, paths) is replaced with placeholders.

## License

MIT.
