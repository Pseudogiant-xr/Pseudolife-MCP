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
maintainer approves it word for word. After three council rounds (scores 8
to 8.5 out of 10), the maintainer asked for three more. This revision
settles in §4 every item round 3 left open; §10 records where each one
went.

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

- **A T3 Code session whose attach the daemon answered with `ring_via:
  "t3"` rings only through T3.**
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
  `stand_down: true` and its `executor` declaration (§4.2, §4.3).
- The daemon answers `ring_via: "t3"` only when all three hold in that one
  attach: the route is admitted, the executor declaration is accepted
  (owner principal, and the same environment as the route), and the row is
  not a subagent. It records the result as the row's `ring_mode` (`t3` or
  `listener`) together with the `attachment_id` it was granted for.
  - Every T3-specific branch in this design keys on `ring_mode = t3`, never
    on `host_kind`: claims, `pending` receipts, the lease branch and the
    `attention` exclusion.
  - So a stood-down session always holds a working executor of its own
    while it is attached.
- The shim stands down only after it has written the local binding for the
  admitted generation (§4.2). If the write fails, it says so in its next
  heartbeat (`stand_down: false`), the daemon sets `ring_mode = listener`,
  and the shim keeps its listeners.
- `ring_via` is repeated in every heartbeat reply. A reply without it
  re-arms the listeners at once.
- **Withdrawal.** The daemon sets `ring_mode = listener`, and its next
  heartbeat reply omits `ring_via`, when the route is marked stale
  (`rejected`), when a host send to the row ends `failed`, or when the
  executor declaration is no longer accepted (the principal left
  `console::owner_principals`). The row's unclaimed T3 rings are then
  relabelled `route = listener`, so the re-armed listener carries them. The
  next attach decides again.
- **Older daemons.** A daemon that does not know a parameter refuses the
  attach with `unexpected_parameter`, and the refusal lists the parameters
  `attach` accepts (`dispatch::unexpected`). The shim retries once, sending
  only the parameters on that list. A phase 1 daemon therefore keeps
  `host` and drops `stand_down` and `executor`, and an older one drops all
  three. A retry without `stand_down` never stands down.

| Shim | Daemon | Result |
| --- | --- | --- |
| Before this design | Phase 1 or 2a | No `host` sent: listeners as today. Never receives a claim (§4.4) |
| Phase 1 (reports `host`, no `stand_down`) | Phase 2a | `ring_mode = listener`: listeners as today |
| Phase 2a | Before phase 1, or rolled back | Attach refused, retried with the accepted parameters only; or a heartbeat reply without `ring_via`: listeners as today |
| Phase 2a | Phase 1 | Retried with `host` only: identity recorded, listeners as today |
| Phase 2a | Phase 2a, route refused or executor not accepted | Listeners as today; the row shows the reason |
| Phase 2a | Phase 2a, route admitted, executor accepted, binding written | T3 path only |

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
- **A subagent row** never carries a route. That is a row with
  `parent_thread` set, the test the board already uses for its `subagent`
  field (`Store::public`).

**One live route per thread.** The daemon admits a route only if no other
reachable row (§4.6) holds the same `(host_env, host_thread_id)`. A later
claimant gets `host_refused: duplicate_route`. The same row re-attaching
after a release keeps its route.

**The local binding.** When the daemon admits a route that differs from
the row's stored one, it increments `host_generation`. A re-attach naming
the same route keeps the generation, so a claim issued before a short
release stays valid. The shim writes
`<Pseudolife state dir>/t3-routes/<bank id>/<agent id>` holding the agent
id, thread id, environment id and generation, under the native client's
private-path rule (`rust/shim/src/private_path.rs`). Keying the directory by
bank keeps two daemons' agent ids apart. An executor dispatches only when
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

1. **The originating shim:** the shim whose request produced the ring. Each
   T3 ring stores it as `origin_agent_id`.
   - For mail, that is the `send`.
   - For a lease grant, it is whichever request ran the settle that made
     the grant: a `lease`, `release` or `agents` request, a roster or
     leases listing, or a prune (§3.2, §4.6). Granting and ringing are two
     steps today. `lease::settle` assigns the lease inside the caller's
     transaction and records a `lease_grant` event. Later,
     `drain_lease_grants_locked` finds grants without mail and sends each
     one from the daemon's own identity: after a `lease`, `release`,
     `agents` or `leases` action, or at warmup. The settle therefore adds
     the calling agent to its `lease_grant` event's payload, and the drain
     copies it onto the grant's wake as `origin_agent_id`. A grant with no
     calling agent has none.
   - It receives the claim in that response if `ring_at` is due, and keeps
     the right to claim that ring on any later request or heartbeat, so a
     ring delayed by the fan-out stagger is not orphaned.
2. **The recipient's own shim** while attached, at its 20 s heartbeat.

A non-owner sender's shim never executes. A ring it caused can still be
carried by the recipient's own shim.

