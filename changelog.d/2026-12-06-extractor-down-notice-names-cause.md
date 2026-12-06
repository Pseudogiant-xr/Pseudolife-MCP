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
  timeout, a host name that does not resolve, the CLI behind a shim failing
  (its first line, quoted), a model the endpoint does not serve, any other
  HTTP error (with the endpoint's own error line), or a reply the daemon
  cannot read. A cause the daemon cannot tell is said to be unknown, with
  where to look. The stall record gains `cause`, `endpoint`, `detail` and
  `model` when they are known.
- A quoted upstream line is its first line only, at most 120 characters,
  with paths, URLs' paths, e-mail addresses and anything shaped like a key
  or a credential replaced.
- `/health`'s `stall` object gains `cause` and `line`: the same stall line
  without the URL, OS user, host, error or upstream text, since `/health` is
  unauthenticated. `pseudolife-mcp doctor` prints that line; it used to read
  a `kind` key the Rust daemon never sent and always said "stalled
  (unknown)". Against an older daemon it names the stall's reason and points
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
