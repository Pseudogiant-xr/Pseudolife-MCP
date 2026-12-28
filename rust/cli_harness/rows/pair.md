# CLI-PAIRING contract: pair

Oracle: `pseudolife_memory/pair_cli.py` (with `client_config.write_token_file`,
`codex_connection._validated_daemon_url` / `installer_credential_valid`,
`connect_cli._shown_url`, `daemon_url._is_loopback_url`,
`principals.normalize_pairing_code`) at `origin/master` 1ed871a7; the daemon
side is `web/api.py` `_pair` (outcomes the fixture reproduces). Candidate:
`rust/shim/src/cli/pairing/{pair,net,token_file,url,pyjson}.rs`. Harness row:
`pair` (`rust/cli_harness/rows/pair.py`).

Note: on this master, `pair` writes only its token file; it does not touch
any client registration (that is `connect --code`, CLI-CONNECT).

## Canonical shapes (implemented)

- `pair <url> <code> [--token-file P] [--json]`
- `pair <url> --read-code [--token-file P] [--json]` (the installers:
  `pair "$DAEMON_URL" --read-code --token-file "$TOKEN_FILE" --json`)

The URL and code keep their positional order, with options before, between
or after them. Repeated boolean flags and `--token-file=value` are supported.
`--` ends option parsing; repeated token destinations are refused.

## Exact contract items

| Item | Python source |
|---|---|
| Exit codes 0 paired and verified, 2 usage, 4 refused (nothing kept), 5 outcome unknown or unverified (file kept) | `pair_cli.py:35-37`, 62-65 |
| URL: http(s) origin, no credentials/path/query/fragment, scheme lowercased, trailing `/` dropped; refusal names only `scheme://host[:port]` | `main` 372-377, `_validated_daemon_url`, `_shown_url` |
| Usage refusals in order: both a code and `--read-code`, no code, `--read-code read no code on stdin` (blank after `str.strip`), not a pairing code; the report carries the validated URL | `main` 378-389 |
| Code: strip, upper, dashes dropped, O->0 I/L->1, 12 of `0123456789ABCDEFGHJKMNPQRSTVWXYZ` | `principals.normalize_pairing_code` 75-84 |
| `--read-code`: one line from piped stdin (universal newlines) | `read_code_line` 202-206 |
| Target: `--token-file` as `abspath(expanduser())`, else `<home>/.pseudolife-mcp/pairing-<8 hex>.token`; an existing file or link refused before any request (`... already exists; pairing creates a token file but never replaces one. Nothing was changed`, exit 4) | `redeem` 216-222, `default_token_file` 156-157, `runtimes.home` |
| `/health`: no proxy, no redirect followed (a 3xx body still read), 64 KiB, JSON object with `status == "ok"`, else refused exit 4; `auth is True`, else refused naming `json.dumps(auth)` | `probe_health` 112-125, `redeem` 224-232 |
| Both answers read over `json.loads`'s whole domain: a lone surrogate kept (`json.dumps` writes `\udXXX`; never a principal name, never printable), an integer past 4300 digits a `ValueError` (not JSON), nesting up to the measured recursion limit (987 containers on both pair paths, CPython 3.11.9 through this CLI); a 2xx answer nested past it is no answer (outcome unknown), a refusal's body past it no payload | `_json` 105-109, `post_pair` 135-141 |
| Token: `secrets.token_urlsafe(32)` written owner-only before any POST: exclusive create (`O_EXCL`, `O_NOFOLLOW`), owner-only DACL (`O:<user>D:P(A;;FA;;;OW)`) or mode 0600 before a byte, the oracle's validation, re-read check, removed on failure; refusals `<Class> while writing <path>; ...`, exit 4 | `redeem` 234-243, `client_config.write_token_file` 184-230, `credentials._secure_windows_file` |
| `POST /api/pair`: body `{"code": "<canonical>", "token_sha256": "<hex>"}` (`json.dumps` defaults), `Content-Type: application/json`, no `Origin`, no `Authorization`, no proxy, no redirect, 10 s | `post_pair` 128-141, `redeem` 244 |
| Outcomes: 200 + object -> paired; after an unknown attempt any 3xx/4xx -> exit 5, file kept; 400 refused; 429 `rate_limited` and its text; 401/404/405 the old-daemon text; other 3xx/4xx refused (`HTTP n`); a 5xx, a non-200 2xx, or a 200 without a JSON object -> unknown, retried after 1, 2, 4 s with the same body; four unknowns -> exit 5, file kept; every refusal removes the file | `redeem` 257-286 |
| Answer: `tier` / `bank` kept when printable str of 1..128 characters; a principal that is a valid, unreserved name moves the default file, a new one in the folder of the bank's address (`~/.pseudolife-mcp/banks/<key>`), to `<principal>.token` there without replacing one (link, then unlink: both-names warning; existing target: kept-name warning); otherwise the pairing-name warning | `redeem` 288-313, `_text` 165-169, `_move_no_replace` 177-189 |
| Verification: `GET /api/episodes?limit=1` with the bearer, status 200 without following redirects, else `unverified`, exit 5, file kept | `redeem` 315-318, `installer_credential_valid` |
| Plain-HTTP warning first for a non-loopback `http://` URL (`localhost` or a loopback address is local) | `main` 391-393, `_is_loopback_url` |
| Report: `json.dumps(report, indent=2)` with keys `url, state, principal, tier, bank, token_file, warnings, error, exit`; text: `pair: warning: ...` lines and `pair: <error>` on stderr, `paired: <principal or ...>[ (tier T)] on <url>` and `token file: <path>` on stdout | `_report` 192-194, `_emit` 346-359 |