**Phase 2b**, built only if `board-audit` shows `host_unattended` often
enough to matter: any accepted executor in the environment, at its
heartbeat.

### 4.4 Wire contract

- **Claims ride on responses** to any board request (`send`, `lease`,
  `release`, `agents`, `leases` and the rest) and on `heartbeat`, and only
  to rows whose executor declaration was accepted, as
  `host_claims: [{wake_id, token, agent_id, thread_id, env, generation,
  count}]`.
  - `drain_lease_grants_locked` returns the grants it made, so dispatch can
    attach their claims to the caller's response.
  - The shim removes `host_claims` from every tool result before the model
    sees it. Older shims and direct HTTP clients never declared, so they
    never receive one.
- **`host_report {wake_id, token, state, run_id?, error?}`** is a new
  board action.
  - Every report is checked before it is applied. The caller must be the
    row in `claimed_by`, with the current `claim_token`, an owner
    principal, and a transition §4.5's table allows from the stored state.
    Anything else is refused and changes nothing.
  - `state: spawning` is the fence: it also needs an unlapsed claim and an
    unchanged route generation. The shim starts the CLI only after it
    succeeds.
  - A refusal found before the spawn (no matching binding, no CLI) is
    reported from `claimed` as `not_started` directly.
  - After `spawning`, exactly one of `sent`, `unknown`, `not_started` or
    `rejected` follows.
- **The daemon owns the final receipt.** Each `host_report` response
  carries the ring's receipt as the daemon now computes it (§4.8). The
  daemon stores it in the message's `wake` record, which a replayed `send`
  returns. The executing shim replaces the provisional receipt with it in
  both the text and the structured copy of its tool result. A shim never
  writes receipt text of its own.
- **Execution is the shim's, not the tool call's.** The CLI runs in a task
  the shim owns, so a cancelled MCP request does not cancel it. Only a
  `send` that carries its own ring's claim waits, up to 2 s, for a final
  report. A `lease`, `release` or `agents` response and a heartbeat return
  at once, and their claims run in the background. After that, the tool result carries
  the provisional receipt for the state reached (§4.8), and the final one
  is stored for replays.
- **Replays.** A `send` replayed with the same `request_id` returns the
  stored receipt, whichever is newest, and issues no claim.

### 4.5 Delivery states, holds and fencing

**Which column means "ring".** A T3 ring is a `coordination_wakes` row
whose `decision` is what the daemon decided, `rung` (or `attention`, §4.6),
with a new column `route = t3`. The sender's receipt (`rung`, `pending`,
`no_path`, §4.8) is derived from the route and the host state, and is
stored only in the message's `wake` record. So every query that looks for
"the daemon decided to ring" (`serve_wake`, `park_gate`, `board-audit`)
sees T3 rings, and each one says below how it treats them.

New wake columns (phase 2a bump): `route`, `origin_agent_id`, `claimed_by`,
`claim_token`, `claim_until`, `host_state`, `host_attempts`, `retry_at`,
`held_by`, `held_since`.

| State | Entered when | Next |
| --- | --- | --- |
| `pending` | The daemon decides to ring a row whose `ring_mode` is `t3`, or a hold ends | `held`, `claimed`, `satisfied`, `capped` |
| `held` | A covering event is live for the recipient (below) | `pending` when the hold ends, `satisfied` |
| `claimed` | An eligible executor takes it (`claim_until` = now + 60 s) | `spawning`; `not_started` for a refusal before the spawn; back to `pending` if the claim lapses |
| `spawning` | The fenced report succeeds | `sent`, `unknown`, `not_started`, `rejected` |
| `sent` | The CLI exits 0 and its `--json` thread id matches. The run id is stored, and `served_at` is set, as for a listener ring | Terminal |
| `unknown` | Timeout or lost reply after the spawn, or the claim lapsed in `spawning` | Terminal. Never retried |
| `not_started` | The binding or CLI check refused, the spawn failed, or the T3 server was unreachable, all before T3 accepted anything | `pending` with `retry_at` backoff (20 s, doubling to 10 min); `failed` after three local faults. An unreachable server is not a fault and retries until the ring is satisfied |
| `rejected` | T3 answered and refused: thread not found or archived | Terminal. The route is marked stale and `ring_mode` is withdrawn (§4.1) |
| `failed` | Three local faults | Terminal, logged. `ring_mode` is withdrawn (§4.1) |
| `satisfied` | The ring's purpose is gone | Terminal |
| `capped` | The host-send cap is reached | Terminal, logged |

**Satisfied** is decided from the mail and the grant, never from activity,
because an attach, a heartbeat or an unrelated send all advance
`last_activity` before anything is read. It is checked at every claim and
whenever a hold ends:

- every message the ring is for is acknowledged or expired, or was returned
  to the recipient by a model's `memory_message receive` after the ring was
  decided;
- for a lease grant, the recipient no longer holds the grant;
- the park filters refuse it. These are the done-park reopen rule and
  `park_authorized`. The claim selector applies them to every row, because
  `serve_wake` computes them only for Codex rows (`wake.rs`, `live_park`
  is read only when `codex`).

