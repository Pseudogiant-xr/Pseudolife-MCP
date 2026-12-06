### Fixed (2026-12-06 — the extractor-down notice says why and what to do)

- The session-start line for a stalled or degraded dream extractor now names
  the cause the daemon recorded and the one fix, as `memory_dream(action=
  "status")`'s `stall_line` already did for a signed-out CLI. It used to say
  only "the primary is down and the fallback is serving; check the primary
  extractor", so an agent had to find the status tool to learn why. The
  session-start line, the briefing, `stall_line` and the board notice now
  come from one wording function, so they cannot disagree again.
- Causes other than a signed-out CLI are named too, from what the probe or
  the extract call saw: nothing listening at the URL the daemon dialled, a
  timeout, a host name that does not resolve, the CLI behind a shim failing,
  a model the endpoint does not serve, any other HTTP error, an answer that
  is not a chat-completion reply, a model reply that is not the JSON the dream asked
  for, or a 401/403 to the primary probe (which sends no API key, so the line
  says that is not a verdict on the key and offers to let `/health` and
  `/models` answer without one, or to set the extractor mode to `primary`).
  A cause the daemon cannot tell is said to be unknown, with where to look.
  Each fix names where the setting of the endpoint the stall is about
  lives: `PSEUDOLIFE_DREAM_BASE_URL` (or the Console's Extractor panel when
  its settings source is `config`), `PSEUDOLIFE_DREAM_API_KEY` (or
  `memory.dream.extractor_api_key` in the daemon's config file), or the
  Console's Dreamer card for the model; with `extractor_mode` `fallback`,
  the fallback's `PSEUDOLIFE_DREAM_FALLBACK_*` settings (its key also
  `memory.dream.fallback_api_key`). A model that is a file path (one that
  starts with a slash, a tilde, `./`, `../`, a drive letter or a `file:`
  scheme, holds a backslash, or ends in `.gguf`, `.bin` or `.safetensors`)
  is called "the configured model"; an `org/model` id is named. The stall record
  gains `cause`, `endpoint`, `endpoint_role`, `upstream_said` and `model`
  when they are known.
- The lines never quote the upstream's own words, since they reach an
  agent's context or the maintainer's mail unasked: an error the daemon
  could not classify is said to be one, a `/health` status token the daemon
  does not know is left out of the printed error, and the line points at
  `memory_dream(action="status")`, whose `stall` and `last_stall` keep the
  upstream's first line as `upstream_said`, cut to 120 characters plus an
  ellipsis. Its scrub guarantees four things: the daemon's own primary and
  fallback extractor keys are redacted wherever they appear, inside a
  longer word too, before the cut (keys of 8 characters or more, trimmed of
  surrounding whitespace); every attached or spaced `name:value` /
  `name=value` pair whose name is a credential name (`apiKey`, `APIToken`,
  `PGPASSWORD`, `user[password]` among them), anywhere in JSON or a query
  string, is redacted with the rest of the line; the value after `Bearer`
  or `Basic` (the next word, or the rest of its word), URL userinfo and
  token-shaped words are redacted; and ordinary lines such as `OAuth token
  has expired`, `Invalid API key · Please run /login`, `Missing bearer or
  basic authentication in header`, `x-api-key header is required` and
  `max_tokens: 32000` come through whole.
  Everything else (paths, e-mail addresses) is best effort, and a value with
  no separator before it (`password is hunter2`) is kept, since it can only
  echo memory text every caller of the status can already read. Bidi,
  zero-width and Unicode tag characters are dropped and line separators
  become spaces.
- The one value from an endpoint's answer that the pushed lines print is
  the signed-out shim's OS user (`sign it in there as root`): one name of
  at most 32 characters with no space, from a fixed character set, because
  the account to sign in as is what makes the fix actionable.
- The guide no longer says the API keys are env-only: each also falls back
  to the daemon's config file, as the daemon always read it.
- A shim's `/health` saying its CLI is signed out without naming the CLI
  now reads as a signed-out CLI, not as a refusal of credentials the probe
  never sent. A shim's OS user is accepted up to 32 characters.
- `/health`'s `stall` object gains `cause` and `line`: the same stall line
  without the URL, model, OS user, host, error or upstream text, since
  `/health` is unauthenticated. `pseudolife-mcp doctor` prints that line;
  it used to read a `kind` key the Rust daemon never sent and always said
  "stalled (unknown)". Against an older daemon it names the stall's reason and points
  at `memory_dream(action="status")`.
- The Claude sign-in fix now reads "run `claude auth login` (or `claude`,
  then `/login`); `claude auth status` confirms it", which works on a
  headless machine.
- The extractor shim's signed-out `/health` answer no longer promises that
  "/health recovers within 30 seconds". The shim answers `/health` from its
  last check and starts a new one in the background, so the fix now says
  what happens: the first `/health` read 30 seconds after the check (sooner
  for Codex with a shorter `--health-ttl`) starts a new one, and the reads
  after it finishes answer from it. The Claude fix also names `claude auth
  login` first.
