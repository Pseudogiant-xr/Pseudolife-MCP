# Board wake across hosts

Board mail is meant to wake a parked agent session when a peer sends what it
is waiting for. Today that wake lives inside the recipient's own process: a
Claude Code Stop hook, a Codex doorbell, or a `wait-mail` command. Any host
that reclaims idle sessions kills it, and T3 Code does so 120 s after every
turn. This spec maps how each host we support keeps, kills and restarts
sessions. It proposes that the board record which host each session runs
in. For a T3 Code session, every ring goes through T3's own `t3 thread send`,
which resumes a released thread. A Pseudolife client on the same machine
runs it: the one whose own request caused the ring, or the recipient's own
while it is still attached. The client and the daemon agree on the switch
at attach, so mixed versions never ring twice or not at all. A sender's
receipt then says truthfully what will happen to the ring.

Status: design for a maintainer ruling. Refs #2230. Nothing here is
implemented. Section 6 is proposed policy text and merges only after the
maintainer approves it word for word. A three-model council's final scores
were 8 to 8.5 out of 10: phases 0 to 1 are approved as written, and §10
lists what phase 2a still needs before it is built.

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
    approval. A held message expires after a configurable deadline (5
    minutes by default), and an explicit hold does not expire [doc].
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
    - Probe: T3 started the released thread's run 0.45 s after the CLI was
      invoked, before the CLI returned; the CLI took 0.6 s in all.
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
  - Its `mcp_config.json` matches the guide's manual Antigravity block
    (`docs/guide/providers.md`): `PSEUDOLIFE_MCP_NO_SPAWN=1` and a writer
    id, with no daemon URL or token file, and no installer writes or repairs
    it. The server's own instructions say the daemon "did not answer when
    this session started".
  - Tracked as #2233. Until it is fixed, Antigravity rows do not exist, so
    nothing in §4 applies to them.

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
  becomes once its shim detaches:
  - `lease::settle` (`rust/daemon/src/board/lease.rs`) grants only to a
    registered waiter (`credential_hash IS NOT NULL`, which `detach` does
    not clear) whose attachment lease or last activity is less than 60 s
    past (`lease_until > now - 60` or `last_activity > now - 60`). A
    released T3 waiter therefore stays eligible for up to 60 s after its
    shim detaches, and is passed over after that;
  - `fanout_scope` (`rust/daemon/src/board/mail.rs`) queues `project:` and
    `all` mail only for attached rows active within the last 3 hours
    (`ATTACHED_IDLE_WINDOW`);
  - `Store::roster_read` lists a row with no live attachment only while its
    last activity is within 1 hour (`ACTIVE_WINDOW`), against 3 hours for an
    attached row, so a released parked session drops off
    `memory_agents list` after an hour.
- Client-supplied capabilities must be booleans, at most eight
  (`Store::fields`); the daemon itself writes the numeric
  `ring_armed_until`. `Store::public` shows every capability to every
  principal on `memory_agents list`.
- Owner principals are computed by `console::owner_principals`
  (`rust/daemon/src/board/console.rs`): environment principals not in
  `coordination.not_owner_principals`, owned stored principals (only while
  the principal store is fresh), and `maintainer`, never `daemon`. An
  invited friend's stored principal is not owned, and is not in
  `not_owner_principals` either.
- Urgent mail to an unparked row with a `codex` key takes the `attention`
  branch (`wake_decision`, `rust/daemon/src/board/wake.rs`): it answers
  `no_path` / `no_steer_path` instead of ringing, because `codex queue`
  cannot steer a busy thread.
- Lease grants are made inside `settle`, which runs from the freeing
  request and also from prune, the roster read and the leases listing
  (`settle_due`). `dispatch` then runs `drain_lease_grants_locked`, which
  finds committed grants and sends their wakes with the daemon as sender,
  before every action except `history` and again after `lease`, `release`,
  `agents` and `leases`, all before the response returns
  (`rust/daemon/src/board/dispatch.rs`, `rust/daemon/src/board/notice.rs`).
  A drain can find a grant some earlier request made, and the grant's wake
  is not in any response today.
- `wait-mail` returns only when the shim's `.ring` file advances past the
  shown watermark (`wait` in `rust/shim/src/cli/wait_mail.rs`); mail alone
  does not end it.
- Defects this work observed:
  1. **A T3 Claude row reads `no_path` / `listener_rearming` for about
     20 s after each turn end even when the ring will fire.** The watcher
     was armed 3 s after the turn. The daemon only learns
     `ring_armed_until` at the next heartbeat. The ring then fired 14 s
     after the send [probe].
  2. **A T3 Codex probe row answered `wake_disabled` with the Claude
     fallback text and `t3_thread_send` in its paths** [probe].
     - The doorbell had not armed, and the row carried no `codex` key.
     - A shim in Codex mode never registers a row without that key: when
       it cannot resolve a thread id it registers nothing
       (`rust/shim/src/board.rs`). So the row came from a shim not in Codex
       mode. The writer `codex` [probe] is necessary but not sufficient:
       Codex mode also needs the shim to be neither shared-host nor channel
       (`Options::from_lookup`), and two shim processes served that thread.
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
  parked session, not a dead one, so §4.6 narrows "gone" for rows with a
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
    not it is attached (§4.1).
