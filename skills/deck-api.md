# Working with Nextcloud Deck from an agent

These are the notes that made the agent half of deck-bridge reliable. Redacted: no hostnames,
addresses, or credentials.

## Use an app password, not a session

`Basic base64(user:app-password)` against the API root works for every call and survives password
changes and 2FA. Mint it in *Settings → Security → App passwords*, scope it to the account that
should own the work, and keep it in a file only the service user can read.

```
https://<nextcloud>/index.php/apps/deck/api/v1.0
```

## Card identity is (stack_id, card_id)

Nearly every card call is nested under a stack:

```
GET    /stacks/{stack}/cards/{card}
PUT    /stacks/{stack}/cards/{card}          # full-card update only
DELETE /stacks/{stack}/cards/{card}
PUT    /stacks/{stack}/cards/{card}/archive
```

`GET /stacks/{stack}/cards/{card}` will happily return a card that lives in a different stack -
the stack segment is not enforced on reads. Do not use a successful read as proof of membership;
list the stack instead.

## Moving a card

```
PUT /stacks/{TARGET_STACK}/cards/{card}/reorder    {"order": n}
```

Target stack in the URL, `{"order": n}` in the body. `stackId` in the body is ignored and the call
still returns 200. The generic card `PUT` cannot move a card: a partial body returns 400, and a full
body is accepted but leaves it where it was.

## Updates are read-merge-write

`PUT /stacks/{stack}/cards/{card}` replaces the card, and a partial body is rejected. Read the card,
change the fields you mean to change, send the whole thing back. Sending only `{"title": ...}`
returns 400.

## Comments are capped

`POST /cards/{card}/comments {"message": "..."}` rejects messages over 1000 characters. Budget ~950
so a write never fails after the useful part was assembled.

## Archive, do not delete

`PUT .../archive` keeps the audit trail and is reversible. `DELETE` is final and loses comments.
Prefer archive for "done with this" and reserve delete for mistakes.

## Board and stack topology

- `GET /boards` → every board the account can see
- `GET /boards/{board}` → board metadata (does **not** include cards)
- `GET /boards/{board}/stacks` → stacks (still no cards)
- `GET /stacks/{stack}` → stack **with its cards**

So a full board read is one call per stack. Cache the board metadata, not the cards.

## Label colours arrive without a hash

`labels[].color` is `"ff0000"`, not `"#ff0000"` - prepend the hash when rendering.

## Due dates

`duedate` is an ISO-8601 string. Empty means no due date; send `null`/omit to clear it. Deck stores
it as given, so send UTC to avoid ambiguity.

## Rate limiting and bursts

Deck tolerates normal interactive use but dislikes tight loops. A burst of stack reads in a loop can
return transient non-JSON errors. Sleep a few hundred milliseconds between calls when sweeping a
whole board, and treat a non-JSON response as "retry once" rather than "empty result".

## What an agent should not do

- Do not hold card state in memory across requests; always read before writing.
- Do not rewrite a card's description wholesale when adding a note - append instead, or the human's
  edits disappear.
- Do not create a card for something already represented by an existing card; search first.
- Do not close/archive a card a human opened unless the work is verifiably complete.
