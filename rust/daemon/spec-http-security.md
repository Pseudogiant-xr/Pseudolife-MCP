# HTTP security admission

The front layer follows `web/api.py`, `principals.py` and `daemon.py`. The
corpus compares HTTP statuses, headers and response bodies on Python and Rust,
including refusals. It does not instrument body receive counts or establish
durable-storage write parity.

## Admission contract

- Tokenless REST checks the first Origin, then the first Host, before method
  or body processing. Literal loopback names are accepted; remote names,
  userinfo, alternate addresses, trailing dots and null Origin are refused.
  Malformed security headers retain their oracle refusal status.
- Configured authentication bypasses the REST browser gate. The last
  Authorization header wins. Missing, empty or wrong-scheme credentials are
  401; an unknown bearer with an unavailable principal view is 503. REST
  authentication precedes method/body handling; hook method checks precede
  authentication. Always-200 hooks treat unavailable principals as unauthorized
  and return an empty body.
- Bearer comparisons use UTF-8 and Latin-1 candidates and trim only SP/HTAB.
  All map entries are consulted before the singular token. A malformed or
  reserved entry never inherits the default principal. An entirely rejected
  nonblank map without a singular token refuses startup, even when the
  external-boundary trust switch is enabled.
- Pairing checks method first, then refuses any supplied Origin before media
  or body processing. Its pairing gate differs from the ordinary browser gate.
- A configured nonloopback bind requires authentication or an exact lowercased
  trust value from `1`, `true`, `yes`, `on`; whitespace is not trimmed.

## Corpus and artifacts

| Scenario | Cases | Contract |
| --- | ---: | --- |
| security-open | 32 | Browser refusals, literal loopback admission, malformed headers and pairing/hook priority |
| security-closed | 33 | REST/MCP bearer refusals, duplicate Authorization, unavailable view and hook priority |
| security-encodings | 8 | UTF-8/Latin-1 candidates and map principal admission |
| security-encoding-priority | 1 | Conflicting map/singular candidates select the map principal |
| security-terminal-byte | 1 | A UTF-8 token ending in a Latin-1 whitespace byte is preserved |
| security-refusals | 4 | Entirely rejected maps and false trust values refuse before listening |

The ordinary 75-case corpus uses the default static release artifact. The
same 75 cases exercise six source controls through the existing release
`mutants,graph-harness` artifact. Golden replay uses recorded Python
responses; no security refusal is declared away.

Since 16 November 2026 no CI job runs the four startup refusals or the 65
remote-policy cases through the harness. Rust tests in the Rust job (Linux
and Windows) hold them instead:
- `tests/security_startup.rs` starts the daemon with each refusal's
  environment;
- `src/http_security_tests.rs` answers the 65 cases in process, built from
  each remote scenario's environment, with the host 0.0.0.0 and again unset;
- `tests/security_admission.rs`, on Linux only, sends the 65 cases to a
  daemon process over a socket: the closed configuration bound on 0.0.0.0,
  the open one on 127.0.0.1.

The two remote scenarios compared the daemon with the Python one and left the
harness in December 2026. `trust-bind` still uses the loopback bind fixture: it
gives the daemon a remote policy host while forcing the listener to 127.0.0.1,
needs a debug mutants build, and refuses any other artifact before it creates a
database or starts a daemon.

HTTP scenarios retain the existing disposable-template allocation and
unreachable loopback DSN. Equality of the untouched template databases is
evidence about those fixtures, not writes that a reachable bank might receive.

The token-bearing corpus also verifies top-level, nested and mixed-key JSON
objects containing ordinary keys that match serde_json transport names.
HTTP parsing reversibly prefixes all object keys before constructing Values,
then restores them without changing numeric values or duplicate-key semantics.

## Source controls

`security_cases.CONTROLS` records each named witness and its oracle and mutant
HTTP statuses: skipping Origin, skipping Host, selecting the last browser
header, selecting the first Authorization, removing the Latin-1 candidate,
and mapping unavailable principals to 401. A clean control run precedes the
mutations. Every caught control must contain its named witness response
difference and no scenario errors; a process failure or timeout is not a catch.

## Remaining boundaries

- The MCP SDK's Host/Origin (DNS-rebinding) check and bound-identity validation
  belong to the MCP surface, not this front layer: spec.md M4 and M18. Tokenless
  `/mcp` is served behind that check (B6, under D3) and compared by `mcp_ci.py`'s
  tokenless corpus; this corpus probes only the front-gate 401/503 on `/mcp` and
  `/mcp/*`.
- Credential-bearing outbound redirect refusal remains deferred to W3-H/W2-D
  (`utils/no_redirect.py`). HTTP-STATIC's relative root 307 provides no evidence
  for that refusal.
- Durable principal snapshots, revocation, stale recovery, detailed
  authentication source and admission helper integration remain in
  PRINCIPALS-V53 and PR #688. Pairing writes are served behind `/api/pair`
  (spec.md BK4). This layer does not duplicate their implementation.
- Bracket-malformed Origin refusal statuses are compared on both arms; no
  further CPython URL incidental compatibility is added.