**A model's receive.** Phase 2a adds `last_receive_at` to
`coordination_agents`. It moves only on a `receive` the model asked for. A
phase 2a shim tags each `receive` it makes with `origin: "tool"` when it
forwards the model's call, or `origin: "shim"` for its own reads. Only a
phase 2a shim can hold `ring_mode = t3`, so every receive that matters is
tagged; an untagged one counts as the model's.

**Holds, not coalescing.** A ring is never satisfied because another ring
exists. It is held while a covering event that happened after the
recipient's last model receive is live, and it is checked again when the
hold ends:

- **Covering events:**
  - another T3 ring to the same recipient that is `claimed`, `spawning`,
    `sent` or `unknown`;
  - a new attach by the recipient, for rings decided before it. T3 starts
    a provider session only for a turn, and at every prompt the plugin's
    `UserPromptSubmit` hook shows the model how many addressed messages
    are waiting. That includes a turn started by hand, by the §4.8 fallback
    line or by the user. Mail that arrives after the attach was not in that
    count, so its ring is not held by the attach and queues behind the
    running turn as usual. This work's
    own T3 Claude turns showed that line [probe]. Whether T3 Codex runs the
    hook is unverified, but T3 Codex rows cannot hold `ring_mode = t3`
    until a marker exists (§4.2).
- **The hold ends at the first of:**
  1. a model receive. Each held ring is then checked, and mail that receive
     returned satisfies it.
  2. The covering ring ends `not_started`, `rejected` or `failed`, or its
     claim lapses back to `pending`.
  3. The recipient has been detached for 5 minutes since the covering
     event. A turn that died before reading its mail is released 120 s
     later, so its rings ring again about 7 minutes after the notice.
  4. 30 minutes have passed since the covering event, attached or not.
     This bounds a pinned session whose turn ended without reading.
- **Why these numbers.** In Appendix A, a released thread went from
  `t3 thread send` to its mail being acknowledged in 17 s (Claude) and 22 s
  (Codex), so 5 minutes after release is far beyond a working turn. While
  the recipient stays attached, its turn is running or will run the queued
  notice, so the hold lasts up to 30 minutes. The code carries these
  measurements beside both constants.
- **What a hold does not do:** it never drops a ring, and it never delays
  past 30 minutes. A turn that runs longer than 30 minutes without reading
  gets a second notice queued behind it, at most once per 30 minutes,
  within the cap.

**Claim selection.** A new `claim_host_wakes(caller)`, not `serve_wake`,
offers claims, because `serve_wake` assumes a listening row: it returns
nothing for a non-listening Claude row, sends a non-listening Codex row to
`no_steer_path`, and never re-offers a ring served more than 25 s ago.

- It reuses `serve_wake`'s mail join (decision `rung` or `attention`,
  unacknowledged, unexpired, a lease grant still held) and its
  privileged-first order. It applies the park filters to every row.
- Its candidates are `route = t3` rings that are due (`ring_at`), `pending`
  (or `claimed` past `claim_until`, or `not_started` past `retry_at`), not
  held, whose recipient has `ring_mode = t3` and a route in the caller's
  accepted executor environment, and whose `origin_agent_id` is the caller
  or whose recipient is the caller.
- It offers at most one claim per recipient. That recipient's other rings
  are then held by it.
- It has no listening precondition and no `no_steer_path` branch.
  Re-offers are governed by `claim_until`, `retry_at` and holds, not by
  `served_at`.
- `serve_wake` skips `route = t3` rings, so a listener and an executor are
  never both offered one ring.

**The Stop gate.** `Store::park_gate` blocks a parked session's Stop when
mail rang after its park. For a `route = t3` ring it keeps blocking while
the ring is `pending`, `held` or `claimed`, because reading the mail in the
running turn is cheaper than a new one, and it satisfies the ring. It
ignores a ring that reached `spawning` or later, because that ring's T3
turn will carry it; blocking too would give one ring two turns.

**Caps.** The existing caps apply before the ring is decided. One new
daemon cap counts sends that reached `spawning`, per recipient row and per
`(host_env, host_thread_id)`, across all reasons (maintainer, conductor and
lease grants included). `not_started` does not count, because T3 accepted
nothing. The default is 12 an hour, because each send can resume a whole
session.

### 4.6 Reachability: lease grants and the roster

A released T3 row with a live park is a parked session, not a dead one, but
it is reachable only when an executor is in hand.

- **`lease::settle`** keeps its query for every other waiter. For a waiter
  whose `ring_mode` is `t3`, a T3 test replaces the recency test. The
  recency test is `lease_until > now - 60 OR last_activity > now - 60`, and
  it would pass a just-released session for 60 s with nobody able to ring
  it. The waiter is eligible when:
  - it is attached (its own shim is an executor and claims at its next
    heartbeat); or
  - it has a live park, and the agent whose request runs the settle is an
    accepted executor in the waiter's environment. That agent becomes the
    grant's `origin_agent_id` and can claim it in the response (§4.3).

  Otherwise the settle skips that waiter and keeps its ticket, so a lease
  is never held for a T3 waiter that nobody can ring. A later settle run
  by an executor on that machine grants it; any roster or leases listing
  runs one.