- **#639:** `no_path` for a Codex bell that does wake. Not changed here.
- **#1262:** T3 host identity fields. This design adds two of its columns
  (`host_kind`, `host_thread_id`) and leaves parent linking to #1262.

### 3.6 Memory versus code

Recall: `memory_search` and `memory_lesson_search` on wake, doorbell, Stop
hook, T3 idle release and listener.

| Memory or doc | Code or probe | Verdict |
| --- | --- | --- |
| "T3 defers the release while the thread has a pending background task such as a PR watcher" (8 December finding, issue #2230) | PR watchers are server-side and do not pin [t3 src]. A thread with a pending PR watcher was released (conductor, 9 December) | Memory wrong on PR watchers. The cortex fact is corrected; the stored 8 December entry still carries the old wording and is superseded by a later entry |
| "T3 defers idle release while background work is pending, up to 4 hours by its source" (24 November finding) | The 4-hour cap applies only to work that survives the process. Claude's and Codex's background tasks pin with no limit [t3 src] | Memory partly wrong. Corrected |
| Lesson: "In a Codex session running in T3 Code, you can park … the doorbell starts the next turn" | True only within 120 s of the turn end [repo 24 November][t3 src] | Lesson misleading. Outcome recorded |
| Guide: a T3 thread send only "from its parent or the maintainer" | Any live T3 thread, and the `t3` CLI [t3 src][probe] | Guide wrong. Fixed in phase 0 |

## 4. Design

### 4.1 Principle: one ring path per session, agreed at attach

- **A T3 Code session whose route the daemon admits rings only through T3.**
  - The ring is a `t3 thread send` of a fixed notice into its thread,
    whether the session is attached or released. T3 queues it behind a
    busy turn and resumes a released thread (§2.4).
  - Its in-process listeners stand down: its shim writes no `.ring` and
    arms no doorbell. One ring therefore produces one turn, and a Codex
    turn is visible in T3.
- **Every other session rings as today:** the Stop hook while a Claude Code
  session is open, the doorbell while a Codex thread is loaded, or
  `wait-mail`.
- **The daemon still decides whether to ring.** Park rules, clears,
  urgency, caps and the 2 October 2026 ruling that plain mail never wakes
  are unchanged. This design changes who carries out a ring the daemon has
  decided, and what the receipt says.

**Agreement, not assumption.** The shim and the daemon deploy separately,
and running sessions keep their old shims, so the switch is negotiated:

- A shim that implements this section sends `host` at attach with
  `stand_down: true` (§4.2). The daemon answers `ring_via: "t3"` only to
  that, and only for an admitted route.
- The shim stands down only on that answer. `ring_via` is repeated in
  every heartbeat reply, and a reply without it re-arms the listeners at
  once.
- An older daemon refuses the unknown `attach` parameter
  (`rust/daemon/src/board/dispatch.rs` lists the accepted ones). The shim
  then attaches again without it, once per process, and keeps its
  listeners.

| Shim | Daemon | Result |
| --- | --- | --- |
| Before this design | Phase 2a | No `host` sent: listeners as today. Never receives a claim (§4.4) |
| Phase 1 (reports `host`, no `stand_down`) | Phase 2a | No `ring_via`: listeners as today |
| Phase 2a | Before phase 1, or rolled back | Attach refused, retried without `host`, or a heartbeat reply without `ring_via`: listeners as today |
| Phase 2a | Phase 2a, route refused | Listeners as today; the row shows `host_refused` |
| Phase 2a | Phase 2a, route admitted | T3 path only |

**`wait-mail` on a T3 row.** `wait-mail` ends only when the `.ring` file
advances (§3.2), and a stood-down shim writes none. On a T3 row it is
therefore a pin and nothing else: it keeps the session alive so the
session's own shim stays attached and carries the ring through T3 (§4.3),
and it returns at its timeout. §6 says so.

### 4.2 Host identity and the local route binding

**Storage** (phase 1 schema bump, by the `schema-bump` skill): on
`coordination_agents`, `host_kind` (`t3` or null), `host_thread_id`,
`host_env` (the T3 environment id), `host_generation` and `host_refused`.
They arrive as the `attach` parameter `host`, because client capabilities
must be booleans and are public. `Store::public` shows only `host_kind`;
the thread and environment ids go only to the row's own principal, to owner
senders' receipts (§4.8) and to an executor's claim.

**Detection** happens in the shim at attach, with no network or T3 call.
A route is reported only on positive recognition:

- **The thread id:** `T3CODE_THREAD_ID` is 1 to 256 characters from
  `[A-Za-z0-9:%._-]`. There is no list of shapes; real ids include a bare
  UUID, `mcp:<uuid>`, `mcp:launch:<hex>` and `thread:delegated-task:…%3A…`.
- **The environment id** is readable from the T3 userdata under
  `T3CODE_HOME`, otherwise `~/.t3`, and passes the same check.
- **The session is T3's provider session itself**, not a CLI started by
  hand from a thread's shell, which inherits `T3CODE_THREAD_ID`:
  - Claude: `CLAUDE_CODE_ENTRYPOINT` is `t3-code` and
    `CLAUDE_CODE_CHILD_SESSION` is unset [probe].
  - Antigravity: `T3_ACP_MCP_ENDPOINT` is present [probe], and no Claude
    or Codex marker is.
  - Codex: no positive marker is known. §9 question 2 is probed before
    phase 1. If no signal tells T3's Codex session from a `codex` started
    in its shell, T3 Codex rows report `host_refused: no_marker` and keep
    today's doorbell, and §4.11 asks T3 for a marker.
- **A subagent row** (one with a parent agent) never carries a route.

**One live route per thread.** The daemon admits a route only if no other
reachable row (§4.6) holds the same `(host_env, host_thread_id)`. A later
claimant gets `host_refused: duplicate_route`. The same row re-attaching
after a release keeps its route.

**The local binding.** When the daemon admits a route, it increments
`host_generation`, and the shim writes
`<Pseudolife state dir>/t3-routes/<agent id>` holding the agent id, thread
id, environment id and generation, under the native client's private-path
rule (`rust/shim/src/private_path.rs`). An executor dispatches only when
this file exists on its own machine and matches the claim exactly. A route
registered from another machine has no file here, so no executor acts on
it, whatever the daemon holds.

Refusal reasons (`thread_id_shape`, `no_env_id`, `nested_session`,
`no_marker`, `duplicate_route`) are stored, so the owner can see why a
session has no route.

### 4.3 Executors

**Declaring.** Any shim, of any provider, nested or not, that finds a
usable T3 CLI (§4.7) and a readable environment id sends `executor:
{env}` at attach (phase 2a column `executor_env`). This is independent of
`host`: a Claude Code CLI session or a headless reviewer on the same PC can
execute. The daemon ignores the field unless the row's principal is an
owner principal by `console::owner_principals`, which fails closed when
the principal store is not fresh and never includes `daemon` (§3.2).

**Who executes a ring** (phase 2a), each only if it declared the ring's
environment:

1. **The originating shim:** the shim whose request produced the ring. That
   is a `send`, or the `lease`, `release` or `agents` request whose
   post-action drain made a lease grant (§3.2).
   - It receives the claim in that response if `ring_at` is due.
   - It keeps the right to claim that ring on its later requests and
     heartbeats, so a ring delayed by the fan-out stagger is not
     orphaned.
2. **The recipient's own shim** while attached, at its 20 s heartbeat.

A non-owner sender's shim never executes. A ring it caused can still be
carried by the recipient's own shim.

**Phase 2b**, built only if `board-audit` shows `host_unattended` often
enough to matter: any declared executor in the environment, at its
heartbeat.

### 4.4 Wire contract

- **Claims ride on responses** to `send`, `lease`, `release`, `agents` and
  `heartbeat`, and only to rows with a declared executor, as
  `host_claims: [{wake_id, token, agent_id, thread_id, env, generation,
  count}]`.
  - `drain_lease_grants_locked` returns the grants it made, so dispatch can
    attach their claims to the caller's response.
  - The shim removes `host_claims` from every tool result before the model
    sees it. Older shims and direct HTTP clients never declared, so they
    never receive one.
- **`host_report {wake_id, token, state, run_id?, error?}`** is a new
  board action.
  - `state: spawning` is the fence: it succeeds only if the token is the
    current claim's, the claim has not lapsed and the route generation is
    unchanged. The shim starts the CLI only after it succeeds.
  - Then exactly one of `sent`, `unknown`, `not_started` or `rejected`.
- **Execution is the shim's, not the tool call's.** The CLI runs in a task
  the shim owns, so a cancelled MCP request does not cancel it. The shim
  waits up to 2 s for the outcome to put in the receipt; after that the
  receipt says `host_state: spawning` and the report follows.
- **Replays.** A `send` replayed with the same `request_id` returns the
  stored receipt and issues no claim.

### 4.5 Delivery states, coalescing and fencing

Each T3 ring is a `coordination_wakes` row with new columns (phase 2a
bump): `claimed_by`, `claim_token`, `claim_until`, `host_state`,
`host_attempts`, `retry_at`, `coalesced_into`.

| State | Entered when | Next |
| --- | --- | --- |
| `pending` | The daemon decides to ring a T3 row | `claimed`, `satisfied` |
| `claimed` | An eligible executor takes it (`claim_until` = now + 60 s) | `spawning`; back to `pending` if the claim lapses |
| `spawning` | The fenced report succeeds | `sent`, `unknown`, `not_started`, `rejected` |
| `sent` | The CLI exits 0 and its `--json` thread id matches. The run id is stored | Terminal |
| `unknown` | Timeout or lost reply after the spawn, or the claim lapsed in `spawning` | Terminal. Never retried |
| `not_started` | The CLI was missing, refused or moved, the spawn failed, or the T3 server was unreachable, all before T3 accepted anything | `pending` with `retry_at` backoff (20 s, doubling to 10 min); `failed` after three local faults. An unreachable server is not a fault and retries until the ring's purpose is gone |
| `rejected` | T3 answered and refused: thread not found or archived | Terminal. The route is marked stale until the row attaches again |
| `failed` | Three local faults | Terminal, logged |
| `satisfied` | The ring's purpose is gone, or it was coalesced | Terminal |
| `capped` | The host-send cap is reached | Terminal, logged |

**Satisfied** is decided at every claim from the mail and grant, never
from activity, because an attach, a heartbeat or an unrelated send all
advance `last_activity` before anything is read:

- every message the ring is for is acknowledged or expired;
- for a lease grant, the recipient no longer holds the grant;
- `serve_wake`'s existing filters now refuse it (done-park reopen rules,
  `park_authorized`);
