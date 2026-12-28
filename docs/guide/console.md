# The Cortex Console

The web page that the daemon serves for looking at the memory and steering
it: what each view shows, how sign-in works, and the limits of its API.
Part of the [user guide](../../README.md#documentation).

![Cortex Console, Observatory view](../images/cortex-console-observatory.png)

## Opening it

```bash
pseudolife-mcp console
```

The command opens the Console in your browser with a one-time link and
asks you to confirm the sign-in. Where there is no browser, it prints a
link and a short code. The Console's address on the daemon's machine is
`http://127.0.0.1:8765/ui/`; a browser that is not signed in gets a sign-in
dialog there, because an install by the installer requires a token.
Every way to sign in:
[Signing in to the Console](configuration.md#signing-in-to-the-console).

## The views

- **Observatory**: health, counts per layer, the capacity meter of the
  memory store, dream gauges, consolidation review.
- **Cortex**: canonical facts by entity with provenance, the version
  history of each, and Adopt/Discard for contested slots.
- **World**, **Lessons**, **Episodes**.
- **Stream**: live search with switches for the reranker and BM25, and a
  ranking-trace panel.
- **Recall**: multi-hop walks, and paths between two entities.
- **Graph**: a 3D map of entities with a page for each, and a table view.
- **Review**: the graph review queue: merges, links, junk entities and
  duplicates. A source file and its own bare concept (`band.py` and
  `band`) can be related with an `implements` edge instead of merged.
  A proposal that a background dream has already judged carries a verdict
  chip (accept, reject, relate or leave, with a confidence and the model's
  reason in the tooltip). By default the verdict is a lead and not a
  decision; `memory.deep_dream.judge_mode` has modes that apply verdicts.
- **Insight**: hubs, communities and open questions from the graph digest.
- **Settings**: the commonly changed `config.yaml` settings, with a diff
  preview and an atomic save. Each says whether it is live or
  [waits for a daemon restart](configuration.md#connection--deployment-env-vars).
- **Board**: the coordination view, described below.

The sidebar shows the daemon's version and build commit under the health
card, so checking that an update took needs no command. Bookmarks into the
earlier console (`#/console`, `#/atlas`, `#/coordination`) land on the
matching view.

## The Board

The Board is the view of the
[agent board](configuration.md#experimental-agent-coordination): the active
sessions with the age of each status, the children they report, what a
parked session needs and what it does then, who holds each resource and
who is queued for it. It is read-only except for the maintainer's own
actions: messages to the holder of a role, and giving or taking the
conductor and coordinator roles, each signed with a passkey
([maintainer messages and roles](configuration.md#maintainer-messages-and-roles-from-the-console)).

- The view needs a token, or a signed-in browser, whose principal is
  admitted to the board, even on a loopback daemon that requires no token
  otherwise.
- Unread counts and the mail timeline cover all of the bank owner's
  principals when you are signed in as one of them, and otherwise only
  your own. The timeline holds the newest 100 send, read, acknowledge, wake
  and expiry events and never a message body
  ([whose mail the Board shows](configuration.md#whose-mail-the-consoles-board-shows)).
- The Board refreshes every 30 seconds while its tab is visible, and marks
  a snapshot older than a minute as stale. A refresh neither receives nor
  acknowledges mail, and does not settle expired leases.
- The API is `GET /api/agents?view=coordination&limit=50` (the roster limit
  is 1 to 50). The default `/api/agents` answer is unchanged.
- Whether an incoming event is visible follows who owns the recipient
  address now, so an event can disappear once that address is pruned.
  Audit retention also bounds the timeline.
- A daemon whose bank is not loaded yet reports the view as unavailable
  and does not load the bank for this read.

## Access to the API

`/ui` (the page itself) and `/health` are open. `/api/*` needs a bearer
that the daemon knows (`PSEUDOLIFE_MCP_TOKEN`, an entry of
`PSEUDOLIFE_MCP_TOKENS`, or the token of an invited machine), or a browser
that is signed in to the Console.

- `/api/pair` and the two sign-in routes (`/api/console/session`,
  `/api/console/passkey-challenge`) are open, because they are how a client
  gets access.
- The board's mailbox routes (`/api/coordination/*`), the hook routes
  (`/api/hook/*`), `/api/daemon-notice` and `/api/console/link` take a
  bearer only, not a browser sign-in.

**Body caps.** A REST `POST` body is capped in wire bytes; a larger body
gets HTTP 413 `{"error": "request_too_large"}`:

| Route | Cap |
|---|---|
| The text-bearing writes (`/api/facts/set`, `/api/consolidate`, `/api/supersede`) | 4 MiB |
| `/api/coordination/*` | 32 KiB |
| The session-end hook | 16 KiB |
| `/api/pair` | 1 KiB |
| `/api/console/session` | 1 KiB, or 8 KiB for a passkey sign-in |
| `/api/console/passkey-challenge` | 1 KiB |
| Everything else | 256 KiB |

## How it is built

The Console needs no network: it is a Svelte build committed under
`frontend/dist/`, with vendored OFL fonts and a vendored 3D engine, served
by the daemon. The daemon's image needs no Node and ships the build. CI
rebuilds the frontend and compares it with the committed build.

To work on it, `npm run dev` in `frontend/` serves the Console at
`http://localhost:5173/ui/` and proxies `/api` and `/health` to a
disposable local daemon on port 8770
([frontend/README.md](../../frontend/README.md#develop)).