- **`pseudolife-mcp lease check --`** releases through its own board client
  and registration, and discards the release reply
  (`rust/shim/src/cli/lease/board.rs`). It is never an executor, so its
  settle skips a released T3 waiter, as above. Wiring it in is out of
  scope. This answers §9 question 5.
- **The ticket survives the release.** Settle's departure sweep drops a
  waiter whose row has been inactive past its retention window, which is
  one hour for a row whose capabilities say `resumable: false`
  (`lease.rs`, the `lease_dequeue` / `departed` sweep). A waiter with
  `ring_mode = t3` and a live park is exempt while the park lives, as in
  the roster below.
- **`ring_mode` outlives the attachment.** A released row keeps the mode its
  last attach recorded, until its next attach decides again.
- **`Store::roster_read`** keeps listing a released row with `ring_mode =
  t3` while its park is live, instead of dropping it after an hour.
- **`fanout_scope` is unchanged.** Whether released T3 rows should receive
  `project:` and `all` mail is its own question (§9).
- **The coordinator-liveness guard (F4)** gets its own design when it is
  built.
- **The Codex `attention` branch** (`wake.rs`, `let attention = …`)
  excludes `ring_mode = t3`, because `t3 thread send` queues safely behind
  a busy turn. Urgent mail to an unparked T3 row keeps the eligibility
  `attention` gives it today. It skips the `hinted` / `active` return for a
  recently active recipient, goes through the same authority lookup and
  urgent caps, and becomes a `rung` ring with `route = t3`. Plain mail to
  an unparked row still gets `not_needed` / `no_park`.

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
  batch-file argument escaping, and probe 24 must pass a real `%3A` id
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
the sender has nothing to do. The daemon computes every receipt below, in
the send's response or in a `host_report` response (§4.4).

| Case (`route = t3`, ring decided) | `decision` | `reason` | Sender's one action |
| --- | --- | --- | --- |
| The sender executed; `sent` | `rung` | `host_sent` | None |
| The sender executed; `spawning` at 2 s | `rung` | `host_starting` | None. Do not resend |
| The sender executed; still `claimed` at 2 s | `pending` | `host_starting` | None |
| The sender executed; `unknown` | `rung` | `host_unconfirmed` | None. The text says T3 may have accepted the notice and its acceptance is unconfirmed, so do not resend |
| The sender executed; `not_started`, retrying | `pending` | `host_retrying` | None. The ring is retried automatically |
| Held by a covering event (§4.5) | `pending` | `held` | None. The text says a notice or a turn already under way shows the recipient its waiting mail, and the ring follows if it is not read |
| The sender cannot execute, and the recipient's own shim is attached | `pending` | `recipient_executor` | None |
| No eligible executor now | `no_path` | `host_unattended` | The fallback below |
| `failed` (three local faults) | `no_path` | `host_send_failed` | The fallback below |
| `rejected` (thread gone or archived) | `no_path` | `host_route_stale` | None that reaches the thread. The mail stays queued for the recipient's next session; tell the maintainer if it is urgent |
| Capped | `capped` | `host_cap` | None |

- **`host_unattended` text:** "Mail is queued. No connected Pseudolife
  session can ring this recipient's T3 Code thread now. The ring waits
  until one can: the recipient's own session attaching, or a send from a
  session on its machine."
  - An owner sender gets the thread and environment ids, and the fallback:
    "If your T3 Code can reach this thread, send it only the fixed line
    `Pseudolife board: mail is waiting for you; read it with
    memory_message receive.` with `t3_thread_send`. Otherwise tell the
    maintainer if it is urgent."
  - Any other sender gets the same text without the ids or the fallback.
- **The fallback owns its wake.** A thread resumed by the fallback line
  starts a turn, so its shim attaches. That attach holds the pending ring
  (§4.5), whose mail the turn's prompt hook has already counted. The
  automatic ring follows only if that turn does not read the mail within
  the hold. A sender who used the fallback does nothing more.
- **Phase 1** has no executors, so every detached T3 row gets
  `host_unattended`, and the owner text carries the same fallback, which
  is §6.1's phase 0 action.
- **The audit sees what the receipt cannot.** A `pending` ring still
  unclaimed after two recipient heartbeats, or whose recipient detaches
  first, is relabelled `host_unattended` in `coordination_wakes`, so
  `board-audit` counts it toward the phase 2b decision.
- **Rows without `ring_mode = t3`** keep today's decisions and reasons,
  with text keyed on `host_kind` where it is known. `listener_rearming`
  keeps its "no resend needed" wording.

### 4.9 The hard cases, walked through

