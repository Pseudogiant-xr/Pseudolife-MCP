# Board wake across hosts

Board mail is meant to wake a parked agent session when a peer sends what it
is waiting for. Today that wake lives inside the recipient's own process: a
Claude Code Stop hook, a Codex doorbell, or a `wait-mail` command. Any host
that reclaims idle sessions kills it, and T3 Code does so 120 s after every
turn. This spec maps how each host we support keeps, kills and restarts
sessions. It proposes that the board record which host each session runs
in. For a T3 Code session, every ring goes through T3's own `t3 thread send`,
which resumes a released thread. A Pseudolife client on the same machine
runs it: usually the one whose own request caused the ring. A sender's
receipt then says truthfully what will happen.

Status: design for a maintainer ruling. Refs #2230. Nothing here is
implemented. Section 6 is proposed policy text and merges only after the
maintainer approves it word for word.

## 1. The problem

On 8 December 2026 the conductor ran as a Claude Code thread in T3 Code. T3
released its idle provider session 120 s after a turn ended, which stopped
`claude`, the session's `pseudolife-mcp` shim and the plugin's Stop-hook
watcher together. Two worker mails then got `no_path` / `listener_expired`
and waited about an hour, until the maintainer typed into the thread. The
receipt told the sender the mail "rings once its Stop-hook listener re-arms
at a turn end", but no turn end was coming.

T3 Codex threads have had the same problem since 24 November: T3
unsubscribes them after 120 s, Codex stops their MCP servers, and the
doorbell dies with the shim. CLAUDE.md works around it by telling those
sessions to park as `next-turn-only`.

The root cause is the same for every host. **A wake that runs inside the
recipient's process cannot outlive that process.** Only the host that owns
the process, or something outside it, can start a turn after the host has
reclaimed it.

## 2. Host map

Evidence tags:

- **[probe]**: a probe in this work on 9 December 2026 (AEDT), on the
  maintainer's Windows PC, T3 Code Nightly 0.1.15-nightly.20261208.5887,
  Claude Code 2.1.339, Codex CLI 0.174.0, `agy` 1.5.25. Appendix A has the
  log.
- **[t3 src]**: T3 Code source, pingdotgg/t3code at 55d1301ae (8 December
  2026). Every idle-release item was also found in the shipped
  `server.asar` of the version above.
- **[doc]**: the host's official documentation, fetched 9 December 2026.
- **[repo]**: this repository or its recorded measurements.
- **[unverified]**: inferred and not confirmed.

### 2.1 Summary