- **coalesced:** the recipient has another host send `claimed`,
  `spawning`, `sent` or `unknown` and has not called `memory_message
  receive` since (phase 2a column `last_receive_at`). One notice brings it
  to `receive`, which returns all its mail.

Claims are offered through `serve_wake`'s selection (privileged first, one
per recipient), so there is at most one in-flight host send per recipient.

**Caps.** The existing caps apply before the ring is decided. One new
daemon cap counts sends that reached `spawning`, per recipient row and per
`(host_env, host_thread_id)`, across all reasons (maintainer, conductor and
lease grants included). The default is 12 an hour, because each send can
resume a whole session.

### 4.6 Reachability: lease grants and the roster

A released T3 row with a live park is a parked session, not a dead one, but
it is reachable only when an executor is in hand.

- **`lease::settle`** keeps its query and adds one branch. It may grant to
  a waiter with `host_kind = t3` and a live park when the request running
  the settle comes from a declared executor in that waiter's environment.
  That executor then receives the grant's claim (§4.3, item 1). Otherwise
  it skips that waiter and keeps its ticket, so a lease is never held for
  a T3 waiter that nobody can ring.
- **`Store::roster_read`** keeps listing a released row with `host_kind =
  t3` while its park is live, instead of dropping it after an hour.
- **`fanout_scope` is unchanged.** Whether released T3 rows should receive
  `project:` and `all` mail is its own question (§9).