1. **Unrelated activity.** A recipient sends unrelated mail, or heartbeats,
   between the ring decision and the claim. Neither reads the mail, so the
   claim proceeds. A re-attach is different: it holds the ring, because the
   new turn's prompt shows the waiting mail (§4.5), and the ring follows if
   the turn does not read it.
2. **Two quick sends to two released peers.** The first ring is due, so the
   worker's shim claims it in the response and sends. The second is
   staggered; the worker's shim claims it at its first request or heartbeat
   after `ring_at`. If the worker's session ends first, the ring stays
   `pending` and the audit records `host_unattended`.
3. **Three workers finish while the conductor is resuming.** The first send
   reaches `sent`. The next two are held by it. The conductor's turn calls
   `receive`, which returns all three messages and satisfies both held
   rings: one turn, not three.
4. **The notice's turn dies before reading.** The first send reached
   `sent`, but the turn errored before `receive`. T3 releases the session
   120 s later; 5 minutes after that, the held rings become `pending` and
   ring again through whichever executor can claim them.
5. **The first notice's fate is unknown.** A worker's send to the parked
   conductor ends `unknown` (the CLI timed out after spawning), and its
   sender got `rung` / `host_unconfirmed`, "do not resend". A second
   worker's milestone arrives; its ring is held by the first, and its
   sender gets `pending` / `held`, "nothing to do". If T3 did accept the
   first notice, the conductor's turn reads both messages. If it did not,
   the conductor never attaches, so 5 minutes after the first send the
   held ring becomes `pending`, and the second worker's shim claims it at
   its next request or heartbeat. If that session has ended, the audit
   records `host_unattended`, as in case 2. Each sender got one accurate
   action: none.
6. **A notice queued behind a 40-minute turn.** The send reached `sent` and
   the recipient stays attached. Later rings are held. At 30 minutes the
   hold ends, and one more notice queues behind the same turn. When the
   turn ends, the first notice's turn reads all the mail, and the second
   notice costs one short turn. The cap bounds the worst case.
7. **A hard kill 110 s after the turn.** A sender on another machine gets
   `pending` / `recipient_executor`. If the recipient's heartbeat claims
   before the release, the send starts a turn. If not, the ring stays
   pending, and the audit records `host_unattended`.
8. **A sender's fallback by hand.** A sender on another machine got
   `host_unattended` and sent the fixed line with `t3_thread_send`. The
   thread resumes, its shim attaches, and the attach holds the pending
   ring. The turn reads the mail and satisfies it, so there is no second
   turn.
9. **A broken local CLI.** Three local faults make the ring `failed`, and
   `ring_mode` is withdrawn, so the session's next heartbeat reply has no
   `ring_via`. Its listeners re-arm, and its unclaimed T3 rings move to
   `route = listener`. If it is already released, the owner sender gets
   `host_send_failed` and the fallback.
10. **Mixed versions.** See the table in §4.1. No combination produces both
    a listener ring and a host send, and no combination drops today's
    listener.
11. **A conductor broadcast.** Fan-out and its per-recipient decisions are
    unchanged. Each T3 recipient's ring goes through §4.3, holds and the
    cap.
12. **T3 closed.** The CLI cannot reach the server: `not_started`, retried
    with backoff until the ring is satisfied.
13. **A lease freed while the only waiter is a released T3 session.** If
    the freeing request comes from an accepted executor on its machine, the
    grant is made and that executor carries its ring. A `lease check`
    release or a lease expiry skips the waiter and keeps its ticket until a
    settle run by such an executor.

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
- the attach agreement, which stands a session down only with an accepted
  executor and a written binding;
- `host_report`'s claimant, token, principal and transition checks, the
  fenced `spawning` report, at-most-once states, holds and the caps.

**Accepted gaps:**

- A process of the same OS user can write a local binding for any of its
  own threads. It can already run the `t3` CLI itself, so this grants
  nothing.
- A notice queued behind a busy turn can arrive after the mail was read,
  costing one short turn, and a turn longer than 30 minutes can collect a
  second notice (§4.9 case 6).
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
   - A thread-bound interval task (no webhook) works, and is rejected on
     cost. Probe 9 December 2026 (Appendix A): with no T3 Connect, it ran
     on time in a released thread, starting a new provider process and a
     full turn. A pending task does not pin the session, which T3 released
     on schedule. Each poll is a full resume turn that reloads the whole
     session. Its latency is the interval, so 5-minute latency costs 12
     resumes an hour per parked session, the same number as this design's
     host-send cap. Matching the pin's cost (one re-arm turn per 2 hours)
     means waiting up to 2 hours for a ring. The pin rings at once, so it
     stays the policy for off-machine reachability (§6.1).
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
12. **A detached watcher per park.** The shim would spawn, at each park, a
    small process that outlives T3's release, polls the daemon and runs the
    send. Its value is off-machine senders while the recipient is released.
    - It is item 3's surprise process once per parked session. It needs a
      board credential that outlives the session, and its own clean-up when
      the park ends, the session is deleted or the machine restarts. Install,
      update and uninstall would have to find and stop processes nobody
      started by hand.
    - The pin already gives the same reach with a process T3 shows and
      manages, and the upstream ask is the right fix.