## Free items

- Request headers other than the content type and the absence of `Origin`
  / `Authorization` (User-Agent, Accept, Connection, Host spelling).
- The token's and the pairing name's random values (normalized by the
  validated `pair-token` rule: the stand-in daemon checks, while each POST
  is in flight, that one of the arm's token files hashes to the posted
  digest; the rule tokenizes the digest only then).
- urllib's per-socket-operation timeouts versus the native per-request ones.

## Native refusals and recovery

There is no Python fallback. Unsupported arguments, non-Unicode arguments or
paths, unreadable stdin, missing or relative home directories, unsafe target
inspection, and unsupported URL forms receive secret-free native diagnostics
with the parameter and recovery step. Equivalent absolute home spellings are
accepted without changing the owner-only checks. Code normalization, URL
validation, authenticated health checks, redemption and grants remain unchanged.

A `/health` response past the nesting limit refuses before creating a token.
If a refused redemption cannot remove its token file, the file remains and the
report has state `cleanup_failed`, exit 5, the original `refusal_state`, the exact path and the instruction
to remove that unused file before retrying. The error never includes its token
or the pairing code. `native_refusal_cleanup_keeps_token_and_names_recovery`
checks the locked-file path on Windows and a non-writable directory on Unix.

The `pair-cleanup-fixture-token` recording rule redacts only the retained
fixture file's contents, after its hash matches the recorded POST and the
daemon's in-flight file check. It never redacts stdout or stderr, so a token
printed by the command remains a failure. The existing `pair-token` rule
still validates the candidate's file and normalizes its random name on replay.

## Other platform differences

- Windows moves the default file by hard link then unlink (the POSIX
  oracle's own way) where the oracle renames without replace; on a volume
  without hard links the native move refuses (kept-name warning, exit 0)
  where Python renames.
- Windows registry proxy settings: the native token check never uses a
  proxy through registry settings; urllib's `getproxies()` reads the registry when no proxy variable
  is set.
- An `OSError` while writing the token file is named by `io::ErrorKind`
  (`PermissionError`, `FileNotFoundError`, `FileExistsError`,
  `NotADirectoryError`, `IsADirectoryError`, else `OSError`); CPython maps
  some other errnos to further subclasses.

## Hosted CI and goldens

Both Python and Rust token verification refuse same-origin and cross-origin
redirects, preserve the token for recovery, and record no redirected request.
The plain-HTTP warning fixtures use the DNS-independent numeric origin `127.1`
on Linux and the tested `localhost.` spelling on Windows, whose resolver rejects
the numeric abbreviation. Both remain outside either arm's strict loopback
classification; both cases must pair successfully and emit the warning.

Required lanes replay `goldens/pair.<os>.json`. The case IDs beginning with
`defer-` remain stable for traceability, but their outcomes are native.
`refused-unreachable` names the harness's closed loopback port so its URL is
stable across runs. No normalization turns a crash into an expected deferral.

## Operator transport extension (2026-11-02 candidate)

Engine-labelled daemon reruns select `pseudolife-mcp` for `rust` and the
Python module for Python or absent labels, retaining the nesting guard.
Invite adds stopped-daemon psql list/revoke for v53 and v58; pair adds
trusted/untrusted HTTPS and terminal code input; maintainer adds help and
polling; test-login adds help while retaining its host-local login file.
Linux native builds and the live differential rows passed, including the engine-selected transport and help cases. Native Windows contract tests passed; pairing interruption and backspace also passed both oracle and native console arms.
The activated former deferral cases now compare the actual oracle outcome;
their old case IDs remain stable. Linux goldens were re-recorded from the verified oracle tree at
`7dcd738fa736c15c111fd67c5ffb83ea3f158b91` and replayed against the native candidate.
The corresponding Windows goldens also replayed successfully. Hosted stress
remains a separate qualification step. This extension makes
no claim about guided setup or lite storage.