- **The coordinator-liveness guard (F4)** gets its own design when it is
  built.
- **The Codex `attention` branch** (§3.2) excludes `host_kind = t3`,
  because `t3 thread send` queues safely behind a busy turn.

### 4.7 Launch contract

- **The CLI.** `T3CODE_CLI_PATH` if set, otherwise `<T3 home>/bin/t3`
  (`t3.cmd` on Windows).
  - It must be a regular file under the T3 home, checked with the
    private-path rule. A shim that finds no such file does not declare
    itself an executor. A guard refuses what it does not recognise.
  - The command is `thread send --json <thread id> -`. The fixed notice goes
    on stdin, so no message text is ever an argument.
- **Windows.** `t3.cmd` is a batch file, so `cmd.exe` parses its
  arguments, and real thread ids contain `%`. The executor relies on Rust's
  batch-file argument escaping, and probe 20 must pass a real `%3A` id
  through the installed wrapper before phase 2a merges (§9).
- **Process.**
  - The spawn's environment drops every `PSEUDOLIFE_*` variable and the
    bearer, as the doorbell does (`rust/shim/src/board/doorbell.rs`).
  - It runs inside the doorbell's Windows job object
    (`doorbell_windows.rs`).
  - A 30 s timeout kills the tree.
- **Exit codes and `--json` output** map to §4.5's states only after
  §9 question 3 is probed. Until then, any non-zero exit after the spawn is
  `unknown`.
- **The notice is fixed and count-only:**

  > Pseudolife board: N addressed messages are waiting for this session.
  > Read them with memory_message receive. This notice is from the board,
  > not from the user.

  It never carries peer text, a sender's name or a subject, because T3
  delivers it as a user-role turn. This is the doorbell's rule from
  2026-09-12.

### 4.8 Receipts

The receipt says what happened to this ring, and nothing the daemon cannot
know. A new field `wake.route` (`t3`, `listener` or `none`) names the
path; the name avoids the send result's existing top-level `path`. One new
`decision` value, `pending`, means a path exists and holds the ring, and
the sender has nothing to do.

| Case (T3 row, ring decided) | `decision` | `reason` | Sender's one action |
| --- | --- | --- | --- |
| The sender executed; `sent` or `spawning` | `rung` | | None. `host_state` says which |
| The sender executed; `unknown` | `rung` | | None. Do not resend |
| The sender executed; `rejected` or `failed` | `no_path` | `host_send_failed` | As for `host_unattended` |
| The sender cannot execute, but the recipient's own shim is attached | `pending` | `recipient_executor` | None |
| No eligible executor now | `no_path` | `host_unattended` | See below |
| Capped | `capped` | | None |

- **`host_unattended` text:** "Mail is queued. No connected Pseudolife
  session can ring this recipient's T3 Code thread now. The ring waits
  until one can: the recipient's own session attaching, or a send from a
  session on its machine."
  - An owner sender gets the thread and environment ids, and the action:
    "If your T3 Code can reach this thread, send it only the fixed line
    `Pseudolife board: mail is waiting for you; read it with
    memory_message receive.` with `t3_thread_send`. Otherwise tell the
    maintainer if it is urgent."
  - Any other sender gets the same text without the ids or the
    `t3_thread_send` action.
- **The audit sees what the receipt cannot.** A `pending` ring still
  unclaimed after two recipient heartbeats, or whose recipient detaches
  first, is relabelled `host_unattended` in `coordination_wakes`, so
  `board-audit` counts it toward the phase 2b decision.
- **Rows without a T3 route** keep today's decisions and reasons, with text
  keyed on `host_kind` where it is known. `listener_rearming` keeps its "no
  resend needed" wording.

### 4.9 The hard cases, walked through