13. **An opt-in foreground relay** (`pseudolife-mcp relay`, run by the user
    in a terminal, executing claims for its machine). It is item 3 made
    manual: a window the user must keep open, which CLAUDE.md's install
    rule counts as unfinished setup. Nothing on the board could tell
    whether it is running, so receipts could not count on it.

Items 3, 12 and 13 share one revisit trigger. If phase 2a's audit shows
`host_unattended` is common, and concentrated on senders from another
machine, and T3 declines the wake capability, revisit item 3, the single
per-machine form, with its install and uninstall designed in.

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
>   still attached, except that a T3 Codex session says `next-turn-only`
>   until T3 marks its provider session; a T3 session that must be
>   reachable from another machine keeps a main-session background
>   `pseudolife-mcp wait-mail --timeout 7000`, which there only keeps the
>   session alive and returns at its timeout; elsewhere the Stop hook or
>   Codex doorbell listens while the session is open, and a host with
>   neither says `next-turn-only`.
> - **Follow a `no_path` receipt's one action, and take none on `rung` or
>   `pending`**, because the receipt names the recipient's host.

The Codex clause comes out of the bullet once T3 marks its Codex provider
session (§4.2, §4.11), since only then can T3 Codex rows take the T3 path.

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
4. Admission of a new route increments the generation and writes the local
   binding under the bank's directory. A re-attach naming the same route
   keeps the generation, and a claim issued before it stays valid
   (near-miss). Two banks' bindings for one agent id do not collide.
5. `memory_agents list` from another principal shows `host_kind` but never
   the ids. The owner sees `host_refused`.
6. A detached T3 row gets `no_path` / `host_unattended` with the
   sender-specific text, and the owner text carries the fixed fallback
   line. An attached T3 Claude row keeps today's listener decision byte for
   byte (near-miss), and so does a Claude CLI row.
### Phase 2a: T3 rings

7. **Agreement.** A shim stands down only on `ring_via: "t3"`, and only
   after writing its binding. `ring_via` is withheld when the executor
   declaration is refused (a non-owner principal, or another environment)
   even though the route is admitted (near-miss). A failed binding write
   sends `stand_down: false` and gets `ring_mode = listener`. A heartbeat
   reply without `ring_via` re-arms the listeners.
8. **Withdrawal.** A `rejected` send, a `failed` ring, or a principal
   removed from `owner_principals` withdraws `ring_mode`. The next
   heartbeat reply has no `ring_via`, and the row's unclaimed T3 rings move
   to `route = listener` and are served by `serve_wake`. A `not_started`
   ring still retrying does not withdraw (near-miss).
9. **Skew.** A refused attach is retried once with exactly the parameters
   the refusal lists. Against a phase 1 daemon that keeps `host` and drops
   `stand_down` and `executor`; against an older one it drops all three. No
   retry stands down. A phase 1 shim against a phase 2a daemon gets
   `ring_mode = listener`.
10. **Executors.** A Claude CLI shim on the same PC whose declaration was
    accepted receives its own send's claim. A non-owner principal's
    declaration is ignored, including an invited friend's stored principal
    (near-miss). An undeclared shim receives no `host_claims`.
11. **Binding.** A claim whose route has no matching local binding file, or
    a stale generation, goes from `claimed` to `not_started` with no spawn.
12. **Claims and the fence.**
    - The originating shim gets a due claim in its response, and a
      staggered one at its first request or heartbeat after `ring_at`.
    - A settle run from a roster listing by an accepted executor stamps it
      as the grant's `origin_agent_id`, and its response carries the claim.
      A grant made by an expiry sweep has no originator and is claimed only
      by the recipient's own shim (near-miss).
    - Two racing claims produce one spawn.
    - A claimant that pauses past `claim_until` and resumes after a
      successor claimed is refused at `spawning`.
    - A `host_report` from another agent, with an old token, from a
      non-owner principal or with a transition the table forbids is refused
      and changes nothing.
    - `host_claims` never reaches a tool result.
13. **Selection.** A stood-down Claude row with a due ring is offered a
    claim, where `serve_wake` would return nothing (near-miss: the same row
    with `ring_mode = listener` is served by `serve_wake` and offered no
    claim). A ring offered more than 25 s ago is re-offered once its claim
    lapses. A done park offers only privileged and reopen-authorised rings,
    for a Claude row as well as a Codex one.
14. **The spawn.** The fake CLI receives exactly the fixed notice on stdin
    and the thread id in argv. Message text with shell or batch
    metacharacters never reaches argv or the environment, and no
    `PSEUDOLIFE_*` variable or bearer reaches the child. A cancelled tool
    call does not cancel the spawn.
15. **States.**
    - A lapse in `claimed` returns to `pending`; a lapse in `spawning`
      becomes `unknown` and is never retried.
    - Three local faults become `failed`; an unreachable server keeps
      retrying with backoff and never counts against the cap.
    - A refusal by T3 becomes `rejected` and marks the route stale.
    - `sent` sets `served_at`; `unknown` does not.