| Host | Kept alive while idle by | Can start a turn from outside | Dies on release | Resume | What a sender can do today | Board today |
| --- | --- | --- | --- | --- | --- | --- |
| Claude Code CLI | The interactive process, until the user exits [doc] | The plugin's async Stop hook exiting 2 (`asyncRewake`) [doc][repo]. Also cross-session messaging (§2.2) [doc] | Not released while open | `claude --resume` (the user) | Board mail rings the Stop hook while the session is open | Ring works. `listener_expired` once closed |
| Claude Code Desktop, Code tab | The app, while the tab is open [repo: idle wake measured 23 September] [doc silent] | The same Stop hook [repo]. The host's session `send_message` [repo] | [unverified] | The app | Board ring, or Desktop `send_message` | Ring works |
| Claude Agent SDK under T3 | T3's provider session, for 120 s after a turn unless pinned [t3 src][probe] | The Stop hook inside the 120 s window [probe]. `t3 thread send` / `t3_thread_send` at any time [probe] | `claude`, the shim, the Stop-hook watcher, background tasks, `ScheduleWakeup` and cron [t3 src][probe] | T3 resumes on any new message via SDK `resume` [t3 src]. About 12 s on a short thread [probe], 21 to 74 s on long ones (t3code #42123) | Ring inside the window. After it, only a T3 send | `listener_rearming` for about 20 s after a turn end even when the ring will fire [probe]. `listener_expired` after release [probe] |
| Codex CLI (TUI) and Codex app | A subscribed client keeps the thread loaded. With no subscriber, Codex unloads it after 60 s by default [doc] | `codex queue` (the doorbell) while the thread is loaded [repo][doc]. No async-hook wake [doc] | Unload stops the thread's MCP servers and so the shim [repo] | `codex resume` | Ring via the doorbell | Doorbell row |
| Codex app-server under T3 | T3 keeps the thread subscribed for 120 s after the last turn T3 started [repo][t3 src] | The doorbell inside the window, but T3 does not show that turn (t3code #23919) [repo]. `t3 thread send` at any time [t3 src] | The thread is unsubscribed, MCP servers stop, the shim exits [repo] | `thread/resume`, which restarts MCP servers [t3 src] | A T3 send | **Misclassified**: a T3 Codex probe row got `wake_disabled` with the Claude fallback text, although its shim's writer was `codex` [probe] |
| Antigravity (IDE, App, `agy`) | Its language-server process, while a client holds it [doc][unverified] | No documented idle wake. Hooks are synchronous only [doc]. `agentapi send-message` exists, but its idle behaviour is undocumented [unverified] | The language server and its stdio MCP children [unverified] | `agy --resume <id>` [doc] | Nothing that starts a turn | Not on the board on this PC (§2.5) [probe] |
| Antigravity under T3 (ACP) | T3, for 120 s, because the ACP agent advertises resume [t3 src]. t3code #50272 reports the same 120 s | `t3 thread send` (T3 sends ACP `session/prompt`) [t3 src] | The `agy` process group and its MCP servers [t3 src] | ACP `session/resume` [t3 src] | A T3 send | Not on the board (§2.5) [probe] |

### 2.2 Claude Code

- **Async Stop hook.** `asyncRewake: true` with exit 2 "wakes Claude
  immediately even when the session is idle" [doc: hooks]. The plugin
  registers `stop-wake.sh` on Stop and StopFailure with a 14-day timeout
  (`plugin/hooks/hooks.json`). It is a child of `claude` and dies with it.
- **Cross-session messaging** (Claude Code 2.1.234 and later on native
  Windows) [doc: cross-session-messaging]:
  - Each session binds an inbox socket (a named pipe on Windows) exported
    as `CLAUDE_CODE_MESSAGING_SOCKET` / `_TOKEN`.
  - It starts a turn in an idle session.
  - The socket is reachable from our shim: both variables are in the shim's
    environment under T3 [probe].
  - It lives in the `claude` process, so it dies on release exactly like
    the Stop hook.
  - A session that bypasses permissions holds inbound messages for
    approval, and Desktop drops held ones after 5 minutes [doc].
  - Not used by this design (§5).
- **Channels** are a research preview that needs `--channels` at launch, is
  ignored under `-p` and the SDK, and are refused for servers on the
  2026-07-28 MCP revision [doc: channels]. Not used.
- **Background tasks** (`run_in_background`) are capped at 2 hours unless
  `BASH_MAX_TIMEOUT_MS` raises the cap, and they end with the process
  [doc: tools-reference]. Under T3 a running background task pins the
  session with no time limit (§2.4).
- **Environment.** The shim of a T3 Claude session sees `CLAUDECODE`,
  `CLAUDE_CODE_SESSION_ID`, `CLAUDE_CODE_ENTRYPOINT`,
  `CLAUDE_AGENT_SDK_VERSION`, `CLAUDE_CODE_MESSAGING_SOCKET`,
  `T3CODE_THREAD_ID`, `T3CODE_CLI_PATH` and `T3CODE_DESKTOP_HOST_SCOPE`
  [probe: names read from the shim process]. `CLAUDE_CODE_ENTRYPOINT` reads
  `t3-code` in that shim, and `CLAUDE_CODE_CHILD_SESSION` is absent there
  but set in the session's own tool shell [probe]. The variable's values are
  undocumented [doc].

### 2.3 Codex

- `codex queue --thread <id> --message <text> [--resume]` persists a
  message. An app-server that has the thread loaded and idle dispatches it
  [doc: CLI help] [repo: configuration guide "Codex doorbell"]. Without a
  loaded thread nothing runs it until someone resumes the thread.
- App-server: `thread/unsubscribe` drops a client. With no subscriber left,
  the thread unloads after `thread_unload_delay_secs` (default 60)
  [doc: app-server]. Unloading stops the thread's MCP servers
  [repo, measured 24 November].
- Hooks: `async: true` hooks exist, but "Finishing a background hook
  doesn't start a new turn" [doc: hooks]. So Codex has no `asyncRewake`.
- A turn that `codex queue` starts in a T3 thread runs, but T3 does not
  show it (t3code #23919, open; PRs #24439 and #34930 unmerged)
  [repo][t3 src].
- Environment: the shim of a T3 Codex thread sees `T3CODE_THREAD_ID`, but
  not `T3CODE_CLI_PATH` [probe]. Codex's `app-server` process itself has
  `T3CODE_CLI_PATH` and no thread id [probe].

### 2.4 T3 Code

- **Idle release.** `ProviderSessionManager.releaseIfStillIdle`, scheduled
  by `scheduleIdleReleaseInternal` [t3 src].
  - The timeout is 120 s when the provider can resume natively (Claude,
    Codex, Cursor, OpenCode, ACP agents that advertise resume such as
    Antigravity), otherwise 30 minutes. Pi sets its own 30 minutes.
  - No setting or environment variable changes it (t3code #42123 asks for
    one).
  - Release closes the provider scope:
    - Claude: `query.close()`, ending the CLI and its descendants.
    - Codex: stops the app-server unit, or unsubscribes or archives the
      thread on a shared server.
    - ACP: `session/close`, then kills the agent's process group.
  - The thread's T3 MCP credential is revoked.
- **What pins a session.** A release is skipped and re-checked after the
  runtime's idle timeout (120 s for these providers) while any of these hold
  [t3 src]:
  - a busy turn (pending approvals included);
  - provider-reported background work (Claude: the background-task roster,
    `ScheduleWakeup`, cron and `/loop`, running subagents; Codex: running
    commands and subagents);
  - a process on the host that listens on a local port and carries this
    thread's `T3CODE_THREAD_ID` (`PortScanner`, an accident of port
    discovery, not an interface);
  - a delegated child awaiting delivery to its parent.

  Work that dies with the process (Claude's and Codex's) pins **without a
  time limit**. Only work that would survive the process is capped at
  4 hours (`DEFAULT_MAX_IDLE_PIN_MS`). These do not pin:

  - **a PR watcher.** It is a server-side reactor that queues a message when
    the PR changes, and the conductor saw a thread with a pending PR watcher
    released (9 December, 00:42 AEDT);
  - **`t3_background_wait`.** It marks tasks the provider already reported;
    the background task is what pins;
  - **hooks;**
  - **previews.**
- **Resume.** Any new message dispatches a run, and the manager opens a
  fresh provider session [t3 src]:
  - Claude: SDK `resume` from the on-disk transcript;
  - Codex: `thread/resume`;
  - ACP: `session/resume`.

  The plugin's SessionStart hooks run again (`SessionStart:resume`) [t3 src
  logs]. Lost in the release: background tasks, `ScheduleWakeup`, cron.