1. **Unrelated activity.** A recipient re-attaches, or sends unrelated mail,
   between the ring decision and the claim. Neither acknowledges the
   milestone, so the claim proceeds.
2. **Two quick sends to two released peers.** The first ring is due, so the
   worker's shim claims it in the response and sends. The second is
   staggered; the worker's shim claims it at its first heartbeat after
   `ring_at`. If the worker's session ends first, the ring stays `pending`
   and the audit records `host_unattended`.
3. **Three workers finish while the conductor is resuming.** The first send
   reaches `sent`. The next two are coalesced into it until the conductor
   calls `receive`, so the conductor takes one turn, not three.
4. **A hard kill 110 s after the turn.** A sender on another machine gets
   `pending` / `recipient_executor`. If the recipient's heartbeat claims
   before the release, the send starts a turn. If not, the ring stays
   pending, and the audit records `host_unattended`.
5. **Mixed versions.** See the table in §4.1. No combination produces both
   a listener ring and a host send, and no combination drops today's
   listener.
6. **A conductor broadcast.** Fan-out and its per-recipient decisions are
   unchanged. Each T3 recipient's ring goes through §4.3, coalescing and
   the cap.
7. **T3 closed.** The CLI cannot reach the server: `not_started`, retried
   with backoff while the mail is unacknowledged and unexpired.
8. **A lease freed while the only waiter is a released T3 session.** The
   freeing request comes from a declared executor on its machine, so the
   grant is made and that executor carries its ring. A lease expiry with
   no such request skips the waiter and keeps its ticket.

### 4.10 Threat model

A host send starts a turn with the maintainer's local T3 credentials, so it
is a guard that acts for the maintainer.

**What must never happen:**

- peer text in a host turn;
- a send to a thread on another machine or T3 environment, or to a thread
  whose row did not register from this machine;
- an executor acting for a non-owner principal;
- an unvalidated value reaching a process spawn;
- one ring producing two turns, or two executors spawning for one ring;
- a host send outside the daemon's decision and caps.

**Controls:**

- the fixed notice on stdin;
- the environment-id match and the local route binding;
- `console::owner_principals`, failing closed;
- positive host recognition, one live route per thread, and no routes on
  subagent rows;
- the thread-id charset and CLI-path rule, with anything else refused;
- batch escaping, environment stripping and the job object;
- the attach agreement, the fenced `spawning` report, at-most-once states,
  coalescing and the caps.

**Accepted gaps:**

- A process of the same OS user can write a local binding for any of its
  own threads. It can already run the `t3` CLI itself, so this grants
  nothing.
- A notice queued behind a busy turn can arrive after the mail was read,
  costing one short turn.
- `sent` proves T3 accepted the message, not that the model read the mail.

### 4.11 Executor population and upstream asks

- **Covered:**
  - mail between sessions on one machine, by the originating shim;
  - the recipient's own 120 s window, and any time it is pinned (§6);
  - lease grants freed by a session on the waiter's machine.
- **Uncovered** until phase 2b or upstream:
  - Console mail and lease expiries once every session on that machine is
    released;
  - every sender on another machine, unless the recipient is pinned.

  Nothing in Pseudolife can act on that machine then without a new
  always-on process, which §5 rejects.