16. **Satisfied by mail, not activity.** An unrelated send or a heartbeat
    between decision and claim does not satisfy the ring (near-miss). An
    acknowledged message, an expired one, a message returned by a model's
    `receive`, or a lost grant does. A `receive` tagged `origin: "shim"`
    does not (near-miss).
17. **Holds.**
    - Three rings to one recipient produce one spawn; the other two are
      held, and a model `receive` that returns their mail satisfies them.
    - A ring after that `receive` spawns again.
    - The covering send ending `failed` releases the held rings at once.
    - A `sent` notice whose turn never calls `receive` releases the held
      rings 5 minutes after the recipient detaches, and after 30 minutes if
      it stays attached.
    - A re-attach holds rings decided before it, but not a ring decided
      after it (near-miss).
18. **The Stop gate.** `park_gate` still blocks for a `pending` T3 ring and
    no longer blocks for one in `spawning` or `sent` (near-miss).
19. **Caps.** The host-send cap counts maintainer, conductor and
    lease-grant reasons, ignores `not_started`, and is shared by two rows
    naming one thread.
20. **Reachability.** `settle` grants to an attached T3 waiter, and to a
    parked released one when an accepted executor in its environment runs
    the settle. It skips a released one within 60 s of detaching when the
    settle runs from `lease check` or an expiry (near-miss: the old recency
    test would grant), and keeps its ticket. A released T3 row without a
    park is still passed over. The roster keeps a parked released T3 row
    beyond an hour, and the departure sweep keeps its lease ticket while the
    park lives (near-miss: an unparked `resumable: false` row still loses
    its ticket after an hour).
21. **`attention`.** Urgent mail to an unparked, recently active T3 row is
    `rung` with `route = t3`, not `hinted` (near-miss: urgent mail to an
    unparked, recently active Claude CLI row is still `hinted`). An
    unparked Codex CLI row still gets `attention` or `no_steer_path`.
22. **Receipts.** Each row of §4.8's table, the final receipt replacing the
    provisional one in both copies of the tool result, a replay returning
    the final one, and the audit relabelling of an unclaimed `pending`
    ring.
23. Plain mail to an unparked T3 row creates no host ring (the 2 October
    ruling).

### Live probes, Windows, before phase 2a merges

24. The executor, against the installed `t3.cmd`, with a delegate-task
    thread id containing `%3A`: the right thread receives exactly the
    notice.
25. Appendix A repeated after deploy: a released T3 Claude thread is
    resumed by a ring nobody ran by hand, with `route: t3` and
    `host_state: sent`; a CLI session's ring is unchanged.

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
  - A second schema bump: the wake columns (§4.5), and on
    `coordination_agents` `executor_env`, `ring_mode`, the attachment it
    was granted for, and `last_receive_at`. The settle's caller goes in the
    existing `lease_grant` event payload and needs no column.
  - The attach agreement, stand-down and withdrawal.
  - Executors, the wire contract and the fence.
  - The states, holds, the claim selector, the Stop-gate change and the cap.
  - `settle`, the roster and the `attention` exclusion.
  - The launch contract and the `pending` decision.
  - Tests 7 to 23, then probes 24 and 25, and a changelog fragment.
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
   thread id through Rust's batch escaping intact (probe 24)? If not, the
   executor runs T3's executable and bundled CLI script directly, as the
   wrapper does, with no `cmd.exe`.
2. **Before phase 1:**
   - What does `CLAUDE_CODE_ENTRYPOINT` read for the CLI and Desktop?
   - What do the two variables read in a nested Claude session's shim? A
     T3 tool shell carries both `CLAUDE_CODE_ENTRYPOINT=t3-code` and
     `CLAUDE_CODE_CHILD_SESSION=1`, so the refusal must be read where the
     shim runs, not in the shell.
   - Is there any signal that tells T3's Codex provider session from a
     `codex` started by hand in its shell? If not, T3 Codex rows wait for
     the upstream marker.
   - Does T3 Codex run the plugin's `UserPromptSubmit` hook? It matters
     once a marker exists, for the attach hold (§4.5).
3. **Before phase 2a:** what are `t3 thread send --json`'s output and exit
   codes for a sent message, a queued one, a missing thread, an archived
   thread, a stopped server and a moved wrapper? The answers map them to
   §4.5's states.
4. **Before phase 1:** do the shims of every provider for one OS user
   resolve the same Pseudolife state directory for the local binding?
5. **Answered:** `pseudolife-mcp lease check --` and the suite-lock mirror
   (`pseudolife-mcp lease hold`) release through the lease command's own
   board client and discard the reply, so their grants to released T3
   waiters are skipped until an executor settles (§4.6).
6. **Answered:** a thread-bound interval `schedule_task` runs without T3
   Connect and resumes a released thread, one full turn per run. §5 item 5
   rejects it on cost.