- **External turn starters** [t3 src][probe]:
  - `t3_thread_send` (T3 MCP tool) from any live T3 thread within its
    limits, not only a parent. Modes: `auto`, `queue`, `steer`, `restart`.
    A released thread is resumed.
  - The **`t3` CLI**: `t3 thread send <thread> <message>`.
    - Its help says: "A busy thread gets it as its next turn; nothing is
      interrupted".
    - It reads the local server's origin from the T3 userdata. It issues
      and revokes a short-lived `full-access` client session with the
      user's local T3 secrets.
    - The message is stored as `createdBy: agent`, `creationSource: mcp`,
      and the model sees a user-role turn.
    - Probe: it returned in 0.6 s, and the released thread's run started
      0.05 s later.
  - `schedule_task`. Its webhook trigger needs T3 Connect.
  - WebSocket `orchestration.dispatchCommand`, which rewrites the sender as
    `user` (t3code #47523).
  - Server-internal wakes: a PR watcher, delegated-task completion.
- **Delegate children versus top-level threads.**
  - Both are released the same way.
  - A `delegate_task` child's completion queues a wake to its parent, and a
    child awaiting delivery pins (capped at 4 hours).
  - `t3_thread_launch` threads have no parent link or completion wake.
  - A child that is still running does not pin its parent. This work's own
    thread was released while its three council children ran, and resumed
    when the first one completed [probe].
- **Environment** [probe, names only]:
  - `T3CODE_THREAD_ID` reaches the shim under all three providers.
  - `T3CODE_CLI_PATH` reaches it under Claude and Antigravity, not Codex.
  - The T3 environment id is in the T3 userdata (`environment-id`).
  - T3 injects its own MCP server as HTTP with a per-session bearer
    (Claude, Codex) or a stdio bridge (ACP).

### 2.5 Antigravity

- One "language server" process runs the agent loop for the IDE, the App,
  `agy` and `agy acp` [doc][local install].
- MCP: stdio and HTTP servers, configured in `~/.gemini/config/mcp_config.json`
  or per workspace [doc]. No server-to-model push [doc].
- Hooks are synchronous only ("no async execution") [doc: hooks].
- No documented way to start a turn in an idle conversation from outside:
  - `language_server agentapi send-message <conversation> <text>` exists;
    whether it starts a turn when the conversation is idle is undocumented;
  - `product.v1.ConversationService` has no append method [doc];
  - sidecars and `/schedule` start new conversations or work inside one.
- Under T3, T3 owns the `agy acp` process and starts turns with ACP
  `session/prompt`. So a T3 send reaches it like any other T3 thread
  [t3 src].
- **On this PC a T3 Antigravity session did not reach the board** [probe]:
  - The one T3 Antigravity probe reported that the `pseudolife-memory`
    server exposed none of the board tools. Standalone Antigravity was not
    probed, and the cause below is the likely one, not a traced one.
  - The installed `mcp_config.json` sets `PSEUDOLIFE_MCP_NO_SPAWN=1` with no
    daemon URL or bearer, and the server's own instructions file says the
    daemon "did not answer when this session started".
  - This is an install-path bug, tracked separately (§9). Until it is
    fixed, Antigravity rows do not exist, so nothing in §4 applies to them.

## 3. Current state in this repository

### 3.1 Listeners

- **`plugin/hooks/stop-wake.sh`** (Claude Code runs it on every platform,
  through Git Bash on Windows; Codex on Windows runs `lifecycle.ps1 -Event
  Stop` instead, which is only the park gate):
  - armed at every turn end, and after StopFailure since #1369;
  - polls the digest the shim writes on its 20 s heartbeat;
  - fires once per ring (exit 2, `asyncRewake`), then one watcher per
    session;
  - capped at 20 wakes an hour;
  - waits up to 14 days.
- **Codex doorbell** (`rust/shim/src/board/doorbell.rs`): the shim queues a
  fixed, count-only notice with `codex queue` for a ring. It is armed from
  the thread's first Pseudolife call and disarmed after a failed queue.
- **`pseudolife-mcp wait-mail`** (`rust/shim/src/cli/wait_mail.rs`): blocks
  on the digest until a ring and prints the mail. Default timeout 4 hours,
  maximum 24. Run as a background task, it is also the only thing in this
  repo that pins a T3 session: the conductor's background `wait-mail`
  kept it reachable for 2,392 s on 9 December.

### 3.2 The board's view

- `listener_path` (`rust/daemon/src/board/store.rs`) decides whether a ring
  reaches a row now:
  - an attached row with `wake_enabled`, or with `ring: true` and a future
    `ring_armed_until`: yes;
  - otherwise `listener_expired` (it has had a deadline), `listener_unknown`
    or `wake_disabled`.
- `no_path` (`rust/daemon/src/board/wake.rs`):
  - turns an attached non-Codex `listener_expired` into
    `listener_rearming`;
  - picks the fallback text by whether the row has a `codex` capability
    key. Every Codex-mode shim sends that key (its value is the optional
    live bridge), so the key's presence means "a Codex row";
  - since the board does not know the host, the Claude fallback lists three
    host paths and says "the board cannot tell which host it is".
- Other places treat a detached row as gone, which a released T3 session
  always is:
  - `lease::settle` passes over a waiter whose attachment and activity are
    both older than 60 s (`rust/daemon/src/board/lease.rs`), so it never
    grants to a released T3 waiter;
  - `fanout_scope` (`rust/daemon/src/board/mail.rs`) sends `project:` and
    `all` mail only to attached rows, so a released T3 session never
    receives broadcast mail.
- The daemon accepts only boolean capability values, at most eight
  (`Store::fields`), and `Store::public` shows every capability to every
  principal on `memory_agents list`.
- Defects this work observed:
  1. **A T3 Claude row reads `no_path` / `listener_rearming` for about
     20 s after each turn end even when the ring will fire.** The watcher
     was armed 3 s after the turn. The daemon only learns
     `ring_armed_until` at the next heartbeat. The ring then fired 14 s
     after the send [probe].
  2. **A T3 Codex probe row answered `wake_disabled` with the Claude
     fallback text and `t3_thread_send` in its paths** [probe].
     - The doorbell had not armed, and the row carried no `codex` key.
     - The shim's writer was `codex` [probe], so the shim was in Codex mode.
       The row the agent registered was therefore not the Codex-mode row,
       which suggests the thread-id resolution under T3.
     - Not traced yet. It is a bug of its own and gets its own PR (§8,
       phase 1a).
  3. **The guide says only "a thread send from its parent or the
     maintainer" starts a T3 turn.** Any live T3 thread and the `t3` CLI
     can (§2.4).

### 3.3 Policy today

- CLAUDE.md "Sharing the machine":
  - a park does not keep a listener alive;
  - without a Stop hook, arm a background `wait-mail --timeout 7000` or the
    Codex doorbell, or say `next-turn-only`;
  - a T3 Codex session parks `next-turn-only`.
- `examples/hook-instructions.md` "Waiting and delivery" says the same.
- The global instructions add one exception for this task: on `no_path`,
  also `t3_thread_send` to the conductor.

### 3.4 Prior designs

- `docs/specs/2026-09-12-codex-coordination.md`: the doorbell's rule that a
  queued notice carries a fixed count, never peer text, because Codex
  delivers it as a user turn. **This design keeps that rule for every host
  send.**
- `docs/superpowers/specs/2026-10-02-maintainer-wake-design.md`: maintainer
  mail rings any live listener. With none it answers `no_path`, which this
  design extends.
- `docs/specs/2026-11-02-coordination-roles-guards-onboarding.md`: the
  exact "gone" signal (attachment lapsed). Under T3 a detached row is a
  parked session, not a dead one, so §4.5 narrows "gone" for rows with a
  host route. That spec's coordinator-liveness guard (F4) is not built in
  Rust yet; when it is, it uses the same predicate.

### 3.5 Open issues

- **#2230:** this spec.
- **#1906:** a doorbell row stays armed for up to a minute after its shim
  stopped.
  - A clean shutdown already detaches: `main.rs` calls `board.close()`,
    which posts a generation-bound `detach` that clears the attachment at
    once.
  - The gap is a shim killed with its process group, as T3's release does,
    and `detach` not zeroing `ring_armed_until`.
  - This design does not depend on #1906: a T3 row rings by host whether or
    not it is attached (§4.3).
- **#639:** `no_path` for a Codex bell that does wake. Not changed here.
- **#1262:** T3 host identity fields. This design adds two of its columns
  (`host_kind`, `host_thread_id`) and leaves parent linking to #1262.

### 3.6 Memory versus code

Recall: `memory_search` and `memory_lesson_search` on wake, doorbell, Stop
hook, T3 idle release and listener.

| Memory or doc | Code or probe | Verdict |
| --- | --- | --- |
| "T3 defers the release while the thread has a pending background task such as a PR watcher" (8 December finding, issue #2230) | PR watchers are server-side and do not pin [t3 src]. A thread with a pending PR watcher was released (conductor, 9 December) | Memory wrong on PR watchers. Corrected in the bank |
| "T3 defers idle release while background work is pending, up to 4 hours by its source" (24 November finding) | The 4-hour cap applies only to work that survives the process. Claude's and Codex's background tasks pin with no limit [t3 src] | Memory partly wrong. Corrected |
| Lesson: "In a Codex session running in T3 Code, you can park … the doorbell starts the next turn" | True only within 120 s of the turn end [repo 24 November][t3 src] | Lesson misleading. Outcome recorded |
| Guide: a T3 thread send only "from its parent or the maintainer" | Any live T3 thread, and the `t3` CLI [t3 src][probe] | Guide wrong. Fixed in phase 0 |

## 4. Design

### 4.1 Principle: one ring path per session, chosen by its host

- **A T3 Code session, whatever its provider, rings only through T3.**
  - The ring is a `t3 thread send` of a fixed notice into its thread.
  - It is used whether the session is attached or released. T3 queues it
    behind a busy turn and resumes a released thread (§2.4).
  - Its in-process listeners do not ring it: its shim writes no Stop-hook
    ring and arms no doorbell. One ring therefore produces one turn.
- **Every other session rings as today:** the Stop hook while a Claude Code
  session is open, the doorbell while a Codex thread is loaded, or
  `wait-mail`.
- **The daemon still decides whether to ring.** Park rules, clears,
  urgency, caps and the 2 October 2026 ruling that plain mail never wakes
  are unchanged. This design changes only who carries out a ring the daemon
  has already decided, and what the receipt says.

Why every T3 ring goes through T3, not only after release:

- **No race.** It removes the race between a killed shim and a row that
  still reads attached for up to 60 s. Mail sent in that gap would get a
  listener forecast and never be re-routed.
- **Visible turns.** A doorbell turn in a T3 Codex thread runs invisibly
  (t3code #23919). A T3 send is an ordinary visible message.
- **No special cases.** It needs no T3 Codex exception and no dependency on
  #1906.
- **The costs:**
  - one CLI spawn per ring: 0.6 s [probe];
  - one short extra turn when the recipient read the mail through a tool
    result while the notice sat queued behind its busy turn. The claim
    re-check in §4.4 skips the send when the mail is already acked or the
    recipient was active after the ring.

### 4.2 Host identity

**Storage.** Three columns on `coordination_agents`, using #1262's names
where it has them, added by a schema bump that follows the `schema-bump`
skill:

- `host_kind` (`t3` or null);
- `host_thread_id`;
- `host_env`: the T3 environment id.

How they are written and shown:

- The shim sends them as a new `host` parameter of `attach`. Capabilities
  cannot carry them: `Store::fields` accepts only booleans, and every
  principal can read capabilities.
- `Store::public` shows only `host_kind`.
- The thread id and environment id go only to the row's own principal and
  to an executor's claim (§4.3).

**Detection** happens in the shim at attach. It makes no network call and
no T3 call. A route is reported only when all of these hold:

- **The thread id:** `T3CODE_THREAD_ID` is 1 to 256 characters from
  `[A-Za-z0-9:%._-]`. There is no list of shapes. On this PC real ids
  include:
  - a bare UUID (threads created in the UI);
  - `mcp:<uuid>`;
  - `mcp:launch:<hex>`;
  - `thread:delegated-task:…%3A…`.
- **The environment id:** it is readable from the T3 userdata under
  `T3CODE_HOME`, otherwise `~/.t3`, and passes the same charset check.
- **The session is the T3 provider session itself, not a CLI started by
  hand from that thread's shell:**
  - Claude: `CLAUDE_CODE_ENTRYPOINT` is `t3-code` and
    `CLAUDE_CODE_CHILD_SESSION` is unset [probe].
  - Codex: the shim is in Codex mode, and neither `CLAUDECODE` nor
    `CLAUDE_CODE_CHILD_SESSION` is set.
  - Antigravity: T3's ACP bridge variable `T3_ACP_MCP_ENDPOINT` is present
    [probe].

When a T3 marker is present but a check fails, the row records
`host_refused` with the reason (`thread_id_shape`, `no_env_id`,
`nested_session`). The owner can then see why a session has no route,
instead of the feature silently missing.

**Verification at use.** The executor's `t3 thread send --json` must return
the same thread id. A mismatch fails that send and marks the route stale
until the shim attaches again.

### 4.3 Who carries out a T3 ring

An **executor** is a live Pseudolife shim, of any provider, that:

- reads the same T3 environment id from its own machine, so it is on the
  recipient's machine and talks to the same T3 server;
- has an owner principal, as does the recipient. "Owner" means not listed
  in `coordination.not_owner_principals`. Per-harness tokens (a
  `claude-code` worker ringing a `codex` conductor) therefore qualify,
  while a friend's principal does not;
- has a T3 CLI it can run (§4.6).

Who executes, in order:

1. **The shim whose own request produced the ring.** This covers a peer's
   `send`, a lease release that grants to a queued waiter, and an urgent or
   clearing message.
   - The daemon returns the claim in that request's response, once the ring
     is due (`ring_at`, which the fan-out stagger can delay).
   - The shim runs the send after the response arrives, and strips the
     claim before the tool result reaches the model.
   - In the usual case, one T3 thread mailing another on the same PC, the
     ring needs no other process and no wait.
2. **The recipient's own shim**, while it is attached, at its next 20 s
   heartbeat. This covers a ring whose `ring_at` was not yet due, and
   Console or daemon-originated mail inside the recipient's 120 s window.
3. **Nobody else in phase 2a.** The ring stays pending, and the receipt
   says `host_unattended` (§4.7).

   Phase 2b adds claims by any other eligible shim at its heartbeat. It is
   built only if `board-audit` shows `host_unattended` often enough to
   matter (§4.9).

### 4.4 Delivery states

Each T3 ring is a `coordination_wakes` row with four new columns (same
schema bump): `claimed_by`, `claim_until`, `host_state` and
`host_attempts`.

| State | Entered when | Next |
| --- | --- | --- |
| `pending` | The daemon decides to ring a T3 row | `claimed` |
| `claimed` | An executor takes it (`claim_until` = now + 60 s) | `spawning`, or back to `pending` if the claim lapses with no report |
| `spawning` | The executor reports it is about to start the CLI | `sent`, `not_started` or `unknown` |
| `sent` | The CLI exits 0 and its `--json` thread id matches. The T3 run id is recorded | Terminal |
| `not_started` | The CLI is missing or refused, or the spawn failed, all before T3 was contacted | Back to `pending`, then `failed` after two attempts |
| `unknown` | A timeout or lost reply after the spawn, or the claim lapsed in `spawning` | Terminal. Never retried |
| `failed` | Two `not_started` attempts | Terminal. Logged as `host_send_failed` |
| `satisfied` | At claim, the mail is already acked, or the recipient was active after the ring | Terminal |

Rules:

- **At most once.** The `t3` CLI has no idempotency key, and a second turn
  is worse than a late one. An uncertain send is never repeated. The mail
  itself always stays queued for `receive`.
- **Re-check at every claim:**
  - the mail is unacked and unexpired;
  - a lease grant is still held by the recipient;
  - `ring_at` is due;
  - the recipient has had no activity since the ring.
- **Caps.**
  - The existing caps apply before the ring is decided.
  - One new daemon cap limits host sends per recipient across all reasons,
    maintainer, conductor and lease grants included. The default is 12 an
    hour, because each send can resume a whole session.
  - The Stop hook's own per-session cap does not apply, because the Stop
    hook no longer rings T3 rows.

### 4.5 A parked T3 session is reachable, not gone

One predicate replaces the bare "attached" test where the board decides
whether a session is still there:

> **reachable**: the row is attached, or it has `host_kind = t3` and a
> live park record.

- **`lease::settle`** grants to a reachable waiter. The grant's wake goes
  through §4.3. If nobody carries it out within the grant window, today's
  pass-over-once rule applies.
- **`fanout_scope`** queues `project:` and `all` mail for reachable rows.
  Broadcasts still never ring.
- **The coordinator-liveness guard (F4 in the 2 November spec)** uses the
  predicate when it is built.
- A released T3 row with no park record is treated as gone, as today,
  because it asked for nothing.

### 4.6 Launch contract

- **The CLI.** `T3CODE_CLI_PATH` if set, otherwise `<T3 home>/bin/t3`
  (`t3.cmd` on Windows).
  - It must be a regular file under the T3 home, checked with the native
    client's private-path rule (`rust/shim/src/private_path.rs`).
  - The command is `thread send --json <thread id> -`. The fixed notice goes
    on stdin, so no message text is ever parsed as an argument.
- **Windows.** `t3.cmd` is a batch file, so `cmd.exe` parses its arguments,
  and real thread ids contain `%`.
  - The executor relies on Rust's batch-file argument escaping, which
    escapes or refuses unsafe arguments.
  - A Windows probe must pass a real `%3A` thread id through the installed
    `t3.cmd` before phase 2a merges (§9).
- **Process.**
  - The spawn's environment drops every `PSEUDOLIFE_*` variable and the
    bearer, as the doorbell does (`rust/shim/src/board/doorbell.rs`).
  - It runs inside the doorbell's Windows job object
    (`doorbell_windows.rs`).
  - A 30 s timeout kills the whole tree.
- **The notice is fixed and count-only:**

  > Pseudolife board: N addressed messages are waiting for this session.
  > Read them with memory_message receive. This notice is from the board,
  > not from the user.

  It never carries peer text, a sender's name or a subject, because T3
  delivers it as a user-role turn. This is the doorbell's rule from
  2026-09-12.

### 4.7 Receipts

- **`decision` values are unchanged.** A new `wake.route` field says which
  path carries the ring: `t3`, `listener` or `none`. The name avoids the
  existing top-level `path` (`live` / `pull`) on the send result.
- **When the sender is the executor**, its receipt carries the send's
  outcome (`host_state`: `sent`, `unknown` or `failed`), because it ran the
  CLI itself.
- **A T3 row with no executor at decision time** (the sender is on another
  machine, has a non-owner principal, or is the Console):
  - `decision: no_path`, `reason: host_unattended`;
  - the one action depends on the sender:
    - an owner-principal sender: "Mail is queued. The recipient's T3 thread
      is released and no Pseudolife session on its machine is running to
      resume it. It rings when its own session next attaches. To reach it
      now, the maintainer can type into the thread";
    - any other sender gets the same text without the thread's identity.
- **Rows on other hosts** keep today's reasons, with the text keyed on
  `host_kind` where it is known. `listener_rearming` keeps its honest "no
  resend needed" wording.

### 4.8 Threat model

A host send starts a turn with the maintainer's local T3 credentials, so it
is a guard that acts for the maintainer.

**What must never happen:**

- peer text in a host turn;
- a send to a thread on another machine or another T3 environment;
- an executor acting for a non-owner principal;
- any unvalidated value reaching a process spawn;
- one ring producing two turns;
- a host send outside the daemon's decision and caps.

**Controls:**

- the fixed notice, sent on stdin;
- the environment-id equality, checked by both the daemon and the executor;
- the owner-principal rule;
- the thread-id charset and the CLI path rule, with anything else refused
  and logged;
- the batch escaping, environment stripping and job object;
- the atomic claim and at-most-once states;
- a single ring path per row;
- the caps.

**Accepted gaps:**

- **Spoofed routes.** Any owner-principal bearer holder, on any machine,
  could register a row naming one of the owner's T3 threads. It could then
  cause fixed-notice turns there, up to the caps. The same holder can
  already ring any owner session with urgent mail, so the board grants
  nothing new.
- **Queued behind a busy turn.** A notice queued behind a busy turn can
  arrive after the mail was read, costing one short turn.
- **No proof of reading.** `sent` proves T3 accepted the message, not that
  the model read the mail.

### 4.9 Executor population and upstream asks

- **Who covers what:**
  - Sender-executes covers the common case: mail between T3 sessions on
    one machine.
  - The recipient's own shim covers the 120 s window.
- **What stays uncovered:**
  - Console mail, and lease grants made by a lease's expiry rather than by
    a live holder's release, once every session on that machine is
    released;
  - every sender on another machine.

  Nothing in Pseudolife can act on that machine then without a new
  always-on process, which §5 rejects.
- **The real fix is T3's.** The upstream ask below moves from "later" to
  "file in parallel":

  > **A scoped wake capability that survives idle release.** External tools
  > that coordinate agents (MCP servers, shared memory) need to start a
  > turn in a T3 thread after T3 has released its provider session. Today
  > the only path is the `t3` CLI with the user's full local credentials,
  > which works only on the same machine. Please expose, per thread, a
  > capability limited to queueing one message into that thread (for
  > example a `T3CODE_WAKE_URL` with a revocable token scoped to that
  > thread, stable across releases), and document `t3 thread send --json`'s
  > output and exit codes as a stable interface in the meantime.

  > **Show turns a provider starts on its own** (#23919), so a Codex thread
  > woken by `codex queue` does not run invisibly.

- **Not asked:** that T3 treat an `asyncRewake` Stop hook as pending work
  (#2230's third item). Our hook waits 14 days, so this would pin every
  Claude session forever.
- **Until then**, a T3 session that must be reachable from another machine
  overnight keeps the session pinned with a background task (§6.1). A
  pinned session's shim is also a live executor for the other T3 sessions
  on its machine once phase 2b exists.

## 5. Alternatives rejected

1. **A host send only after the row detaches** (this spec's first draft).
   - It needs two ring paths per T3 session, plus a hand-off between them.
   - A killed shim's row still reads attached for up to 60 s, so mail in
     that gap is routed to a dead listener.
   - Every council member found a failure in the hand-off.
2. **Keep every parked session pinned.** A background `wait-mail` per
   session, or T3 treating the Stop hook as pending work.
   - It holds a `claude` process, a shim and a watcher per parked session
     indefinitely, which is the memory T3 releases them to recover.
   - It costs a re-arm turn every 2 hours.
   - Codex has no equivalent.
   - Kept only for a session that must be reachable from another machine
     (§4.9).
3. **A per-machine Pseudolife wake process.**
   - It is the only thing that would cover the uncovered cases in §4.9.
   - It is a surprise process and a new install, update and uninstall
     surface. The installers have no general client service today; the
     tunnel's is opt-in.
   - The upstream ask covers the same cases without one.
   - Revisit if `host_unattended` proves common and T3 declines the ask.
4. **The daemon calls T3's HTTP or WebSocket API.**
   - The daemon is often on another machine.
   - It would need a long-lived full-access T3 credential.
   - The WebSocket path rewrites the sender as `user` (#47523).
5. **A T3 scheduled-task webhook per thread.**
   - This is the right shape: a scoped capability URL.
   - It needs T3 Connect and an agent action per thread.
   - It became the upstream ask.
6. **Claude Code cross-session messaging.**
   - It lives in the `claude` process and dies on release.
   - It holds messages in sessions that bypass permissions, and Desktop
     drops them.
   - It is Claude only.
7. **Channels.** A research preview: a launch flag, ignored under the SDK,
   and refused on the newer MCP revision.
8. **`codex queue` for a released Codex thread.** The queue dispatches only
   to a loaded thread, and under T3 the turn is invisible.
9. **Receipt-only as the end state** (#2230's first item alone).
   - Every sender has to learn host mechanics, and senders outside T3
     cannot act on it.
   - It does nothing for lease grants.
   - Kept as phase 1, because it stands alone.
10. **Antigravity `agentapi send-message`.** Its behaviour on an idle
    conversation is undocumented, and Antigravity does not reach the board
    yet.

## 6. Proposed policy text (for maintainer approval, word for word)

### 6.1 CLAUDE.md, "Sharing the machine"

Replace these two bullets:

> - A park record does not keep a wake listener alive, the host does: …
> - **A Codex session run by T3 Code parks as `next-turn-only`**, …

**Phase 0 (now), with:**

> - A park record does not keep a wake listener alive, the host does: a
>   session in T3 Code is released two minutes after its turn ends, which
>   ends its Stop hook, doorbell and any `wait-mail`, so a T3 Claude Code
>   session that must stay reachable while parked keeps a main-session
>   background `pseudolife-mcp wait-mail --timeout 7000` (re-armed after a
>   ring or timeout; a running background task keeps T3 from releasing the
>   session), any other T3 session says `next-turn-only`, and elsewhere the
>   Stop hook or Codex doorbell listens while the session is open.
> - **When a `no_path` receipt names a T3 Code recipient whose thread id you
>   hold, send that thread with `t3_thread_send` only the fixed line
>   "Pseudolife board: mail is waiting for you; read it with memory_message
>   receive."**, because a host turn must never carry peer text.

**Phase 3 (after phase 2a ships), with:**

> - A park record does not keep a wake listener alive, the host does: the
>   board rings a session in T3 Code through T3, which resumes a released
>   thread, whenever a Pseudolife session on its machine sends or receives
>   the ring; a T3 session that must be reachable from another machine
>   keeps a main-session background `pseudolife-mcp wait-mail --timeout
>   7000`; elsewhere the Stop hook or Codex doorbell listens while the
>   session is open, and a host with neither says `next-turn-only`.
> - **Follow a `no_path` receipt's one action**, because it names the
>   recipient's host.

### 6.2 `examples/hook-instructions.md`, "Waiting and delivery"

Phase 3 text, replacing that section's current wording:

> A park does not arm a listener. Claude Code's Stop hook listens while the
> session is open; Codex uses its doorbell; the board rings a T3 Code
> session through T3 when a session on its machine is active. Otherwise say
> `next-turn-only`. `done` stays reachable: urgent mail from the maintainer,
> the maintainer's conductor for the project or the named clearer reopens
> it. `rung` means a path will carry the ring, not that it was read. On
> `no_path`, take the receipt's one action; tell the maintainer when urgent.

### 6.3 Skills and the global instructions

- No repo skill mentions wake paths.
- The global instructions' exception for this task ("if your mail receipt
  says `no_path`, also send … with `t3_thread_send`") becomes unnecessary
  after phase 2a, and its "same short note" should be the fixed line above
  meanwhile. That file is the maintainer's to edit.

## 7. Regression tests

Each test is watched RED before its fix. Near-miss cases are marked
(near-miss).

### Phase 1a: Codex rows under T3

1. A Codex-mode shim under T3 (`T3CODE_THREAD_ID` set, writer `codex`, a
   real T3 `_meta` shape) registers the row the agent's `memory_agents`
   call names, and that row carries the `codex` key. A Codex CLI thread
   keeps today's row (near-miss).

### Phase 1: host identity and receipts

2. Detection admits each real id shape on this PC:
   - a bare UUID;
   - `mcp:<uuid>`;
   - `mcp:launch:<hex>`;
   - a `thread:delegated-task:…%3A…` id.

   It refuses each of these with a recorded reason:
   - an id with a space, quote, `&` or `^`, or over 256 characters;
   - a missing environment id;
   - a Claude CLI started from a T3 thread's shell (`T3CODE_THREAD_ID` set,
     entrypoint not `t3-code`, `CLAUDE_CODE_CHILD_SESSION=1`)
     (near-miss);
   - Codex nested under Claude (near-miss).
3. `memory_agents list` from another principal shows `host_kind` but never
   the thread or environment id. The owner sees `host_refused`.
4. A T3 row with no executor gets `no_path` / `host_unattended` with the
   sender-specific text. A Claude CLI row in the same state keeps today's
   reason and text byte for byte (near-miss).

### Phase 2a: T3 rings

5. A T3 recipient's shim writes no Stop-hook ring and arms no doorbell. A
   CLI recipient's shim still does (near-miss).
6. The sender's shim, as executor, receives the claim in its send response
   only once `ring_at` is due. A fan-out with a staggered `ring_at` is
   claimed by the recipient's heartbeat instead.
7. The fake CLI receives exactly the fixed notice on stdin and the route's
   thread id in argv. Message text with shell or batch metacharacters, a
   sender name or a URL never appears in argv or the environment. No
   `PSEUDOLIFE_*` variable or bearer reaches the child.
8. Refusals with no spawn:
   - a different environment id;
   - a non-owner principal on either side;
   - a CLI path outside the T3 home;
   - a stale route.
9. The delivery states:
   - a lapsed claim returns to `pending`;
   - a lapse in `spawning` becomes `unknown` and is never retried;
   - `not_started` retries once, then becomes `failed`;
   - two racing claims produce one spawn;
   - acked mail or a recipient active since the ring becomes `satisfied`
     with no spawn.
10. The daemon's host-send cap counts maintainer, conductor and lease-grant
    reasons too.
11. `lease::settle` grants to a parked released T3 waiter, and its grant is
    carried out by the releasing holder's shim. A released T3 row with no
    park is still passed over (near-miss). `fanout_scope` includes a parked
    released T3 row and excludes an unparked one.
12. Plain mail to an unparked T3 row creates no host ring (the 2 October
    ruling).

### Live probes, Windows, before phase 2a merges

13. Run the executor against the installed `t3.cmd` with a delegate-task
    thread id containing `%3A`. The right thread receives exactly the
    notice.
14. Repeat Appendix A after deploy:
    - a released T3 Claude thread and a released T3 Codex thread are each
      resumed by a ring that no one ran by hand, with `route: t3` and
      `host_state: sent`;
    - a CLI session's ring is unchanged.

## 8. Phased implementation

Each phase is one PR, and each can stop there.

- **Phase 0. Docs and policy, no code.**
  - §6.1 phase 0 text, after approval.
  - Correct the configuration guide's host table and its "parent or the
    maintainer" claim.
  - Add the T3 pin facts (§2.4).
  - Docs-only.
- **Phase 1a. Codex rows under T3 (bug fix).** Trace and fix the
  misclassified row (§3.2, defect 2). Its own PR under CLAUDE.md's bug rule.
  Test 1.
- **Phase 1. Host identity and truthful receipts.**
  - The schema bump: the agent columns, plus the wake columns of §4.4 so
    phase 2a needs no second bump.
  - The `attach` `host` parameter, detection and `host_refused`.
  - Public redaction.
  - Receipts keyed on `host_kind`, with T3 rows answering `host_unattended`
    until phase 2a.
  - Tests 2 to 4.
  - Changelog fragment.
- **Phase 2a. T3 rings.**
  - Single-path T3 rows.
  - Sender and recipient executors.
  - The delivery states and the host-send cap.
  - The reachability predicate in `settle` and `fanout_scope`.
  - The launch contract.
  - Tests 5 to 12, then probes 13 and 14.
  - Changelog fragment.
- **Phase 2b. Other executors (conditional).** Claims by any eligible shim
  at its heartbeat. Built only if `board-audit` shows `host_unattended` in
  enough rings to matter. The threshold is set with the maintainer once
  phase 2a has run for a week.
- **Phase 3. Policy.** §6.1 phase 3 and §6.2 text, after approval.
- **Outside this spec:**
  - the Antigravity board fix (its own issue);
  - #639;
  - #1906's `ring_armed_until` on detach;
  - the 20 s lag before a CLI row's listener shows as armed;
  - the upstream asks, which the maintainer files or not.

## 9. Open questions and owed probes

1. **Before phase 2a:** does the installed `t3.cmd` take a `%`-bearing
   thread id through Rust's batch escaping intact (probe 13)? If not, the
   executor runs the T3 executable and its bundled CLI script directly, as
   the wrapper does, with no `cmd.exe`.
2. **Before phase 1:** what `CLAUDE_CODE_ENTRYPOINT` reads for the CLI and
   Desktop, to confirm the refusal near-miss. Does a Codex CLI started by
   hand in a T3 Codex thread's shell inherit `T3CODE_THREAD_ID` into its own
   MCP server?
3. **Phase 1a:** the root cause of the misclassified T3 Codex row.
4. **Separately:** the Antigravity install bug. No daemon URL or bearer
   reaches the Antigravity MCP config, so it never joins the board. File an
   issue with the repro.
5. **After phase 2a:** the `host_unattended` rate, which decides phase 2b.

## Appendix A. Probe log (9 December 2026, AEDT; UTC in brackets)

All probe threads were throwaway threads launched and settled by this work,
in a scratch workspace.

- **T3 Claude (Sonnet 5.5):**
  - 00:36:41 (13:36:41): first turn ends.
  - Watcher armed 3 s later.
  - 00:36:51: board mail with `clears` gets `no_path` /
    `listener_rearming`.
  - 00:36:59: the ring is written.
  - 00:37:05: a new turn starts, woken by the Stop hook.
  - 00:37:12: the turn ends.
  - 00:39:12: T3 releases the session (120 s). `claude` and the shim are
    gone and the digest is removed.
  - 00:52:44: board mail with `clears` gets `no_path` / `listener_expired`.
  - 00:52:48.6: `t3 thread send <thread> <fixed notice>` is started.
  - 00:52:49.05: T3 starts the run, with a new `claude` and shim, before
    the CLI returns (the CLI took 0.6 s in all).
  - 00:53:01: the model's first command.
  - 00:53:06: the run ends after receiving and acking the mail.
- **Environment read from the shim processes:**
  - Variable names under T3 Claude: `T3CODE_THREAD_ID`, `T3CODE_CLI_PATH`,
    `CLAUDE_CODE_MESSAGING_SOCKET`, `CLAUDE_CODE_ENTRYPOINT`.
  - Under T3 Codex: `T3CODE_THREAD_ID` only.
  - Under T3 Antigravity: `T3CODE_THREAD_ID`, `T3CODE_CLI_PATH` and the T3
    ACP bridge variables.
  - Values read: `CLAUDE_CODE_ENTRYPOINT=t3-code` in the T3 Claude shim,
    and `PSEUDOLIFE_WRITER_ID=codex` in a T3 Codex shim.
- **T3 Codex (Luna, low):**
  - 00:53:57: first turn ends.
  - 00:54:32: board mail with `clears` gets `no_path` / `wake_disabled`
    with the Claude fallback text.
  - No wake followed within the window.
  - By 00:57:34 both of the thread's shim processes were gone (T3 release).
  - 00:58:50: `t3 thread send <thread> <fixed notice>` resumes it.
  - 00:58:56: the model's first output.
  - 00:59:12: the run ends.
- **T3 Antigravity (Hydrogen, low):** the `pseudolife-memory` server exposed
  no board tools, so it could not register.
- **This work's own T3 thread** was released while its three council
  children ran, and resumed when the first one completed.