- **Upstream asks, filed in parallel with phase 1:**

  > **A scoped wake capability that survives idle release.** External tools
  > that coordinate agents (MCP servers, shared memory) need to start a
  > turn in a T3 thread after T3 has released its provider session. Today
  > the only path is the `t3` CLI with the user's full local credentials,
  > which works only on the same machine. Please expose, per thread, a
  > capability limited to queueing one message into that thread (for
  > example a `T3CODE_WAKE_URL` with a revocable token scoped to that
  > thread, stable across releases), and document `t3 thread send --json`'s
  > output and exit codes as a stable interface in the meantime.

  > **Mark the provider session's own environment.** Set a variable (for
  > example `T3CODE_PROVIDER_SESSION=1`) only in the environment T3 gives a
  > provider session's MCP servers, not in its tool shells, so a tool can
  > tell T3's session from a CLI the user started inside a thread.

  > **Show turns a provider starts on its own** (#23919), so a Codex thread
  > woken by `codex queue` does not run invisibly.

- **Not asked:** that T3 treat an `asyncRewake` Stop hook as pending work
  (#2230's third item). Our hook waits 14 days, so this would pin every
  Claude session forever.

## 5. Alternatives rejected

1. **A host send only after the row detaches** (this spec's first draft).
   It needs two ring paths per T3 session and a hand-off between them; a
   killed shim's row reads attached for up to 60 s, and every council
   member found a failure in the hand-off.
2. **Keep every parked session pinned** (a background `wait-mail` per
   session, or T3 treating the Stop hook as pending work).
   - It holds a provider process, a shim and a watcher per parked session,
     the memory T3 releases them to recover, and costs a re-arm turn every
     2 hours. Codex has no equivalent.
   - Kept only for a session that must be reachable from another machine
     (§6).
3. **A per-machine Pseudolife wake process.**
   - It is the only thing that would cover §4.11's uncovered cases, but it
     is a surprise process and a new install, update and uninstall surface.
   - The upstream ask covers the same cases without one. Revisit if
     `host_unattended` proves common and T3 declines.
4. **The daemon runs the send.**
   - The default install runs the daemon in a container with no access to
     the host's T3 CLI or home, and a daemon on another machine is common.
   - Driving T3's HTTP or WebSocket API instead would need a long-lived
     full-access T3 credential, and the WebSocket path rewrites the sender
     as `user` (#47523).
5. **A T3 scheduled task.**
   - A webhook trigger per thread is the right shape, but needs T3 Connect
     and an agent action per thread. It became the upstream ask.
   - A thread-bound interval task (no webhook) is deferred, not rejected.
     It would keep a park reachable from anywhere with no held process, at
     the cost of polling latency and one resume turn per interval. Whether
     it runs without Connect and resumes a released thread is §9 question
     6.
6. **Claude Code cross-session messaging.** It lives in the `claude`
   process and dies on release, held messages expire by default, and it is
   Claude only.
7. **Channels.** A research preview: a launch flag, ignored under the SDK.
8. **`codex queue` for a released Codex thread.** It dispatches only to a
   loaded thread, and under T3 the turn is invisible.
9. **Receipt-only as the end state** (#2230's first item alone). Senders
   outside T3 cannot act on it, and it does nothing for lease grants. Kept
   as phase 1.
10. **Antigravity `agentapi send-message`.** Its behaviour on an idle
    conversation is undocumented, and Antigravity does not reach the board
    yet.
11. **Changing fan-out for released rows here.** Cut as scope: broadcasts
    rarely ring, and the 3-hour activity window and 50-recipient limit are
    their own design (§9).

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
> - **When a `no_path` receipt other than `listener_rearming` names a
>   recipient you know runs in T3 Code and whose thread id you hold, send
>   that thread with `t3_thread_send` only the fixed line "Pseudolife board:
>   mail is waiting for you; read it with memory_message receive."**,
>   because a host turn must never carry peer text.

**Phase 3 (after phase 2a ships), with:**

> - A park record does not keep a wake listener alive, the host does: the
>   board rings a session in T3 Code through T3, which resumes a released
>   thread, when a Pseudolife session on its machine sends the mail or is
>   still attached; a T3 session that must be reachable from another
>   machine keeps a main-session background `pseudolife-mcp wait-mail
>   --timeout 7000`, which there only keeps the session alive and returns
>   at its timeout; elsewhere the Stop hook or Codex doorbell listens while
>   the session is open, and a host with neither says `next-turn-only`.
> - **Follow a `no_path` receipt's one action, and take none on `rung` or
>   `pending`**, because the receipt names the recipient's host.

### 6.2 `examples/hook-instructions.md`, "Waiting and delivery"

Phase 3 text, replacing that section's current wording:

> A park does not arm a listener. Claude Code's Stop hook listens while the
> session is open; Codex uses its doorbell; the board rings a T3 Code
> session through T3 when a session on its machine sends or it is still
> attached. Otherwise say `next-turn-only`. `done` stays reachable: urgent
> mail from the maintainer, the maintainer's conductor for the project or
> the named clearer reopens it. `rung` means a path will carry the ring,
> not that it was read, and `pending` means one holds it. On `no_path`,
> take the receipt's one action; tell the maintainer when urgent.

### 6.3 Skills, tool text and the global instructions

- No repo skill mentions wake paths.
- `memory_message`'s description lists the receipt decisions; phase 2a adds
  `pending` there. That is product text, not policy.
- The global instructions' exception for this task ("if your mail receipt
  says `no_path`, also send … with `t3_thread_send`") becomes unnecessary
  after phase 2a, and its note should meanwhile be the fixed line above.
  That file is the maintainer's to edit.

## 7. Regression tests

Each test is watched RED before its fix. Near-miss cases are marked
(near-miss).

### Phase 1a: Codex rows under T3

1. A Codex-mode shim under T3 registers the row the agent's
   `memory_agents` call names, and that row carries the `codex` key. A
   Codex CLI thread keeps today's row (near-miss).

### Phase 1: host identity and receipts

2. Detection admits a bare UUID, `mcp:<uuid>`, `mcp:launch:<hex>` and a
   `thread:delegated-task:…%3A…` id from a T3 Claude session. It refuses,
   with the stored reason:
   - an id with a space, quote, `&` or `^`, or over 256 characters;
   - a missing environment id;
   - a Claude CLI started from a T3 thread's shell (entrypoint not
     `t3-code`, `CLAUDE_CODE_CHILD_SESSION=1`) (near-miss);
   - a T3 Codex session while no positive marker exists (`no_marker`);
   - a subagent row (near-miss).
3. A second row naming a live route gets `duplicate_route`. The same row
   re-attaching after a release keeps its route (near-miss).
4. Admission writes the local binding with the new generation; a
   re-admission replaces it.
5. `memory_agents list` from another principal shows `host_kind` but never
   the ids. The owner sees `host_refused`.
6. A detached T3 row gets `no_path` / `host_unattended` with the
   sender-specific text. An attached T3 Claude row keeps today's listener
   decision byte for byte (near-miss), and so does a Claude CLI row.

### Phase 2a: T3 rings

7. **Agreement and skew.** A shim stands down only on `ring_via: "t3"`. A
   phase 1 shim without `stand_down` keeps its listeners. A heartbeat reply
   without `ring_via` re-arms them. An attach refused for `host` is retried
   without it, once.
8. **Executors.** A Claude CLI shim on the same PC that declared the
   environment receives its own send's claim. A non-owner principal's
   declaration is ignored, including an invited friend's stored principal
   (near-miss). An undeclared shim receives no `host_claims`.
9. **Binding.** A claim whose route has no matching local binding file, or
   a stale generation, is refused with no spawn.
10. **Claims and the fence.**
    - The originating shim gets a due claim in its response, and a
      staggered one at its first heartbeat after `ring_at`.
    - A lease release by a declared executor returns the grant's claim.
    - Two racing claims produce one spawn.
    - A claimant that pauses past `claim_until` and resumes after a
      successor claimed is refused at `spawning`.
    - `host_claims` never reaches a tool result.
11. **The spawn.** The fake CLI receives exactly the fixed notice on stdin
    and the thread id in argv. Message text with shell or batch
    metacharacters never reaches argv or the environment, and no
    `PSEUDOLIFE_*` variable or bearer reaches the child. A cancelled tool
    call does not cancel the spawn.
12. **States.**
    - A lapse in `claimed` returns to `pending`; a lapse in `spawning`
      becomes `unknown` and is never retried.
    - Three local faults become `failed`; an unreachable server keeps
      retrying with backoff.
    - A refusal by T3 becomes `rejected` and marks the route stale.
13. **Satisfied by mail, not activity.** A re-attach or an unrelated send
    between decision and claim does not satisfy the ring (near-miss). An
    acknowledged message, an expired one or a lost grant does.
14. **Coalescing.** Three rings to one recipient produce one spawn until it
    calls `receive`; a ring after that `receive` spawns again.
15. **Caps.** The host-send cap counts maintainer, conductor and lease-grant
    reasons, and is shared by two rows naming one thread.
16. **Reachability.** `settle` grants to a parked released T3 waiter when a
    declared executor in its environment frees the lease, and skips it,
    keeping its ticket, when the lease expires with no executor. A
    released T3 row without a park is still passed over (near-miss). The
    roster keeps a parked released T3 row beyond an hour.
17. **`attention`.** Urgent mail to an unparked T3 Codex row rings through
    T3. An unparked Codex CLI row still gets `no_steer_path` (near-miss).
18. **Receipts.** Each row of §4.8's table, and the audit relabelling of an
    unclaimed `pending` ring.
19. Plain mail to an unparked T3 row creates no host ring (the 2 October
    ruling).

### Live probes, Windows, before phase 2a merges

20. The executor, against the installed `t3.cmd`, with a delegate-task
    thread id containing `%3A`: the right thread receives exactly the
    notice.
21. Appendix A repeated after deploy: a released T3 Claude thread is
    resumed by a ring nobody ran by hand, with `route: t3` and `host_state:
    sent`; a CLI session's ring is unchanged.

## 8. Phased implementation

Each phase is one PR and can stop there.

- **Phase 0. Docs and policy, no code.**
  - §6.1 phase 0 text, after approval.
  - Correct the configuration guide's host table and its "parent or the
    maintainer" claim, and add the T3 pin facts (§2.4).
- **Phase 1a. Codex rows under T3 (bug fix).** Trace and fix the
  misclassified row (§3.2, defect 2), in its own PR under CLAUDE.md's bug
  rule. Test 1.
- **Phase 1. Host identity and truthful receipts.**
  - A schema bump for the `coordination_agents` columns only.
  - The `attach` `host` parameter, detection, refusal reasons, one route
    per thread and the local binding.
  - Public redaction.
  - Receipts change only for detached T3 rows. Attached rows keep today's
    listener forecasts.
  - Tests 2 to 6, and a changelog fragment.
- **Phase 2a. T3 rings.**
  - A second schema bump: the wake columns, `executor_env` and
    `last_receive_at`.
  - The attach agreement and stand-down.
  - Executors, the wire contract and the fence.
  - The states, coalescing and the cap.
  - `settle`, the roster and the `attention` exclusion.
  - The launch contract and the `pending` decision.
  - Tests 7 to 19, then probes 20 and 21, and a changelog fragment.
- **Phase 2b. Other executors (conditional).** Claims by any declared
  executor at its heartbeat. Built only if `board-audit` shows
  `host_unattended` often enough to matter, with the threshold set with the
  maintainer after a week of phase 2a.
- **Phase 3. Policy.** §6.1 phase 3 and §6.2 text, after approval.
- **Outside this spec:**
  - fan-out to released rows;
  - F4;
  - #639;
  - #1906's `ring_armed_until` on detach;
  - the 20 s lag before a CLI row's listener shows as armed;
  - the Antigravity board fix (#2233);
  - the upstream asks, which the maintainer files or not.

## 9. Open questions and owed probes

1. **Before phase 2a:** does the installed `t3.cmd` take a `%`-bearing
   thread id through Rust's batch escaping intact (probe 20)? If not, the
   executor runs T3's executable and bundled CLI script directly, as the
   wrapper does, with no `cmd.exe`.
2. **Before phase 1:**
   - What does `CLAUDE_CODE_ENTRYPOINT` read for the CLI and Desktop?
   - Is there any signal that tells T3's Codex provider session from a
     `codex` started by hand in its shell? If not, T3 Codex rows wait for
     the upstream marker.
3. **Before phase 2a:** what are `t3 thread send --json`'s output and exit
   codes for a sent message, a queued one, a missing thread, an archived
   thread, a stopped server and a moved wrapper? The answers map them to
   §4.5's states.
4. **Before phase 1:** do the shims of every provider for one OS user
   resolve the same Pseudolife state directory for the local binding?
5. **Before phase 2a:** do `pseudolife-mcp lease check --` and the
   suite-lock mirror release through a session shim that could declare
   itself an executor? If not, their grants to released T3 waiters are
   skipped (§4.6).
6. **Open:** does a thread-bound interval `schedule_task` run without T3
   Connect and resume a released thread? If so, §5 item 5 becomes a policy
   option for off-machine reachability.
7. **Phase 1a:** the root cause of the misclassified T3 Codex row.
8. **Separately:** #2233, Antigravity's MCP config carries no daemon URL
   or token, so it never joins the board.
9. **After phase 2a:** the `host_unattended` rate, which decides phase 2b.

## 10. Open after council round 3

The council's final round scored this revision 8 to 8.5. All three members
approve the shape, and two (Fable 5.2 and Astra 6.2) said they would build
phases 0, 1a and 1 as written. Phase 2a is not ready to build until the
items below are settled. They change §4's machinery, not its principle, and
were not folded in because the council ran its last round.

1. **Coalescing must defer, not satisfy** (all three). A ring coalesced into
   a send that is `unknown`, fails, or whose turn errors before `receive`
   is never rung. A coalesced ring should stay `pending` and become
   eligible again when the other send fails or about 5 minutes pass with no
   `receive`. `last_receive_at` should move only on a model's `receive`, not
   on the shim's background delivery read, and coalesced rings need a
   receipt row.
2. **Stand-down needs a working executor** (Fable 5.2, Astra 6.2). `ring_via`
   should be answered only when that attach's executor declaration was
   accepted, recorded per attachment generation, and withdrawn while the
   route is stale or the last host send ended `failed` or `rejected`, so
   the listener re-arms. `recipient_executor` receipts and the lease branch
   should key on that recorded mode, not on `host_kind`.
3. **Host claims need their own selection** (Fable 5.2). `serve_wake`
   assumes a listening row: it returns nothing for a stood-down Claude row,
   sends a non-listening Codex row to `no_steer_path`, and never re-offers a
   wake served more than 25 s ago. Claims should reuse its SQL and
   privileged-first order but re-offer by `claim_until` and `retry_at`.
4. **The originator of a lease grant is whichever request ran the settle**
   (all three). Settles run from prune, the roster and the leases listing
   as well (§3.2), grant wakes are sent with the daemon as sender, and the
   drain does nothing while the daemon is not ready. The grant wake should
   record its originating agent, any response can carry its claim, and the
   T3 branch should check the 60 s post-detach window before the old
   recency test. `pseudolife-mcp lease check --` uses its own client and
   discards the release reply, so its grants to released T3 waiters are
   skipped until it is wired in; this answers §9 question 5.
5. **Receipts are owned by the daemon after the send** (Fable 5.2, Neon).
   `host_report`'s response should return the final `wake`, which the daemon
   stores for replays and the shim substitutes in both the text and
   structured copies of the tool result. §4.8 needs rows for `not_started`,
   a claim still unfenced at 2 s, a coalesced ring and `unknown`
   ("acceptance unconfirmed, do not resend").
6. **The manual fallback must own its wake** (Astra 6.2). A sender who
   follows `host_unattended` by hand resumes the thread, whose shim could
   then claim the still-pending automatic ring. A `rejected` route needs an
   action other than "send to that thread".
7. **State and cap details** (Neon). `claimed` may go to `not_started`
   directly for a refusal before the spawn; `not_started` does not count
   against the cap; `host_report` checks the claimant, token, prior state
   and owner principal. `Store::park_gate` must not block Stop for a ring a
   T3 send already carries, or one ring gives two turns, and `sent` sets
   `served_at`, which `board-audit` reads.
8. **Smaller items:**
   - `host_generation` should change only when the route changes, not on
     every re-attach (Neon).
   - The local binding should live in one directory keyed by bank and
     agent (Neon).
   - Subagent rows are those with `parent_thread` set, the board's own test
     (Neon).
   - The skew table needs a phase 2a shim against a phase 1 daemon, and the
     retry must drop `host` and `executor` independently (all three).
   - The `attention` exclusion must keep urgent eligibility instead of
     falling through to `hinted` for a recently active recipient (Astra
     6.2).
   - Phase 3's policy should keep the T3 Codex `next-turn-only` bullet
     until a marker exists, and phase 1's `host_unattended` text should
     carry the phase 0 action (Fable 5.2).
   - §9 question 2 should also read a nested Claude session's shim
     environment, since a T3 tool shell carries both
     `CLAUDE_CODE_ENTRYPOINT=t3-code` and `CLAUDE_CODE_CHILD_SESSION=1`
     (Fable 5.2).
9. **Alternatives the members asked to keep open:**
   - probe the thread-bound interval task (§9 question 6) before approving
     the off-machine parking policy (Astra 6.2);
   - a per-park detached watcher (Fable 5.2) or an opt-in foreground relay
     command (Neon) as phase 2b candidates beside "any declared executor".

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