7. **Phase 1a:** the root cause of the misclassified T3 Codex row.
8. **Separately:** #2233, Antigravity's MCP config carries no daemon URL
   or token, so it never joins the board.
9. **After phase 2a:** the `host_unattended` rate, which decides phase 2b.

## 10. Council round 3 items and where they went

Round 3 scored the previous revision 8 to 8.5 and left the items below
open. The maintainer asked for them to be settled in the design before
round 4. Each is now part of §4 to §9.

| # | Round 3 item (who raised it) | Disposition |
| --- | --- | --- |
| 1 | Coalescing must defer, not satisfy (all three) | Replaced by holds with a time bound: 5 minutes after the recipient detaches, 30 minutes at most, and released at once if the covering send fails (§4.5). `last_receive_at` moves only on a model's `receive`, tagged by the shim (§4.5). Receipt row `pending` / `held` (§4.8). Tests 16 and 17 |
| 2 | Stand-down needs a working executor (Fable 5.2, Astra 6.2) | `ring_via` only with an accepted executor and a written binding, recorded as `ring_mode` per attachment. It is withdrawn on `rejected`, `failed` or a lost owner principal, and the listeners re-arm. Every T3 branch keys on `ring_mode` (§4.1). Tests 7 and 8 |
| 3 | Host claims need their own selection (Fable 5.2) | A new `claim_host_wakes` reuses `serve_wake`'s mail join and order, applies the park filters to every row, and re-offers by `claim_until`, `retry_at` and holds. `serve_wake` skips T3 rings (§4.5). Test 13 |
| 4 | The originator of a lease grant (all three) | Settle stamps its caller in the `lease_grant` event, and the drain copies it to the wake as `origin_agent_id` (§4.3). For T3 waiters, a T3 test replaces the 60 s recency test (§4.6). `lease check` and `lease hold` grants are skipped until an executor settles (§4.6, §9 question 5). The departure sweep keeps a parked T3 waiter's ticket (§4.6). Tests 12 and 20 |
| 5 | Receipts owned by the daemon after the send (Fable 5.2, Neon) | `host_report` returns the final receipt; it is stored for replays and replaced in both copies of the tool result. New receipt rows for `not_started`, a claim unfenced at 2 s, a held ring and `unknown` (§4.4, §4.8). Test 22 |
| 6 | The manual fallback must own its wake; a `rejected` route needs another action (Astra 6.2) | The fallback's resumed turn attaches, and the attach holds the pending ring (§4.5, §4.8). `rejected` gets `host_route_stale`, with no thread send (§4.8). Tests 17 and 22 |
| 7 | State and cap details (Neon) | `claimed` → `not_started` for a refusal before the spawn; `not_started` outside the cap; `host_report` checks claimant, token, principal and transition (§4.4, §4.5). `park_gate` ignores T3 rings from `spawning` on (§4.5). `sent` sets `served_at`. Tests 11, 12, 15, 18 and 19 |
| 8a | `host_generation` only on a route change (Neon) | Done (§4.2). Test 4 |
| 8b | Binding directory keyed by bank (Neon) | Done (§4.2). Test 4 |
| 8c | Subagent rows by `parent_thread` (Neon) | Done (§4.2). Test 2 |
| 8d | Skew: phase 2a shim against phase 1 daemon; drop parameters independently (all three) | The retry sends exactly the parameters the refusal lists (§4.1). Test 9 |
| 8e | `attention` exclusion keeps urgent eligibility (Astra 6.2) | Done (§4.6). Test 21 |
| 8f | Phase 3 policy keeps the T3 Codex `next-turn-only` clause; phase 1's `host_unattended` carries the phase 0 action (Fable 5.2) | Done (§6.1, §4.8). Test 6 |
| 8g | §9 question 2 reads a nested Claude session's shim environment (Fable 5.2) | Added (§9 question 2) |
| 9a | Probe the thread-bound interval task before approving the off-machine policy (Astra 6.2) | Probed. It works and is rejected on cost; the pin stays (§5 item 5, Appendix A) |
| 9b | A per-park detached watcher (Fable 5.2) | Rejected (§5 item 12) |
| 9c | An opt-in foreground relay (Neon) | Rejected (§5 item 13), with one revisit trigger shared with item 3 |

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
- **A thread-bound interval task (Sonnet 5.5), for §5 item 5:**
  - 03:02:40 (16:02:40): a throwaway thread creates a task bound to itself,
    every 5 minutes, through `schedule_task`. No T3 Connect warning, and
    the next run is reported at 03:07:40.
  - 03:02:58: its last turn ends. The Stop hook had asked for a board
    status first, which took a second short turn.
  - By 03:06: no provider process for the thread is left (T3 released it
    on schedule). A pending scheduled task does not pin the session.
  - 03:07:42: the task's prompt arrives as a user-role message, T3 starts a
    new provider process, and the run starts.
  - 03:07:50: the run ends, with a one-line reply and no tools.
  - 03:08: the task is deleted and the thread settled.
