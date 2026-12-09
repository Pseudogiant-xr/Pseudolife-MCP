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
at attach, and only after the session's hooks have shown they report
each turn's end, so mixed versions never ring twice or not at all. A
sender's receipt then says truthfully what will happen to the ring.

Status: design for a maintainer ruling. Refs #2230. Nothing here is
implemented. Section 6 is proposed policy text and merges only after the
maintainer approves it word for word. After three council rounds (scores 8
to 8.5 out of 10), the maintainer asked for three more. Round 4 also
scored 8 to 8.5, and so did round 5. Round 6 scored Fable 9, Astra 8 and
Neon 8.5. The maintainer then asked for rounds 7 to 9, with each round's
items folded in by class. Round 7 scored Fable 9, Astra 8.5 and Neon 8.5,
round 8 Fable 9.5, Astra 8.5 and Neon 9.5, and round 9, the last, Fable
9.5, Astra 8.5 and Neon 9, so the target of 9 from every member was not
reached. §10.5 to §10.8 say where every item went; round 9's items were
folded in after the round and have not been reviewed.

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
  - The gap is a shim killed with its process group, and `detach` not
    zeroing `ring_armed_until`. T3's release does not guarantee either
    outcome: Appendix A saw a released thread's digest removed, which
    only the shim's clean close does, so some releases do detach.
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

- **A T3 Code session whose `ring_mode` the daemon set to `t3` rings only
  through T3.**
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
  are unchanged, and so is every `decision` the daemon makes. This design
  changes who carries out a ring the daemon has decided, and what the
  receipt says.

**Agreement, not assumption.** The shim and the daemon deploy separately,
and running sessions keep their old shims, so the switch is negotiated in
two steps:

1. **Offer.** A shim that implements this section sends `host` at attach
   with `stand_down: true` and its `executor` declaration (§4.2, §4.3). The
   daemon answers `ring_offer: {generation}` (the route's
   `host_generation`, §4.2; in §4.1 "generation" always means that one)
   on an attach or heartbeat reply only when all of these hold for the row's stored values from that
   process's latest attach: the route is admitted, the executor declaration is
   accepted (owner principal, and the same environment as the route), the
   row is neither a subagent nor `resumable: false` (§4.2), and the daemon
   has received a turn end that belongs to one of the row's attachments
   (§4.5: tagged with that attachment's id; a record left by an earlier
   process does not count) since its
   route was admitted at the current route generation, and the row's
   recipient shim has not failed on this attachment (§4.3). Admission
   clears that record, so "since" is an order of events in the daemon,
   not a clock comparison. Nothing changes yet: `ring_mode` stays
   `listener`.
   - **Why the report is a condition.** The design rests on turn ends
     reaching the daemon, so their reporter must be shown present, not
     assumed. A host without hooks (Antigravity) never reports, and nor
     does a session whose wake hook is disabled, because `hooks.json` then
     skips `stop-wake.sh` entirely. Neither is ever offered, and both keep
     today's listeners. If a stood-down row's hooks later stop working,
     the mode stays and degrades as §4.10 says.
   - The shim also sends `stand_down: false` when its own environment
     disables the hook (`PSEUDOLIFE_AGENT_WAKE_HOOK` off, or
     `PSEUDOLIFE_AGENT_COORDINATION` set and not on), so a session
     restarted with the hook off leaves the T3 path at its next attach.
   - Until the first report the row shows `no_turn_report`. That first
     turn is attached throughout, so its listeners still ring. The offer
     then rides on the next heartbeat reply, within 20 s of the turn's
     end, well inside T3's 120 s release.
2. **Confirm.** The shim writes the local binding for that generation
   (§4.2) and sends a heartbeat at once with `binding: <generation>`. The
   daemon then sets `ring_mode = t3` on the row and answers `ring_via:
   "t3"`. The shim stands down only on
   that answer. If the write fails, the immediate heartbeat says
   `stand_down: false`, and the row stays `listener`.
3. **Later attaches.** `ring_mode` belongs to the row, not to an
   attachment, and changes only by withdrawal, so it survives a release.
   - A resumed process finds its binding on disk and sends `binding:
     <generation>` with `stand_down: true` in its first attach. If the
     generation still matches, the attach reply carries `ring_via: "t3"`
     and the process never arms a listener.
   - A recovery re-attach (`adapter.rs`, `reattach`) sends the same
     values and keeps the mode.
   - Any attach that does not confirm withdraws (below), and the offer
     starts again: `stand_down: false`, a binding for another generation,
     or no `stand_down` at all, which is an older shim resuming the row
     (the skew table).

- `ring_via` is repeated in every heartbeat reply. A reply without it
  re-arms the listeners at once.
- Every T3-specific branch in this design keys on `ring_mode = t3`, never
  on `host_kind`: claims, `pending` receipts, the lease branch and the Stop
  gate. A stood-down session therefore always has a working executor of
  its own while it is attached.
- **Activation moves rings both ways.** When `ring_mode` becomes `t3`, the
  row's listener rings not yet served move to `route = t3`, in the same
  transaction.
- **Withdrawal.** In one transaction the daemon sets `ring_mode =
  listener`, and its next heartbeat reply omits `ring_via`. It also moves
  every non-terminal T3 ring of the row (`pending`, `held`, `claimed`,
  `not_started`) to `route = listener` and clears its claim token. Their messages'
  stored `wake.decision` is already `rung` (§4.5), and the shim's delivery
  read returns only mail whose stored decision is `rung` or `hinted`
  (`mail.rs`, the `for_delivery` query), so the re-armed listener sees
  those messages. The fence (§4.4) rechecks `ring_mode` and
  `route`, so a claimant paused across a withdrawal cannot spawn.
  - **It is triggered only by the recipient's own route or shim:** a
    `rejected` send (thread gone or archived), three local faults at the
    recipient's own shim (`failed`), or that shim declining at attach
    (`stand_down: false`, or a binding for another generation, step 3).
  - **It is not triggered by:**
    - another executor's local fault, which is charged to that executor
      (§4.3);
    - a principal store that is not fresh. `console::owner_principals`
      then drops only the stored owner principals, keeping environment-token
      owners and `maintainer`, so an executor authenticated by a stored
      principal gets no claims until the store is fresh, and the others
      carry on;
    - an unreachable T3 server, which retries.

  A released row whose mode was withdrawn reads as a listener row again,
  so only the recipient's own failure can bring back today's
  `listener_expired`. A row withdrawn for `failed` gets no new offer until
  its next attach (§4.3).
- **Older daemons.** A daemon that does not know a parameter refuses with
  `unexpected_parameter`. Over REST the refusal carries only its code and
  detail text (`error.rs`, `rest_body`), so the shim strips in fixed tiers,
  on `attach` and on `heartbeat` alike: first every field phase 2a adds
  (`stand_down`, `executor`, `binding`, and the `turn` and turn-end
  record that attach, re-attach and heartbeat carry), then `host`. That is at most two retries per request kind
  per process, and a refused heartbeat after a daemon rollback is handled
  the same way. No retry stands down.

| Shim | Daemon | Result |
| --- | --- | --- |
| Before this design | Phase 1 or 2a | No `host` sent: listeners as today. Never receives a claim (§4.4) |
| Phase 1 (reports `host`, no `stand_down`) | Phase 2a | No offer: listeners as today |
| Phase 2a | Phase 1 | First retry keeps `host`: identity recorded, listeners as today |
| Phase 2a | Before phase 1, or rolled back | Second retry drops `host`; or a heartbeat reply without `ring_via`: listeners as today |
| Phase 2a | Phase 2a, route refused, executor not accepted, or binding not written | Listeners as today; the row shows the reason |
| Phase 2a | Phase 2a, offer confirmed | T3 path only |
| Before phase 2a, resuming a row a phase 2a shim stood down | Phase 2a | The attach has no `stand_down`, so the daemon withdraws: listeners as today |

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
- **A row that cannot be resumed** never carries a route. The shim keeps a
  stable agent id only when it has an agent state directory and a session
  id (`rust/shim/src/board.rs`), and otherwise registers
  `resumable: false`. A ring would resume such a thread into a new row
  that cannot read the old mailbox, so the route is refused
  (`not_resumable`). T3 Claude sessions are resumable.

**One live route per thread.** The daemon admits a route only if no other
reachable row (§4.6) holds the same `(host_env, host_thread_id)`. A later
claimant gets `host_refused: duplicate_route`. The same row re-attaching
after a release keeps its route.

**The local binding.** When the daemon admits a route that differs from
the row's stored one, it increments `host_generation`. A re-attach naming
the same route keeps the generation, so a claim issued before a short
release stays valid.

- The shim writes `~/.pseudolife-mcp/t3-routes/<bank id>/<agent id>`
  holding the agent id, thread id, environment id and generation, under
  the native client's private-path rule (`rust/shim/src/private_path.rs`).
- That is the per-user Pseudolife home, which the plugin's hooks already
  use for digests whatever the provider. It is not a provider's agent
  state directory, because those differ: Claude Code uses
  `~/.pseudolife-mcp/claude-code-agents` and Codex
  `<CODEX_HOME>/pseudolife/agents` (`docs/guide/configuration.md`).
- Keying by bank keeps two daemons' agent ids apart.
- An executor dispatches only when this file exists on its own machine and
  matches the claim exactly. A route registered from another machine has
  no file here, so no executor acts on it, whatever the daemon holds.

Refusal reasons (`thread_id_shape`, `no_env_id`, `nested_session`,
`no_marker`, `not_resumable`, `duplicate_route`) are stored, so the owner
can see why a session has no route.

### 4.3 Executors

**Declaring.** Any shim, of any provider, nested or not, that finds a
usable T3 CLI (§4.7) and a readable environment id sends `executor:
{env}` at attach (phase 2a column `executor_env`). This is independent of
`host`: a Claude Code CLI session or a headless reviewer on the same PC can
execute. The daemon accepts the declaration only if the row's principal is
an owner principal by `console::owner_principals`, which fails closed when
the principal store is not fresh and never includes `daemon` (§3.2).

**Who executes a ring** (phase 2a), each only if its declaration was
accepted for the ring's environment:

1. **The originating shim:** the shim whose request produced the ring. Each
   T3 ring stores it as `origin_agent_id`. It is stamped only from a
   request whose agent credential the store has checked: `send`, `lease`,
   `release`, `agents` and `heartbeat`.
   - For mail, that is the `send`.
   - For a lease grant, it is the authenticated request that ran the
     settle that made the grant. Granting and ringing are two steps today.
     `lease::settle` assigns the lease inside the caller's transaction and
     records a `lease_grant` event. `drain_lease_grants_locked` later finds
     grants without mail and sends each one from the daemon's own identity.
     The drain runs before every action except `history`, again after
     `lease`, `release`, `agents` and `leases`, and at warmup
     (`dispatch.rs`, `notice.rs`). The settle adds its authenticated
     caller to the `lease_grant` event's payload, and the drain copies it
     onto the grant's wake.
   - A settle run by prune is callerless, because prune runs in dispatch
     before any credential is checked. So is one run by the instance-less
     `leases` listing, and an expiry sweep.
   - The originator receives the claim in that response if `ring_at` is
     due, and keeps the right to claim that ring on any later request or
     heartbeat, so a ring delayed by the fan-out stagger is not orphaned.
2. **The recipient's own shim** while attached, at its 20 s heartbeat.

**Faults are charged where they happen.** A claim refused by the
executor's own checks (no matching binding, no CLI, a failed spawn) goes
back to `pending`.

- **Another executor** (an originator) gets no further claims after one
  fault until it attaches again, and the ring waits for the next eligible
  executor.
- **The recipient's own shim** is not suspended. It retries its own ring
  with `retry_at` backoff (20 s, then 40 s), and its third fault on that
  ring (counted per ring, in `host_attempts`) makes the ring `failed`,
  which withdraws `ring_mode` (§4.1). That attachment then
  gets neither claims nor a new offer; its next attach starts the offer
  again.
- Receipts follow eligibility: a ring whose only executors are suspended
  or waiting on backoff is `pending` / `host_retrying` while the
  recipient's own retries remain, and gets `unattended_at` when none
  remain (§4.8).

A non-owner sender's shim never executes. A ring it caused can still be
carried by the recipient's own shim.

**Attached** means, for a T3 row, a heartbeat within the last 45 s. T3's
release does not guarantee a detach (§3.5: a clean close posts one, a
killed process group does not), and the attachment lease lasts 60 s
(`store.rs`), so the lease alone would count a killed session as attached
for up to a minute. The heartbeat loop sleeps 20 s after each beat
completes and retries a transient failure (`adapter.rs`), so 45 s leaves
room for one slow beat.

**Phase 2b**, built only if `board-audit` shows `host_unattended` often
enough to matter: any accepted executor in the environment, at its
heartbeat.

### 4.4 Wire contract

- **Claims ride on responses** to authenticated board requests (`send`,
  `lease`, `release`, `agents`) and on `heartbeat`, and only to rows whose
  executor declaration was accepted and is not suspended, as
  `host_claims: [{wake_id, token, agent_id, thread_id, env, generation,
  count}]`, where `generation` is the route's `host_generation`.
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
  - `state: spawning` is the fence. It also needs an unlapsed claim (at
    most 20 s old, §4.5), an unchanged route generation, the recipient's
    `ring_mode` still `t3`, the ring's `route` still `t3`, and the ring
    not satisfied (§4.5), because the recipient may have resumed and
    acknowledged the mail inside the claim's window, and a cap slot,
    which it consumes (§4.5, caps). An
    originator's fence also needs the recipient still detached (§4.3);
    otherwise the ring goes back to `pending` for its own shim, which is
    not a fault, and the rings it held are released. A `detach` in between
    does not refuse it, although `detach` also bumps the generation
    counter. The fence stores `spawned_at`, its cap charge and the
    snapshot §4.5 uses (`fence_attachment`, `fence_generation`,
    `fence_attached`, `fence_turn`, `fence_running`), and the shim starts the CLI only after
    it succeeds.
  - **The shim enforces its own launch deadline.** It notes, on its
    monotonic clock, when it sent the request whose response carried the
    claim, which is no later than the claim itself. It starts the CLI only
    within 25 s of that instant, even after a successful fence, so a fence
    reply that arrives late can never launch after the daemon has moved
    on: the CLI's 30 s timeout then ends before the claim plus 60 s. A
    launch it drops is reported `not_started`, not charged as a fault.
  - A refusal found before the spawn (no matching binding, no CLI) is
    reported from `claimed` as `not_started` directly, and charged as §4.3
    says.
  - After `spawning`, exactly one of `sent`, `unknown`, `not_started` or
    `rejected` follows.
- **The daemon owns the final receipt.** Each `host_report` response
  carries the ring's receipt as the daemon now computes it (§4.8). The
  daemon stores it as the message's `wake.receipt` (§4.5), which a
  replayed `send` returns. The executing shim replaces the provisional receipt with it in
  both the text and the structured copy of its tool result. A shim never
  writes receipt text of its own.
- **Execution is the shim's, not the tool call's.** The CLI runs in a task
  the shim owns, so a cancelled MCP request does not cancel it. Only a
  `send` that carries its own ring's claim waits, up to 2 s, for a final
  report. A `lease`, `release` or `agents` response and a heartbeat return
  at once, and their claims run in the background. A send that is still
  waiting at 2 s returns the provisional receipt for the state reached
  (§4.8), and the final one is stored for replays.
- **Replays.** A `send` replayed with the same `request_id` returns the
  stored receipt, whichever is newest, and issues no claim.

### 4.5 Delivery states, holds and fencing

**Which column means "ring".** A T3 ring is a `coordination_wakes` row
whose `decision` is what the daemon decided, `rung`, with a new column
`route = t3`. The sender's receipt (`rung`, `pending`, `no_path`, `not_needed`, §4.8) is
derived from the route and the host state, and stored as the message's
`wake.receipt`. The message's `wake.decision` stays `rung`, and `queued` is
never set, for every T3 ring, so the delivery read keeps returning that
mail if the row falls back to listening (§4.1). So every query that looks for
"the daemon decided to ring" (`serve_wake`, `park_gate`, `board-audit`)
sees T3 rings, and each one says below how it treats them.

New wake columns (phase 2a bump): `route`, `origin_agent_id`, `claimed_by`,
`claim_token`, `claimed_at`, `claim_until`, `host_state`, `host_attempts`,
`retry_at`, `held_by`, `spawned_at`, `spawn_charges`, `fence_attachment`,
`fence_generation`, `fence_attached`, `fence_turn`, `fence_running`, `cover_ended`, `resent`, `sent_at`, `unattended_at`. New agent
columns: the turn counters the daemon last had for the row, the
attachment generation of its latest attach, and when it accepted the
latest owned turn end (a duration anchor for the attached no-turn rule).

| State | Entered when | Next |
| --- | --- | --- |
| `pending` | The daemon decides to ring a row whose `ring_mode` is `t3`, a hold ends, another executor's claim was refused, or a no-turn rule fired on an `unknown` ring not yet re-sent | `held`, `claimed`, `satisfied`, `capped` |
| `held` | Another send to the recipient covers it (below) | `pending` when the hold ends, `satisfied` |
| `claimed` | An eligible executor takes it (`claim_until` = now + 20 s) | `spawning`; `not_started` for a refusal before the spawn; `satisfied` or `capped` when the fence finds it so; back to `pending` if the claim lapses |
| `spawning` | The fenced report succeeds. `spawned_at`, a cap charge and the fence's snapshot are stored, and `claim_until` becomes the claim plus 60 s | `sent`, `unknown`, `not_started`, `rejected` |
| `sent` | The CLI exits 0 and its `--json` thread id matches. The run id and `sent_at` are stored, and `served_at` is set, as for a listener ring | Terminal |
| `unknown` | Timeout or lost reply after the spawn, or the claim lapsed in `spawning` | `pending` once, when a no-turn rule fires for it (§4.5 holds), because that rule is the evidence that T3 started no turn; otherwise terminal. Never retried on the timeout alone, because T3 may have accepted it |
| `not_started` | The spawn failed, or the T3 server was unreachable, before T3 accepted anything; or the executor refused the claim | `pending`, charged as §4.3 says; `failed` after three faults at the recipient's own shim. An unreachable server is not a fault and retries with backoff (20 s, doubling to 10 min) until the ring is satisfied |
| `rejected` | T3 answered and refused: thread not found or archived | Terminal. The route is marked stale and `ring_mode` is withdrawn (§4.1) |
| `failed` | Three local faults at the recipient's own shim | Terminal, logged. `ring_mode` is withdrawn (§4.1) |
| `satisfied` | The ring's purpose is gone | Terminal |
| `capped` | The host-send cap is reached | Terminal, logged |

**Satisfied** is decided from acknowledgement and the grant, never from
activity or from reading. An attach, a heartbeat or an unrelated send all
advance `last_activity` before anything is read. A `receive` without
acknowledgement is how a subagent reads its parent's board
(`plugin/hooks/subagent-board-guard.sh` lets it through and refuses its
`ack`). It is checked at every step that could still lead to a spawn: at
every claim, at the fence, whenever a hold ends, and before an `unknown`
cover is re-sent. A ring found satisfied at the fence ends `satisfied`,
the fence is refused and nothing is launched, which is not a fault:

- every message the ring is for is acknowledged or expired;
- for a lease grant, the recipient no longer holds the grant;
- the recipient has a live park and the park filters refuse the ring.
  These are the done-park reopen rule and `park_authorized`, which the
  claim selector applies to every row with a live park. `serve_wake`
  computes them only for Codex rows (`wake.rs`, `live_park` is read only
  when `codex`), and they never apply to a row without a park. So urgent
  mail to an unparked T3 row, which the daemon decided to ring, is never
  filtered out here.

**Turns, by order rather than by clock.** Holds and the Stop gate need to
know which turn a notice started. Comparing a turn's start with the time of
the send cannot tell. T3 starts the run before its CLI returns (§2.4), the
hooks stamp whole seconds on the recipient's clock, and the daemon stamps
the send on its own clock. So the design never orders two events by
comparing timestamps, from one clock or two. Timestamps measure only
durations on the daemon's clock (the 20 s, 45 s and 60 s windows). Order
comes from three counters, each with one writer:

- **Turn sequence.** The prompt hook (`coordination-prompt.sh`), which
  already writes `<key>.turn` on every prompt, also increments
  `<key>.turn-seq`. The Stop hook (`stop-wake.sh`, the bash command Claude
  Code runs on every platform) writes the turn-end record `<key>.turn-end`
  on every allowed Stop and on StopFailure: the sequence of the turn it
  lets end, plus the attachment tag it finds in the `<key>.t3` marker
  (below), or no tag when there is no marker. A Stop the gate blocks
  writes nothing, because that turn continues. Both are local file writes
  in the existing scripts, so `hooks.json` and the Codex hook pins
  (`tests/test_codex_hook_launcher.py`) are unchanged. The files are per
  session key, so the sequence keeps rising across a release and resume.
  Order rests on it never going back. Both of the shim's deleters of hook
  files name `<key>.turn` exactly: the removal at a clean close and the
  24-hour sweep of stale files (`adapter.rs`, `sweep_stale`). So they
  leave `.turn-seq` and `.turn-end` alone, and those files must join
  neither. If they are lost anyway, the attach reply carries the
  daemon's latest `turn` for the row, the shim copies it into the marker
  as a floor, and the prompt hook writes the greater of its increment and
  the floor plus one, so the prompt hook stays the sequence's only
  writer. The daemon's highest `turn` for a row only rises; a report
  below it, which only a lost counter produces, is judged by attachment
  (below).
- **Attachment generation.** `attach` already increments the row's
  `generation` whenever the previous attachment's lease has lapsed, and a
  recovery re-attach of the same process keeps its attachment id
  (`store.rs`, `attach`; `adapter.rs`, `reattach`). `detach` increments it
  too (`store.rs`, `detach`), so this spec uses only the generations an
  attach returned, and only to order attachments. It calls them
  *attachment generations*, to keep them apart from the route's
  `host_generation` (§4.2).
- **The marker and the tag.** Today the shim generates its attachment id
  just before attaching (`adapter.rs`, `enter_steps`); phase 2a generates
  it once, before the first attach attempt, and keeps it, so the marker
  and every attach attempt, including retries after `attachment_busy`,
  carry one id. Before that first attempt, it writes `<key>.t3`
  holding that id, replacing any marker an earlier process left, and it
  adds the attachment generation from every attach or re-attach reply.
  The marker also says whether the row's route is admitted, which gates
  the post below. The tag the Stop hook copies into a turn-end record is
  the marker's attachment id, with its generation once there is one. A
  record written with no marker at all (an older shim) is untagged.
- **What the hooks need is on disk before the attach request.** The Stop
  hook asks the gate, and posts, only when `<key>.agent` names the row
  (`stop-wake.sh`). Today the shim writes that file after its attach
  reply (`adapter.rs`) and removes it at a clean close, so a notice turn
  whose prompt and Stop both come before the attach reply would never be
  gated. In phase 2a a shim that writes the marker (one whose host is T3,
  §4.2) also writes `<key>.agent`, at the same point: in `enter_steps`,
  once its registration is loaded or made and the binding check has
  passed, before the first attach request. The agent id is the
  registration's, which every later attach keeps, so the other readers
  of `<key>.agent` (`session-start.sh`, `coordination-start.sh`,
  `subagent-board.sh`, `lifecycle.ps1`) see the same address they see
  today, only earlier. The agent address and the attachment id are then
  both there for any turn the process runs. Only the generation and the admitted flag
  wait for the reply, and the rules above handle their absence.

Reports reach the daemon three ways, all applied idempotently (a report
the daemon already has changes nothing):

- **At attach.** `attach` and `reattach` carry the current `turn` and the
  turn-end record from the files, so the daemon's counters are current
  from the attachment's first moment, and an end this process wrote
  before its attach reply arrives with the attach itself.
- **Relay.** Every heartbeat carries `turn` and the turn-end record, read
  from the files, as it already relays the Stop hook's listener records
  (`liveness.rs`).
- **Post.** The Stop hook also posts `POST /api/hook/turn-end?agent=<id>&
  attachment=<id>&generation=<g>&turn=<seq>` as a fast path, in the
  background with a 2 s limit like the `woke` marker, with `failure=1` on
  StopFailure, when the marker says the route is admitted. The daemon
  accepts it only for the row's current attachment id. A lost or refused
  post is repaired by the next relay, so turn state never rests on one
  message.

From these:

- **Whose end it is.** An end belongs to the attachment whose id its tag
  names, under the generation in the tag, or, when the tag has none
  because the end came before that process's first attach reply, under
  the generation that attach returned. An untagged end, or one tagged
  with another process's id, belongs to no current attachment, whatever
  its sequence. So an end left on disk by an earlier process, received by
  the daemon or not, and whether or not a marker existed then, never
  counts for a new one, and a new process's first turn still closes when
  it ends before its first heartbeat or before its attach reply, because
  the relay or the attach carries a record tagged with its own id.
- **A turn is open** on an attachment until it has an end of its own;
  after that, while the latest `turn` that attachment reported is greater
  than its latest owned end. Open and running are judged only from the
  current attachment's own reports, so a predecessor that died mid-turn,
  or a lost counter whose reports sit below the row's highest `turn`,
  never keeps its successor open. A new attachment therefore starts open: a T3 provider
  process attaches as its turn starts (Appendix A: agent file, then turn
  stamp 4 s later), and its prompt hook can run well after the attach on a
  long thread (§2.1). A recovery re-attach between turns also starts open,
  which costs at most the 60 s below. That presumption serves claim
  selection only: a turn was *observed running* only when the current
  attachment has reported a `turn` (by its attach or a relay) and has
  either no owned end yet or a `turn` above its latest owned end.
- **The fence's snapshot.** The `spawning` fence (§4.4) stores on the ring
  the attachment id and generation of the row's latest attach, whether the
  recipient was attached, `fence_turn` (the highest `turn` the daemon had
  for the row, which only rises), and whether a turn was observed
  running.
- **A turn is after a send** in one of two ways, judged by the attachment
  it belongs to (a turn end) or by the tag the gate call carries (a
  running turn at the Stop gate):
  - it belongs to a later attachment than the fence's: another attachment
    id, which can only have attached after the fence (a different id
    cannot attach while the fence's lease lives, `attachment_busy`) or
    not attached yet (a tag without a generation, for instance behind the
    old attachment's unexpired lease). Its sequence does not matter. It
    is normally above `fence_turn`, and is at or below it only when
    `<key>.turn-seq` was lost and the floor has not yet reached the
    prompt hook (its prompt ran before the attach reply), which this
    rule also covers;
  - or it belongs to the fence's own attachment, its sequence is greater
    than `fence_turn`, and it runs under a later attachment generation
    than the fence's, or under the fence's own if the recipient was
    attached at the fence. A tag with the fence's id but no generation
    yet (its attach recorded, the reply not yet at the shim) is judged
    under the generation the daemon recorded for that id.

  Sequence decides only within the fence's attachment, because a
  recovery re-attach keeps its id and the turn open at the claim can end
  after it under a later generation. A record left by an earlier process
  is owned by no current attachment (above), so it never counts. A wrong
  block costs the turn one mail read, and a second turn only in the
  queued-send race §4.10 accepts.
- **Positive presence.** The offer needs an end that belongs to one of the
  row's attachments (§4.1), so a stood-down row's hooks were shown to
  work; a record left by an earlier process never belongs to the current
  one, because the files survive a release and a broken hook. No clock
  fallback is needed.
- If the Stop-hook continuation turns out to run the prompt hook too
  (probe 27), it raises the sequence once more, and the continuation's
  Stop writes the matching `turn_end`, so turns still open and close in
  step. One effect remains: when the recipient's own shim claimed during
  an open turn (the 60 s rule below) and that turn's Stop was blocked, the
  continuation reads as a turn after the send, and its end can release a
  hold one turn early, costing one more notice turn.

**Holds.** A ring is never satisfied because another ring exists. It is
held, and checked again when the hold ends, only while another T3 send to
the same recipient covers it:

- **Covered:**
  - while that send is `claimed` or `spawning`, so there is one send in
    flight per recipient;
  - after it reaches `sent` or `unknown`, until the turn it should start
    has ended. That is the first of:
    - **turn end:** a turn after the send (above) has ended;
    - **no turn, detached:** the recipient was detached at the fence, and
      80 s after the claim no attachment of a later generation has
      opened. In Appendix A, T3 started the provider session within a
      second of the CLI call, and the fence comes at most 20 s after the
      claim (below), so at least a minute after the spawn with no attach
      means T3 did not start a turn;
    - **no turn, attached:** the recipient was attached at the fence, and
      60 s after the fence, or, if a turn was observed running at the
      fence (§4.5 above, not merely presumed open after an attach), 60 s
      after the daemon accepted an owned end at or above `fence_turn`
      (an earlier turn's end never starts this clock), the daemon has no
      `turn` above `fence_turn`. An
      attached process starts a queued notice at once, with no resume, and
      60 s spans at least two relays, so a T3 send that was never accepted
      (an `unknown` T3 refused) cannot keep the recipient's other rings
      held while it stays attached;
    - **session gone:** an attachment after the send, or the one attached
      at the fence, stops heartbeating (no longer attached in §4.3's
      sense), so its process died or was released without reporting.
- **An `unknown` ring is re-sent once.** The no-turn rules above run for
  every `unknown` ring not yet re-sent, whether or not it holds anything,
  lease-grant rings included. When one fires, the ring returns to
  `pending`, because the same evidence that frees held rings says T3
  started no turn for it. A flag on the ring, `resent`, allows this once;
  a second `unknown` is terminal. A ring whose turn end, session-gone rule
  or backstop came first is never re-sent, because those do not show
  that T3 started nothing. **The first rule to end a cover is stored** on
  the ring (`cover_ended`, with which rule) in the transaction that
  applies it, and no rule is evaluated again for that send, so a later
  attach that makes session-gone false again cannot revive the attached
  no-turn rule. That rule is also judged only while the fence's
  attachment id is still the row's attachment; once another replaces it,
  only the session-gone rule and a later turn end decide. A re-send needs an unreserved cap slot (caps,
  below), a grant ring's included. `host_attempts` keeps counting only
  the recipient's own faults toward `failed`.
- **Lapses apply when read.** Every query that reads a ring's state (claim
  selection, the fence, the Stop gate, receipts, `settle`), and every
  write that changes a recipient's liveness (`attach`, `detach`, a
  heartbeat), works in one transaction in this order: first the request's
  own reports (the `turn` and turn-end record an attach or heartbeat
  carries, a turn-end post), so a heartbeat that carries the notice
  turn's start is never beaten by the deadline it answers; then every
  lapse and no-turn deadline that has passed for that recipient's rings,
  in the order they fell due, so a read after two deadlines applies the
  earlier one's outcome; and only then the liveness change, so an attach
  cannot erase the evidence a passed deadline rested on. Claim selection does
  this for every recipient whose rings the caller could carry, before it
  picks candidates, so a lone `unknown` ring is re-sent at the next
  request or heartbeat of a session that can carry it, and a dead
  executor's lapsed cover cannot keep another ring held or unclaimable
  until some sweep runs.
- **Every cover is bounded from its claim.** A claim must reach the fence
  within 20 s, or it lapses and its held rings are released. After the
  fence, `claim_until` is the claim plus 60 s: the CLI's 30 s timeout
  (§4.7) starts at most 20 s after the claim, so it always ends inside
  that window, and a lapse in `spawning` becomes `unknown`. The no-turn
  rule for a detached recipient fires at the claim plus 80 s, at least
  60 s after the spawn. So a detached recipient's held rings are released
  at most 80 s after the covering claim unless the recipient attached,
  and a late fence cannot stretch that.
- **Ends at once** when the covering ring leaves a covering state: it
  ends `not_started`, `rejected`, `failed`, `satisfied` or `capped`, or it
  returns to `pending` before the fence, whether by a lapse, a refused
  originator fence or a Stop-gate block. Holds are not a stored fact that
  can go stale: `held_by` is re-checked against the cover's state in the
  same transaction as every transition of the covering ring, so no path
  out of `claimed` or `spawning` leaves a ring held behind a cover that no
  longer covers it.
- **Backstop:** 30 minutes after the covering spawn, whatever else is true.
- **Never held:** a lease-grant ring, because its grant lapses about five
  minutes after it is made (`lease.rs`, the grant window), and a hold
  could outlast it. It is claimed alongside a mail claim, under its own
  reserved cap slot (§4.6).
- **Why every hold ends while an executor still exists.** Under T3, both
  the recipient's own shim and the originator's live at least 120 s after
  their turns end.
  - A turn-end hold, or an attached no-turn hold, ends while the
    recipient's own shim is attached, so that shim claims whatever is left
    at its next heartbeat.
  - A detached no-turn hold ends 80 s after the claim, inside the 120 s
    of an originator that claimed during its own turn. A staggered ring
    claimed on a heartbeat between turns can outlive its originator; it
    then gets `unattended_at`, as below.
  - A session-gone hold ends 45 s after the last heartbeat. The originator
    is then alive if the resumed turn died within about 75 s of the spawn.
  - A later death, or the 30-minute backstop, can find both gone. The ring
    then gets `unattended_at`, as any ring nobody can carry does, and the
    recipient's next attach carries it.

**The Stop gate.** `Store::park_gate` blocks a parked session's Stop when
mail rang after its park. Its `rung_since_park` query today takes every
wake whose decision is `rung` (`store.rs`), so it would count T3 rings and
block a turn that this design allows, giving one ring two turns. It is
narrowed to listener rings (`route` unset or `listener`). For a row whose
`ring_mode` is `t3`, an explicit predicate runs first, for parked and
unparked rows alike, over unacknowledged, unexpired mail with a T3 ring.
The gate call carries the turn's sequence and the marker's tag, read
from the same files as the report. T3 Claude sessions run the plugin's Stop hook: the probe thread in
Appendix A was held for a status update by it.

- **Block** when the ring is `pending`, `claimed`, `not_started`, `failed`
  or `capped`, or `held` behind a send that has not reached the fence.
  Reading it in the running turn is cheaper than a new turn, and
  acknowledging it satisfies the ring. This also stops a turn the user
  started, or a fallback turn, from ending without the mail.
- **The block takes ownership of every ring it blocks for that has not
  reached the fence.** In the same transaction, each `claimed` one returns
  to `pending` with its token cleared, so its executor's fence is refused,
  and the rings it held are released (holds, above). Then every one of
  them, `pending`, `not_started` and the rings just released included,
  gets `retry_at` = the later of its own `retry_at` and now + 60 s, so no
  claim is offered while the continuation reads and an earlier backoff is
  never shortened. If the fence committed first, the ring is `spawning`
  and the next rule applies instead. The fence and the gate lock the
  recipient's wake rows in one order, so exactly one of them owns each
  ring.
- **Block** when the ring is `spawning`, `sent` or `unknown`, or `held`
  behind such a send, and the running turn is after that send. This is
  the notice's own turn, and it must read what it was woken for.
- **Allow** when the ring is `spawning`, `sent` or `unknown`, or `held`
  behind one, and the running turn is not after it. The notice is queued
  behind this turn and will start the turn that reads it; blocking too
  would give one ring two turns.
- **One message.** When the park ask (`store.rs`, the update check) also
  applies, the block returns one message naming both: acknowledge the mail
  (`memory_message receive` with `ack: true`), then update the park.
- **The gate blocks once per turn.** `stop-wake.sh` asks it only when the
  Stop is not already a continuation (`stop_hook_active`), so the
  continuation's Stop is never asked and the turn then ends. A model that
  ignores the block therefore ends its turn with the mail unread. A `sent`
  ring is terminal and is not sent again; the rings the block took are
  claimed after that turn ends and start one more notice turn, which the
  host-send cap bounds.

**Claim selection.** A new `claim_host_wakes(caller)`, not `serve_wake`,
offers claims, because `serve_wake` assumes a listening row: it returns
nothing for a non-listening Claude row, sends a non-listening Codex row to
`no_steer_path`, and never re-offers a ring served more than 25 s ago.

- It reuses `serve_wake`'s mail join (decision `rung`, unacknowledged,
  unexpired, a lease grant still held) and its privileged-first order. It
  applies the park filters as above.
- Its candidates are `route = t3` rings that are due (`ring_at`), `pending`
  past any `retry_at` (or `claimed` past `claim_until`, or `not_started`
  past `retry_at`), not held, whose recipient has `ring_mode = t3`, and
  that the caller can carry.
- **Who can carry a ring** is one predicate, `can_carry(executor, ring)`,
  used by claim selection, by `lease::settle` (§4.6) and by every receipt
  that names an executor (§4.8), so no path grants or promises what a
  claim would refuse. The executor's declaration must be accepted for the
  route's environment, its principal must be an owner principal now
  (stored owners only while the principal store is fresh, §4.1), its
  claims must not be suspended (§4.3), and it must be one of the two
  roles below. Settle and receipts ask who can carry the ring, so they
  apply the roles without the timing clauses (a heartbeat, an open turn):
  - the ring's `origin_agent_id`, while the recipient is not attached. An
    attached recipient is in a turn or between turns, and its own shim
    covers both;
  - the attached recipient itself, on a heartbeat, while no turn is open
    (above). It may also claim while a turn is open once `now` reaches
    the latest of: the ring's due time plus 60 s, its own attachment's
    opening plus 60 s, and the ring's `retry_at` (which a Stop-gate block
    has already set 60 s ahead, so the block is not counted twice). A turn can
    end with no hook at all (a user interrupt, or a hook copy that no
    longer parses), and the worst case is one notice queued behind a long
    turn, whose Stop the gate then allows. Counting from the attachment's
    opening means a ring that waited through a release is not claimed in
    the first minute of the resume, so the resumed turn reads it first.
- It offers at most one mail claim per recipient, and that recipient's
  other mail rings are then held by it. Lease-grant rings are never held
  and are claimed alongside.
- It has no listening precondition and no `no_steer_path` branch.
  Re-offers are governed by `claim_until`, `retry_at` and holds, not by
  `served_at`.
- `serve_wake` skips `route = t3` rings, so a listener and an executor are
  never both offered one ring.
- **A ring whose row left the T3 path goes back to the listener.** Any
  return to `pending` (a lapse, a `not_started` after the fence, a hold
  ending) on a row whose `ring_mode` is no longer `t3` moves the ring to
  `route = listener` and clears its token, in the same transaction.

**Caps.** The existing caps apply before the ring is decided. One new
daemon cap counts spawns, not rings: per recipient row and per
`(host_env, host_thread_id)`, across all reasons (maintainer, conductor and
lease grants included). Each fence records its own charge (the ring's
`spawn_charges`, one time per fence, at most two because a ring is re-sent
at most once), and `spawned_at` stays the latest fence's time for the
30-minute backstop, so a re-send never overwrites the first send's charge.
A spawn that ends `not_started` removes only its own charge, because T3
accepted nothing. The default is 12 an hour, because each send can resume
a whole session. Every grant to a T3 waiter, attached or released,
reserves one slot in the grant's own transaction (§4.6); the reservation
is for that ring's first spawn and is freed when the ring is satisfied,
reaches a terminal state without a spawn, or the grant lapses unsent.
**A slot is taken at the fence, not at the claim.** The fence, in its own
transaction, consumes the ring's own reservation if it has one, or else
an unreserved slot; if neither exists the ring ends `capped`, the fence
is refused and nothing launches, which is not a fault. Claim selection
offers a claim only when the same test passes then, so a refused fence
is rare, but a grant reserved between a claim and its fence is always
honoured. A re-send, a grant's included, has no reservation and needs an
unreserved slot. A mail ring needs no reservation, because a capped mail
ring loses nothing: its mail stays queued.

**The audit column.** `unattended_at` records when a ring first had no
eligible executor (§4.8). It is separate from `host_state`, so marking it
never makes a ring unclaimable.

### 4.6 Reachability: lease grants and the roster

A released T3 row with a live park is a parked session, not a dead one, but
it is reachable only when an executor is in hand.

- **`lease::settle`** keeps its query for every other waiter. For a waiter
  whose `ring_mode` is `t3`, a T3 test replaces the recency test. The
  recency test is `lease_until > now - 60 OR last_activity > now - 60`, and
  it would pass a just-released session for 60 s with nobody able to ring
  it. The waiter is eligible when the host-send cap has an unreserved
  slot for it, which the settle reserves in the same transaction as the
  grant (§4.5, caps), so two grants in one settle cannot share the last
  slot and the second waiter keeps its ticket; and either:
  - it is attached in §4.3's sense (a heartbeat within 45 s) and
    `can_carry` (§4.5) holds for its own shim, so that shim claims at its
    next heartbeat; or
  - all of these hold:
    - it has a live park;
    - the settle's authenticated caller (§4.3) passes `can_carry` as the
      grant's originator, so it can claim the grant in the response;
    - the drain can run in that request, because it does nothing while the
      daemon is not ready (`notice.rs`).

  A T3 waiter with no free cap slot is passed over even while attached,
  where the Stop gate could deliver the grant without a send; its ticket
  is kept, so nothing is lost.
  Otherwise the settle skips that waiter and keeps its ticket, so a lease
  is never held for a T3 waiter that nobody can ring. A later settle run
  by an executor on that machine grants it; any `agents` listing runs one.
- **`pseudolife-mcp lease check --`** and the suite-lock mirror's `lease
  hold` release through the lease command's own board client and
  registration, and discard the release reply
  (`rust/shim/src/cli/lease/board.rs`). They are never executors, so their
  settles skip a released T3 waiter, as above. Wiring them in is out of
  scope. This answers §9 question 5.
- **The ticket and the row survive the release.** Two sweeps would delete a
  released waiter: settle's departure sweep (`lease.rs`, `lease_dequeue` /
  `departed`), and `Store::prune`, which deletes an inactive agent row with
  no mail and then every lease ticket whose row is gone (`mail.rs`). Both
  exempt a row with `ring_mode = t3` while its park is live, as the roster
  does below.
- **`ring_mode` outlives the attachment.** A released row keeps its mode
  until an attach that does not confirm it withdraws it (§4.1, step 3).
- **`Store::roster_read`** keeps listing a released row with `ring_mode =
  t3` while its park is live, instead of dropping it after an hour.
- **`fanout_scope` is unchanged.** Whether released T3 rows should receive
  `project:` and `all` mail is its own question (§9).
- **The coordinator-liveness guard (F4)** gets its own design when it is
  built.
- **The Codex `attention` branch** (`wake.rs`, `let attention = …`) is
  unchanged in phase 2a. It applies only to rows with the `codex` key, and
  T3 Codex rows cannot hold `ring_mode = t3` until T3 marks their provider
  session (§4.2). Decisions for T3 Claude rows are therefore exactly
  today's. How `attention` maps onto the T3 path is settled when the marker
  exists.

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
  batch-file argument escaping, and probe 25 must pass a real `%3A` id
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
| The sender executed; `unknown`, and a re-send is still possible | `rung` | `host_unconfirmed` | None. The text says T3 may have accepted the notice and its acceptance is unconfirmed; do not resend yourself, because if T3 accepted it a second notice would start a second turn. If the board then sees no turn start (80 s after the claim for a released recipient; for an attached one, 60 s after the send or after the turn it was in), which shows T3 did not, other mail to the recipient is no longer held, and the notice is sent once more when the cap has room and a session on the recipient's machine can carry it |
| The sender executed; `unknown` with no automatic attempt left: re-sent already, or ended first by a turn end, the session-gone rule or the backstop (§4.5) | `rung` | `host_unconfirmed` | None. The text says acceptance is still unconfirmed and the board will not send again; the mail stays queued for the recipient's next turn, so tell the maintainer if it is urgent |
| The sender executed; `not_started` because the T3 server was unreachable | `pending` | `host_retrying` | None. The sender's session retries with backoff |
| The sender executed; `not_started` by its own fault (no binding or CLI) | From who can carry it now: `pending` / `recipient_executor`, `pending` / `host_retrying` while the recipient's own retries remain, or `no_path` / `host_unattended` | As that row says |
| The sender can execute, but `ring_at` is still ahead (fan-out stagger) | `pending` | `staggered` | None. The sender's own session sends it when due |
| Held behind another send (§4.5) | `pending` | `held` | None. The text says a notice to this recipient is already in flight or has just been sent, and this ring follows if that notice does not start a turn that reads it |
| The recipient is attached (§4.3) and `can_carry` holds for its own shim (§4.5) | `pending` | `recipient_executor` | None. The recipient's own session reads it before its turn ends, or rings it between turns |
| No executor passes `can_carry` now (§4.5) | `no_path` | `host_unattended` | The fallback below |
| `failed` (three faults at the recipient's own shim) | `no_path` | `host_send_failed` | The fallback below |
| `rejected` (thread gone or archived) | `no_path` | `host_route_stale` | None that reaches the thread. The mail stays queued for the recipient's next session; tell the maintainer if it is urgent |
| Capped | `capped` | `host_cap` | None |
| `satisfied` before any notice launched: the mail was acknowledged, the grant is gone, or the park now refuses it, including at the fence | `not_needed` | `host_satisfied` | None. The text says the wake is no longer needed and no notice was sent |

Every state a ring can end in has a row, and a row for an executed ring
applies whoever executed it, since a replay returns the newest stored
receipt. The `host_unconfirmed` text is chosen when the receipt is
computed, so a replay after the re-send is ruled out never repeats the
first row's promise.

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
  starts a turn, and its shim attaches.
  - While it is attached, no originator may claim the pending ring, and
    its own shim may not either while that turn is open (§4.5), until
    60 s after the attachment opened.
  - The Stop gate blocks that turn's Stop until it acknowledges the mail,
    which satisfies the ring, and the block takes the ring so no claim is
    offered for 60 s. The gate blocks once per turn, so a model that
    ignores it ends the turn anyway; the ring is then claimed after that
    turn ends and costs one more turn.
  - So the fallback's turn is the only turn, and the sender does nothing
    more.
- **Phase 1** has no executors, so every detached T3 row gets
  `host_unattended`, and the owner text carries the same fallback, which
  is §6.1's phase 0 action.
- **The audit sees what the receipt cannot.** A ring that has no eligible
  executor gets `unattended_at` (§4.5). That happens when it is decided,
  when it is still unclaimed two recipient heartbeats after it is due, or
  when its recipient stops heartbeating first. `board-audit` counts those
  rings toward the phase 2b decision.
- **Rows without `ring_mode = t3`** keep today's decisions and reasons,
  with text keyed on `host_kind` where it is known. `listener_rearming`
  keeps its "no resend needed" wording.

### 4.9 The hard cases, walked through

1. **Unrelated activity.** A recipient sends unrelated mail, heartbeats or
   re-attaches between the ring decision and the claim. None of these
   acknowledges the mail, so the ring stays due. A re-attach only changes
   who may claim it (§4.5).
2. **Two quick sends to two released peers.** The first ring is due, so the
   worker's shim claims it in the response and sends. The second is
   staggered, and its sender gets `pending` / `staggered`; the worker's
   shim claims it at its first request or heartbeat after `ring_at`. If
   the worker's session ends first, the ring gets `unattended_at`.
3. **Three workers finish while the conductor is resuming.** The first send
   reaches `sent`, and the next two are held by it. The Stop gate blocks
   the conductor's resumed turn while any of the three is unacknowledged,
   and acknowledging them satisfies both held rings: one turn, not three.
   A model that ignores the once-per-turn block leaves the held rings due
   after that turn ends, so they cost one more turn, not two. If the
   conductor is still attached between turns, its own shim claims on a
   heartbeat and the notice starts its next turn; that turn is after the
   send by sequence and attachment generation (§4.5), and the hold ends
   when it ends. If the resumed turn is short and ends before the first
   heartbeat with its post lost, the first relay still ends the hold: the
   record is tagged with the new attachment's id, and its sequence is
   above `fence_turn`.
4. **The notice's turn dies before reading.** The first send reached
   `sent`, and the turn errored before acknowledging. StopFailure writes
   the turn end (posted at once, relayed at the next heartbeat in any
   case), which ends the hold. The conductor's own shim is attached for
   another 120 s, and at its next heartbeat it claims the held rings. They
   start a new turn. The failed ring itself is `sent` and terminal: if it
   was the only ring, its mail waits for the next turn (§4.10, accepted
   gaps).
5. **The first notice's fate is unknown.** A worker's send to the parked
   conductor ends `unknown` (the CLI timed out after spawning), and its
   sender got `rung` / `host_unconfirmed`. A second worker's milestone
   arrives; its ring is held, and its sender gets `pending` / `held`.
   - If T3 accepted the first notice, the conductor attaches, and the
     Stop gate blocks its turn while either message is unacknowledged.
   - If it did not, no attach follows, so 80 s after the first claim the
     hold ends, whenever in its 20 s window the fence came. If the first
     worker died just after its fence, its claim has already lapsed to
     `unknown` at the claim plus 60 s, because every clock runs from the
     claim (§4.5). The first ring also returns to `pending` once, since
     the same rule shows T3 started nothing for it. Both workers are still
     inside their 120 s; the second worker's shim claims at its next
     request or heartbeat, and one notice covers both rings, because only
     one mail claim per recipient is offered.
   - If the conductor was attached and T3 refused the send, the attached
     no-turn rule fires 60 s after the fence, or 60 s after the end of a
     turn observed running at the fence, and the conductor's own shim
     claims; again one notice covers both.
   - Each sender got one accurate action: none. The first sender's
     `host_unconfirmed` text says the board may send once more if no turn
     starts, which is what happens here; a replay after a second
     `unknown` says no further attempt follows.
6. **A notice queued behind a long turn.** An attached recipient is in a
   long turn. No originator may claim while it is attached, and its own
   shim claims only between turns, so usually nothing queues behind the
   turn, and the Stop gate makes the turn acknowledge the mail before it
   ends. After a ring has been due for 60 s its own shim claims anyway
   (§4.5), so a notice queues behind the turn; the gate then allows that
   turn's Stop, and the queued notice starts the turn that reads it. One
   ring, one turn either way.
7. **A hard kill 110 s after the turn.** A sender on another machine gets
   `pending` / `recipient_executor`. If the recipient's heartbeat claims
   before the kill, the send starts a turn. If not, the recipient stops
   heartbeating, so 45 s later it no longer counts as attached, and the
   ring gets `unattended_at` unless an originator on its machine can
   claim it.
8. **A sender's fallback by hand.** A sender on another machine got
   `host_unattended` and sent the fixed line with `t3_thread_send`. The
   thread resumes and attaches. Nobody claims while its first turn is
   open, for at least 60 s after the attach, and the Stop gate blocks that
   turn until it acknowledges the mail. There is no second turn unless
   the model ignores the block, or the turn runs past a minute without
   acknowledging, when its own shim queues one notice behind it.
9. **A broken executor elsewhere.** A worker's shim
   claims a ring but has no matching binding, perhaps because it runs
   under another OS user. Its refusal is charged to it: it gets no more
   claims until it attaches again, and the ring goes back to `pending`.
   The recipient's `ring_mode` is untouched, and the ring waits for the
   recipient's own shim or another originator.
10. **A broken CLI at the recipient.** The recipient's own shim retries at
    20 s and 40 s; its third fault makes the ring `failed`, and
    `ring_mode` is withdrawn. That attachment gets no new offer. The next
    heartbeat reply has no `ring_via`, the listeners re-arm, and the T3
    rings move to `route = listener`. If the session is already released,
    the owner sender gets `host_send_failed` and the fallback.
11. **Mixed versions.** See the table in §4.1. No combination produces both
    a listener ring and a host send, and no combination drops today's
    listener.
12. **A conductor broadcast.** Fan-out and its per-recipient decisions are
    unchanged. Each T3 recipient's ring goes through §4.3, holds and the
    cap.
13. **T3 closed.** The CLI cannot reach the server: `not_started`, retried
    with backoff until the ring is satisfied.
14. **A lease freed while the only waiter is a released T3 session.** If
    the freeing request is an authenticated one from an accepted executor
    on its machine, the daemon is ready and the cap has room, the grant is
    made and that executor carries its ring, which is never held. A `lease
    check` release, a prune, a `leases` listing or a lease expiry skips
    the waiter and keeps its ticket until a settle run by such an executor.

### 4.10 Threat model

A host send starts a turn with the maintainer's local T3 credentials, so it
is a guard that acts for the maintainer.

**What must never happen:**

- peer text in a host turn;
- a send to a thread on another machine or T3 environment, or to a thread
  whose row did not register from this machine;
- an executor acting for a non-owner principal;
- an unvalidated value reaching a process spawn;
- one ring producing two turns, or two executors spawning for one ring
  (the one exception is a wrong no-turn signal before the single re-send
  of an `unknown` ring, an accepted gap below);
- a host send outside the daemon's decision and caps.

**Controls:**

- the fixed notice on stdin;
- the environment-id match and the local route binding;
- `console::owner_principals`, failing closed;
- positive host recognition, one live route per thread, and no routes on
  subagent rows;
- the thread-id charset and CLI-path rule, with anything else refused;
- batch escaping, environment stripping and the job object;
- the two-step attach agreement, which stands a session down only with an
  accepted executor and a confirmed binding;
- originators stamped only from requests whose agent credential was
  checked;
- `host_report`'s claimant, token, principal and transition checks, the
  fenced `spawning` report, at-most-once states, holds and the caps.

**Accepted gaps:**

- A process of the same OS user can write a local binding for any of its
  own threads. It can already run the `t3` CLI itself, so this grants
  nothing.
- A notice can still queue behind a running turn in three cases: the
  recipient's own shim claims on a heartbeat just as a user's prompt
  starts a turn the relay has not yet shown; a ring due for 60 s is
  claimed during a long turn (§4.5); or a send races a resume within the
  heartbeat window. The queued notice is still the ring's one turn, or
  costs one short extra turn when the racing turn already read the mail;
  the cap bounds it.
- A resumed turn that dies more than about 75 s after the spawn, without a
  hook, can leave its rings to the recipient's next attach (§4.5).
- A lone ring whose notice turn fails (a sign-in expiry, say) is `sent`
  and terminal; its mail waits for the recipient's next turn. Reopening
  it would retry a send T3 accepted, which this design never does.
- A turn interrupted after the gate took its rings leaves them unclaimed
  for 60 s, then its own shim claims them.
- A live recipient whose heartbeat stalls past 45 s reads as detached, so
  an originator may fence and send to it. Unless its attachment lease
  also lapses, no later attachment generation follows, so the notice's
  turn is not recognised as after the send: the gate allows its Stop, and
  its held rings are released by the detached no-turn rule 80 s after the
  claim. The notice itself still tells the model to read its mail.
- An `unknown` ring returns to `pending` once when a no-turn rule fires
  (§4.5). If that signal is wrong (the stalled heartbeat above, or a T3
  start slower than the window), the recipient gets one more notice turn,
  which the cap bounds; a `sent` ring is never retried, and a second
  `unknown` is terminal. The gate does not block on `unknown` in every
  turn instead, because that would give one ring two turns whenever T3 did
  accept.
- When the recipient's own shim fences and is then killed (T3's release
  mid-send) before its next heartbeat, its `unknown` ring is ended by the
  session-gone rule, which falls due 45 s after the last heartbeat and so
  before the fence plus 60 s. It is never re-sent, even if T3 refused the
  send, because a resume that T3 did accept looks the same at that point.
  A lone ring then waits for the recipient's next turn, as a lone failed
  notice's does. If the shim heartbeats after the fence and dies later,
  the attached no-turn rule can fall due first and re-send; that is the
  wrong-signal case above, one more notice turn under the cap.
- The Stop hook runs asynchronously, so it can read `<key>.turn-seq` after
  a queued notice turn has already raised it, both for the turn-end record
  and for its Stop-gate call. The error is upward only: the end is
  recorded with a higher sequence, or the gate blocks turn K as if it
  were the notice turn, which can end a hold one turn early and cost at
  most one empty notice turn, which the cap bounds. A blocked Stop writes
  nothing, so the two errors do not stack.
- A whole turn that ends before its process's shim has started and
  replaced the marker writes an end tagged with the previous process's
  id, which the new attachment does not own. That turn then reads open,
  and the recipient's own shim claims by the 60 s rule; its Stop-gate call
  carries the old tag, with the old generation, so a notice turn that
  short is allowed to end
  unread, and its mail waits as a lone failed notice's does. An end
  written after the shim started is tagged with the new id, so only this
  case remains.
- If a stood-down row's hooks stop working later (a plugin copy that no
  longer parses), its turns read as open: its own shim claims only by the
  60 s rule, and holds end by the session-gone rule or the backstop. The
  next attach after the plugin is repaired restores the normal path.
- `sent` proves T3 accepted the message, not that the model read the mail.
- A process of the owner's principal can post or relay a turn end for its
  own row, ending a hold early. That costs at most one extra turn per
  report, and the cap bounds it; another principal's report, or a post
  for another attachment id, is ignored (§4.5).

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
> attached, except a T3 Codex session, which says `next-turn-only` until
> T3 marks its provider session. Otherwise say `next-turn-only`. `done` stays reachable: urgent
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
   - a subagent row (near-miss);
   - a `resumable: false` row (`not_resumable`).
3. A second row naming a live route gets `duplicate_route`. The same row
   re-attaching after a release keeps its route (near-miss).
4. Admission of a new route increments the generation, and the shim writes
   the local binding under `~/.pseudolife-mcp/t3-routes/<bank id>/`. A re-attach naming the same route
   keeps the generation, and a claim issued before it stays valid
   (near-miss). Two banks' bindings for one agent id do not collide.
5. `memory_agents list` from another principal shows `host_kind` but never
   the ids. The owner sees `host_refused`.
6. A detached T3 row gets `no_path` / `host_unattended` with the
   sender-specific text, and the owner text carries the fixed fallback
   line. An attached T3 Claude row keeps today's listener decision byte for
   byte (near-miss), and so does a Claude CLI row.
### Phase 2a: T3 rings

7. **Agreement.** A shim stands down only after `ring_offer`, a written
   binding and a confirming heartbeat answered with `ring_via: "t3"`. No
   offer comes when the executor declaration is refused (a non-owner
   principal, or another environment), although the route is admitted
   (near-miss), or for a `resumable: false` row. A failed binding write
   sends `stand_down: false` at once, and the row stays `listener`. A
   heartbeat reply without `ring_via` re-arms the listeners.
   - No offer comes before the row's first turn end with a sequence; the
     row shows `no_turn_report`, and the offer rides on the first
     heartbeat after it (near-miss: everything else admitted).
   - A shim whose environment disables the wake hook sends `stand_down:
     false`; a resumed process with a matching binding is answered
     `ring_via` at its first attach and arms no listener, and so does a
     recovery re-attach; one with another generation, or an older shim's
     attach with no `stand_down`, withdraws the mode.
8. **Activation and withdrawal.**
   - Activation moves the row's unserved listener rings to `route = t3`.
   - A `rejected` send, or three faults at the recipient's own shim,
     withdraws `ring_mode` in one transaction. Every `pending`, `held`,
     `claimed` and `not_started` T3 ring moves to `route = listener`, with
     its claim token cleared. The shim's delivery read then returns those
     messages, and `serve_wake` serves them.
   - A claimant paused across the withdrawal is refused at `spawning`.
   - A stale principal store withdraws nothing: an executor authenticated
     by a stored principal gets no claims until it is fresh, while one
     authenticated by an environment token keeps claiming (near-miss), and
     a `not_started` ring that is still retrying withdraws nothing either.
   - After `failed`, the next heartbeat of the same attachment gets no
     `ring_offer` (near-miss: the next attach does).
   - A `spawning` ring whose report comes back `not_started` after the
     row's mode was withdrawn moves to `route = listener` and is served by
     `serve_wake`.
9. **Skew.** Over REST, a refused attach or re-attach is retried without
   every phase 2a field (`stand_down`, `executor`, `binding`, `turn` and
   the turn-end record), then without `host`, at most twice; a refused
   heartbeat drops `binding`, `turn` and the turn-end record the same
   way. Against a phase 1 daemon, the first retry
   records `host`; against an older one, the second retry attaches as
   today. A resumed shim whose row a phase 2a daemon had stood down,
   attaching to a rolled-back daemon, ends attached with listeners armed.
   No retry stands down. A phase 1 shim against a phase 2a daemon gets no
   offer.
10. **Executors and fault charging.**
    - A Claude CLI shim on the same PC whose declaration was accepted
      receives its own send's claim.
    - A non-owner principal's declaration is ignored, including an invited
      friend's stored principal (near-miss).
    - An undeclared shim receives no `host_claims`.
    - An originator whose claim fails its own binding or CLI check is
      suspended until it attaches again. The ring returns to `pending`, and
      the recipient's `ring_mode` is untouched.
    - The recipient's own shim is not suspended by a fault: it is offered
      the ring again after 20 s and 40 s, and its third fault makes the
      ring `failed` and withdraws the mode (near-miss to the line above).
    - An originator's fence is refused, without a fault, when the
      recipient attached after the claim; the ring goes to the
      recipient's own shim.
11. **Binding.**
    - A claim whose route has no matching local binding file under
      `~/.pseudolife-mcp/t3-routes/`, or a stale generation, goes from
      `claimed` to `not_started` with no spawn.
    - A Codex-mode shim and a Claude shim for one OS user resolve the same
      binding path.
12. **Originators.**
    - The originating shim gets a due claim in its response, and a
      staggered one at its first request or heartbeat after `ring_at`.
    - A settle run by an authenticated `agents` request from an accepted
      executor stamps it as the grant's `origin_agent_id`, and its
      response carries the claim.
    - A settle run by prune, by a `leases` listing or by an expiry has no
      originator (near-miss: prune runs inside an authenticated `send`, but
      before its credential is checked).
13. **Claims and the fence.**
    - Two racing claims produce one spawn.
    - A claimant that pauses past `claim_until` and resumes after a
      successor claimed is refused at `spawning`; a fence 21 s after its
      claim is refused (near-miss: at 19 s it is accepted, and its
      `spawning` window still ends at the claim plus 60 s).
    - An originator's fence is refused when the recipient is attached,
      and accepted after a clean `detach` that bumped the generation
      counter (near-miss); the snapshot is stored on an accepted fence.
    - Paired: a recipient that resumes, acknowledges the mail and detaches
      cleanly inside the claim's 20 s makes the fence end the ring
      `satisfied` with nothing launched; the same detach with the mail
      unread still launches (near-miss).
    - A successful fence whose reply reaches the shim 26 s after it sent
      the claiming request is not launched and is reported `not_started`
      (near-miss: at 24 s it launches); a late fence request is refused
      as above.
    - A lapsed cover is applied by the next read: a second originator's
      claim selection, with no sweep in between, finds the held ring
      released and claims it.
    - A `host_report` from another agent, with an old token, from a
      non-owner principal or with a transition the table forbids is refused
      and changes nothing.
    - `host_claims` never reaches a tool result.
14. **Selection.**
    - A stood-down Claude row with a due ring is offered a claim, where
      `serve_wake` would return nothing (near-miss: the same row with
      `ring_mode = listener` is served by `serve_wake` and offered no
      claim).
    - A ring offered more than 25 s ago is re-offered once its claim lapses.
    - A mail claim and a lease-grant claim for one recipient are offered
      together; a second mail ring is held.
    - A done park offers only privileged and reopen-authorised rings, for a
      Claude row as well as a Codex one.
    - Urgent mail to an unparked T3 row is offered (near-miss: the park
      filters do not apply without a park).
    - While the recipient is attached, its originator is not offered the
      ring. Its own shim is not offered it on a heartbeat whose relay
      shows a turn open (`turn` greater than `turn_end`), and is offered it
      on the heartbeat that relays that turn's end, even when the post was
      lost (near-miss).
    - A new attachment counts as open until it has a turn end of its own;
      a recovery re-attach between turns is offered the ring 60 s after
      it opened, or at its first turn end.
    - A first turn that ends before the first heartbeat, its post lost,
      reads closed at that heartbeat's relay (near-miss for the round 6
      defect, where the first relay became the baseline); so does one
      that ends after the shim started but before the attach reply, whose
      record carries the new id without a generation and arrives with
      the attach, including an attach delayed by `attachment_busy`
      behind the dead process's unexpired lease and its retries.
    - Paired: the same end on disk closes the turn when tagged with the
      surviving process's own id, and does not when it was left by a
      replaced process, whether that end was tagged with the old id,
      untagged (written with no marker, as under an older shim or a
      refused route), or never received by the daemon (near-miss pair).
    - A ring due for 60 s is offered to the recipient's own shim during an
      open turn (near-miss: at 59 s it is not), once `now` reaches the
      latest of due plus 60 s, attachment opening plus 60 s and
      `retry_at`: a ring that waited through a release is not offered in
      the resumed attachment's first minute, even when the first relay
      shows the previous process's turn closed (near-miss), and a ring a
      gate blocked at `t` is offered at exactly `t` + 60 s with the turn
      still open, not at `t` + 120 s (near-miss).
    - A ring the Stop gate took is not offered for 60 s, and nor is a
      `pending` ring it blocked for that was already due for 55 s, or a
      ring it released from a cover it took (near-miss: a ring whose
      backoff ran past the gate's 60 s keeps its later `retry_at`).
    - `can_carry` refuses a suspended originator, a stored-owner
      executor while the principal store is stale (near-miss: an
      environment-token owner is accepted), and an undeclared shim; claim
      selection, `settle` and the `recipient_executor` receipt give the
      same answer for each.
15. **The spawn.** The fake CLI receives exactly the fixed notice on stdin
    and the thread id in argv. Message text with shell or batch
    metacharacters never reaches argv or the environment, and no
    `PSEUDOLIFE_*` variable or bearer reaches the child. A cancelled tool
    call does not cancel the spawn.
16. **States.**
    - A lapse in `claimed` returns to `pending`; a lapse in `spawning`
      becomes `unknown`, which is not retried on the timeout alone (test
      18 covers the one retry a no-turn rule allows).
    - An unreachable server keeps retrying with backoff and never counts
      against the cap.
    - A refusal by T3 becomes `rejected` and marks the route stale.
    - `spawning` sets `spawned_at`, its charge and the snapshot; `sent` sets
      `served_at` and `sent_at`; `unknown` keeps both and is reopened
      only by the one re-send in test 18.
    - With the daemon's clock stepped back or forward between claim and
      attach, every "after the send" answer is unchanged, because none
      compares timestamps (near-miss for the opening-time comparison this
      replaces).
17. **Satisfied by acknowledgement only.**
    - An unrelated send, a heartbeat or a re-attach between decision and
      claim does not satisfy the ring (near-miss).
    - A `receive` without `ack`, such as a subagent's, does not satisfy it
      either (near-miss).
    - An acknowledged message, an expired one or a lost grant does.
    - A ring whose message is on the second page of a paginated `receive`
      stays due until that message is acknowledged.
18. **Holds.**
    - Three rings to one recipient produce one spawn; the other two are
      held, and acknowledging their mail satisfies them.
    - The covering send ending `not_started`, `failed` or `rejected`
      releases the held rings at once.
    - Every return of a covering ring from `claimed` to `pending` releases
      its held rings in the same transaction: a lapse, a refused
      originator fence, and a Stop-gate block, each tested (near-miss: a
      fence that commits first keeps them held). After a gate block, the
      released rings are not claimed during the continuation, in both
      interleavings of the block and the fence.
    - A `sent` or `unknown` notice to a recipient detached at the fence
      with no later attachment generation by 80 s after the claim releases
      them, and the originator, still inside its 120 s, claims.
    - A claimant that dies just after its fence: the claim lapses to
      `unknown` at the claim plus 60 s and the no-turn rule fires at the
      claim plus 80 s, not later; one that dies before its fence releases
      them 20 s after the claim. A fence at 19 s still releases at the
      claim plus 80 s (the late-fence case).
    - An `unknown` cover whose no-turn rule fires returns to `pending`
      once and is claimed again; a second `unknown` on it is terminal
      (near-miss: a `sent` cover whose turn ended is never re-sent).
    - A lone `unknown` ring to a detached recipient, holding nothing, is
      re-claimed at the originator's next heartbeat after the claim plus
      80 s, with no other ring or sweep involved; so is an `unknown`
      lease-grant ring while a cap slot is free.
    - Persisted cover end: after the session-gone rule ended an `unknown`
      cover, a new attachment that attaches before any read, and one
      that attaches after a read, both leave it ended and not re-sent
      while the new process's prompt hook has not yet raised `turn`
      (near-miss: a cover with no rule fired yet, the fence's attachment
      still current, is re-sent by the attached no-turn rule).
    - A predecessor that died in turn 40 and a successor with a lost
      counter whose turn 1 ends cleanly: the successor reads idle, and
      its own shim claims between turns (near-miss: before that end it
      reads open).
    - Deadline order: the recipient's own shim claims and is killed by
      T3's release mid-send (`unknown`), and T3 resumes the thread; a
      read after both the session-gone deadline and the fence plus 60 s
      applies session-gone, which came first, and does not re-send
      (near-miss: the same read with the no-turn deadline due first
      re-sends).
    - Paired, for an attached recipient whose `unknown` send T3 never
      accepted: after a recovery re-attach between turns (no turn observed
      running), the held rings are released 60 s after the fence; during
      an observed long turn, they are released 60 s after that turn's end
      (near-miss pair). In both, a queued notice that started its turn,
      raising `turn`, keeps them held until that turn ends (near-miss).
    - The end of a turn after the send, by the rule of §4.5, releases
      them; the end of the turn that was open at the fence (sequence not
      above `fence_turn`) releases nothing, even when it ends after a
      recovery re-attach raised the attachment generation (near-miss), and
      nor does an end owned by an attachment generation before the fence's.
    - A notice whose turn starts before the CLI returns, in the same
      second as the daemon's `sent_at`, is still the turn after the send
      (near-miss for the clock test this replaces), and so is one after an
      `unknown` timeout 30 s later.
    - A turn end that arrives only by heartbeat relay, its post lost,
      releases them at that heartbeat.
    - A resumed session's heartbeat stopping for 45 s releases them while
      the originator can still claim.
    - A lease-grant ring is never held (near-miss).
19. **The Stop gate.** For a stood-down row, parked or not:
    - Stop blocks for unacknowledged mail with a ring in `pending`,
      `claimed`, `not_started`, `failed` or `capped`, or `held` behind a
      pre-fence send, whenever the ring was decided.
    - A block on a `claimed` ring returns it to `pending` with its token
      cleared, releases the rings it held, and sets `retry_at` to at least
      60 s ahead on it, on them and on every other pre-fence ring the
      block is for; the claimant's later fence is refused: one turn, not
      two. A fence that commits first makes the ring `spawning`, and the
      gate then applies the after-the-send rule.
    - The after-the-send rule for a running turn uses the sequence and tag
      the gate call carries: a turn above `fence_turn` under a later
      attachment generation blocks, and the turn open at the fence does
      not (near-miss).
    - Stop blocks for a `sent` ring, and a ring held behind it, in a turn
      after the send; it is allowed in a turn that is not (near-miss).
    - A parked T3 row whose only rung mail is a T3 ring is not blocked by
      `rung_since_park` (near-miss: a listener ring still is).
    - When the park ask also applies, one block carries both asks.
    - StopFailure never blocks.
19a. **Turn sequence and the turn-end post** (hook tests for
    `coordination-prompt.sh` and `stop-wake.sh`, plus the daemon handler
    and the heartbeat relay).
    - Each prompt increments `<key>.turn-seq`; an allowed Stop, a
      continuation's Stop (`stop_hook_active`) and StopFailure each write
      `<key>.turn-end` with the current sequence and the marker's tag, or
      no tag without a marker.
    - The shim writes `<key>.t3` at start with its own attachment id,
      replacing an earlier process's marker, and adds the attachment
      generation after every attach and re-attach reply; a post tagged
      with an older generation of the same attachment id, delayed across
      a recovery re-attach, is applied once, and its relay repeat changes
      nothing.
    - Attach and re-attach carry `turn` and the turn-end record; a record
      tagged with another process's id, or untagged, never satisfies the
      offer's first-report condition (near-miss: one tagged with this
      process's id, carried by the attach or relayed, does).
    - A Stop-gate call whose tag names another attachment id and has no
      generation (its process has not yet attached), whatever its
      sequence, blocks for a `sent` ring (near-miss: the same call tagged with the fence's generation
      on a recipient detached at the fence is allowed).
    - A queued notice turn that raised `<key>.turn-seq` before the
      previous turn's asynchronous Stop hook read it records that end with
      the higher sequence, and its gate call blocks as if it were the
      notice turn; the test asserts both errors are only upward and do not
      stack.
    - `<key>.turn-seq` and `<key>.turn-end` survive the shim's 24-hour
      sweep and its clean-close removal (near-miss: `<key>.turn` is
      removed by both); with both
      deleted, the attach reply's `turn`, copied into the marker as a
      floor the prompt hook honours, raises the sequence above
      `fence_turn`, and the next notice turn is after the send.
    - With both deleted and the notice turn's prompt and Stop both before
      the attach reply (sequence 1 against `fence_turn` 40, a new
      attachment id), the gate blocks for the `sent` ring and that turn's
      end releases the holds (near-miss: the turn open at the claim,
      under the fence's attachment id after a recovery re-attach, is still
      allowed; and a stale end tagged with an id that never attached,
      carried by the new attach, counts for nothing).
    - Through the real `stop-wake.sh`, after a clean close removed
      `<key>.agent` and with the attach reply withheld: the new shim has
      written `<key>.agent` and the marker before its attach request, so
      a notice turn's Stop reaches the gate and blocks for its mail
      (near-miss: the same Stop with `<key>.agent` absent, today's order,
      is never gated).
    - A Stop the gate blocks writes and posts nothing (near-miss: the same
      Stop allowed does both).
    - The post is sent only when the marker says the route is admitted,
      carries its attachment id, and is ignored for any other attachment; a disabled
      wake hook writes and posts nothing.
    - A report for an agent row the bearer's principal does not own
      changes nothing.
    - The heartbeat relays both values, and a relayed end clears an open
      turn whose post was lost.
    - `hooks.json` is byte-identical, so the Codex hook pins hold, and
      `lifecycle.ps1` is unchanged.
20. **Caps.** The host-send cap counts maintainer, conductor and
    lease-grant reasons, ignores `not_started`, and is shared by two rows
    naming one thread. With one slot left, one settle grants one lease to
    a T3 waiter, attached or released, and leaves the second waiter's
    ticket queued, and a grant made while a mail claim is in flight still
    has its reserved slot.
    - A re-send records a second charge and keeps the first (near-miss:
      with ten other sends in the hour, the `unknown` send and its re-send
      count as eleven and twelve, and a thirteenth is capped); a re-send
      that ends `not_started` removes only its own charge.
    - A grant whose first spawn, ending `unknown`, used the last slot is
      re-sent only when an unreserved slot exists, and is otherwise
      `capped`.
    - Interleaving at the last slot: with eleven charges, a mail re-send
      is claimed; before its fence, a settle reserves slot twelve for a
      grant. The mail fence ends that ring `capped` with nothing launched
      and no fault, and the grant's own fence consumes its reservation
      and launches (near-miss: with no grant in between, the mail fence
      takes slot twelve).
21. **Reachability.**
    - `settle` grants to a T3 waiter that heartbeated within 45 s and
      whose own shim passes `can_carry`, reserving a cap slot (near-miss:
      the same waiter authenticated by a stored owner while the store is
      stale keeps its ticket). It grants to a parked released one only
      when the settle's authenticated caller passes `can_carry` as
      originator (near-miss: a suspended one does not), the drain is
      ready, and an unreserved cap slot is reserved in the same
      transaction.
    - It skips a waiter whose attachment lease is still live but whose
      heartbeat stopped 50 s ago (near-miss: the old recency test, and the
      lease alone, would grant), and keeps its ticket.
    - A released T3 row without a park is still passed over.
    - The roster, the departure sweep and `Store::prune` all keep a parked
      released T3 row and its lease ticket beyond an hour (near-miss: an
      unparked `resumable: false` row is still pruned with its ticket).
22. **Decisions unchanged.** Urgent mail to an unparked, recently active T3
    Claude row is `hinted`, as for a Claude CLI row; `attention` is still
    Codex-only.
23. **Receipts.**
    - Each row of §4.8's table.
    - A receipt promises a later action only as conditionally as the
      state allows: a replay of the first `unknown` says the board may
      re-send if it sees no turn, and a replay after the re-send also
      ended `unknown`, or after the session-gone rule ended it first (the
      killed own-shim case, §4.10), says no further automatic attempt
      follows (near-miss: the first text is never served once no
      automatic attempt is left).
    - A ring found satisfied at the fence, after its sender got
      `host_starting` at 2 s, returns `not_needed` / `host_satisfied` in
      the fence's response and on replay; so does a held ring satisfied by
      acknowledgement.
    - The final receipt replaces the provisional one in both copies of the
      tool result, and a replay returns the final one.
    - The stored `wake.decision` stays `rung` with `queued` unset.
    - `unattended_at` is set without changing `host_state`.
24. Plain mail to an unparked T3 row creates no host ring (the 2 October
    ruling).

### Live probes, Windows, before phase 2a merges

25. The executor, against the installed `t3.cmd`, with a delegate-task
    thread id containing `%3A`: the right thread receives exactly the
    notice.
26. Appendix A repeated after deploy: a released T3 Claude thread is
    resumed by a ring nobody ran by hand, with `route: t3` and
    `host_state: sent`; a CLI session's ring is unchanged.
27. In a T3 Claude thread: the prompt hook runs for a turn a T3 send
    started and raises the sequence; whether the Stop-hook continuation
    runs the prompt hook too (the bank recorded on 24 September 2026 that
    it does, unverified in code); and a turn made to fail writes its end
    through StopFailure.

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
    `coordination_agents` `executor_env`, `ring_mode`, the current
    attachment's opening time and the acceptance time of its latest owned
    end (both for durations only), the row's latest `turn` and owned turn
    end with its attachment generation, and the generation of the latest
    attach; the existing `generation` column already numbers attachments,
    and `detach` bumps it too. On the wake, the fence's snapshot and the per-spawn cap charges. The settle's caller
    goes in the existing `lease_grant` event payload and needs no column.
  - The two-step attach agreement, stand-down, activation and withdrawal.
  - Executors, fault charging, the wire contract and the fence.
  - The states, holds, the claim selector, the Stop-gate predicate and the
    cap.
  - Turn tracking: the `<key>.turn-seq` and `<key>.turn-end` writes in
    `coordination-prompt.sh` and `stop-wake.sh`, the heartbeat relay, the
    `POST /api/hook/turn-end` handler and post, the shim's `<key>.t3`
    marker and the early `<key>.agent` (both written before the first
    attach request, with the attachment id now generated once there,
    the marker updated after each attach, swept
    with the shim's other digest files), the attach's turn values,
    and `rung_since_park` narrowed to listener rings. These are `plugin/`
    and shim changes, so the deploy needs the client step (CLAUDE.md,
    shipping checklist item 6); `hooks.json` and `lifecycle.ps1` are
    unchanged, because no Codex row can be stood down in phase 2a.
  - `settle`, the departure sweep, `Store::prune` and the roster.
  - The launch contract and the `pending` decision.
  - Tests 7 to 24 with 19a, then probes 25 to 27, and a changelog
    fragment.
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
   thread id through Rust's batch escaping intact (probe 25)? If not, the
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
   - Does T3 Claude run the plugin's prompt hook and StopFailure hook?
     The Stop hook and the prompt hook run [probe]. Probe 27 checks a
     T3-sent turn, the continuation and StopFailure. A row whose hooks do
     not produce a sequence is never offered (§4.1); without StopFailure,
     an errored turn stays open until the 60 s due bound lets its own
     shim claim, or its heartbeat stops.
3. **Before phase 2a:** what are `t3 thread send --json`'s output and exit
   codes for a sent message, a queued one, a missing thread, an archived
   thread, a stopped server and a moved wrapper? The answers map them to
   §4.5's states.
4. **Answered:** the providers' agent state directories differ
   (`docs/guide/configuration.md`), so the binding lives at one fixed
   per-user path instead (§4.2).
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

## 10. Council items and where they went

After round 3 (scores 8 to 8.5), the maintainer asked for the open items to
be settled in the design and for up to three more rounds. Round 4 (head
3301b3f45) scored 8 to 8.5 and found edge cases in that new machinery. Both
lists below point at the current text.

### 10.1 Round 3 items

| # | Item (who raised it) | Where it is now |
| --- | --- | --- |
| 1 | Coalescing must defer, not satisfy (all three) | Holds that end on the covered turn's end, 60 s with no turn, or a lost session, with a 30-minute backstop, and at once on a failed cover (§4.5). Satisfaction by acknowledgement only (§4.5). Receipt rows `held` and `staggered` (§4.8). Tests 17 and 18 |
| 2 | Stand-down needs a working executor (Fable 5.2, Astra 6.2) | Two-step offer and confirm, `ring_mode` per attachment (per row since §10.3), withdrawal on the recipient's own faults (§4.1). Tests 7 and 8 |
| 3 | Host claims need their own selection (Fable 5.2) | `claim_host_wakes` (§4.5). Test 14 |
| 4 | The originator of a lease grant (all three) | The authenticated caller is stamped in the `lease_grant` event (§4.3). The T3 settle test replaces the recency test (§4.6). Tests 12 and 21 |
| 5 | Receipts owned by the daemon (Fable 5.2, Neon) | `host_report` returns the final receipt, stored as `wake.receipt` (§4.4, §4.5, §4.8). Test 23 |
| 6 | The manual fallback must own its wake; `rejected` needs another action (Astra 6.2) | No claims during the fallback's first turn, and the Stop gate makes it read (§4.5, §4.8). `host_route_stale` (§4.8). Tests 14, 19 and 23 |
| 7 | State and cap details (Neon) | §4.4 and §4.5. Tests 13, 16, 19 and 20 |
| 8 | Generation, binding directory, subagent test, skew, `attention`, policy clauses, nested Claude probe | §4.1, §4.2, §4.6, §6.1, §6.2, §9. Tests 2, 4, 9 and 22 |
| 9 | Alternatives: interval task, per-park watcher, relay | Probed and rejected; rejected; rejected (§5 items 5, 12 and 13) |

### 10.2 Round 4 items

Superseded in part by §10.4: the 25 s attached rule became 45 s, and turn
ends are now tracked by sequence (§4.5).

Items marked "verified" were checked in the named files before they were
accepted; the others were accepted on the reviewers' reading and on the
design argument.

| Item (who raised it) | Verdict | Where it is now |
| --- | --- | --- |
| Holds release after every executor has gone, because T3 ends both sessions 120 s after their turns (Fable, Astra) | Accepted | Holds end on turn end, 60 s with no attach, or 25 s without a heartbeat, inside the 120 s windows (§4.5, §4.9 cases 4 and 5). Test 18 |
| The attach hold rested on the prompt hook, which prints only a changed local digest that release deletes; a recovery re-attach has no turn (all three) | Accepted (verified in `coordination-prompt.sh`) | Attach no longer holds. Instead, nobody claims during a resume's first turn, and the Stop gate makes that turn read (§4.5). Test 14 |
| A subagent's `receive` without `ack` satisfied its parent's rings; `receive` is paginated; an `origin` field would break the tool schema (Fable, Neon, Astra) | Accepted | Satisfaction by acknowledgement only; `last_receive_at` and the `origin` tag removed (§4.5). Test 17 |
| Withdrawal was sticky and could be triggered by another executor's fault or a stale principal store; only unclaimed rings moved; activation came before the binding was confirmed (all three) | Accepted | Two-step activation; fault charging; withdrawal only on the recipient's own faults or `rejected`; every non-terminal ring moves, both ways; the fence rechecks the mode (§4.1, §4.3, §4.4). Tests 7, 8 and 10 |
| Withdrawn rings would be invisible to the listener, whose delivery read needs a stored decision of `rung` or `hinted` (found while verifying) | Accepted | The stored `wake.decision` stays `rung`; the receipt goes in `wake.receipt` (§4.5). Test 23 |
| The Stop-gate rule did not match `park_gate`'s query, and "spawning or later" took in states no turn carries (Fable, Astra, Neon) | Accepted | An explicit per-state predicate (§4.5). Test 19 |
| The originator was taken before authentication; `leases` is instance-less (all three) | Accepted (verified in `dispatch.rs`) | Stamped only from authenticated requests; prune, `leases` and expiry settles are callerless (§4.3). Test 12 |
| The settle T3 branch lacked a readiness gate and cap room; a grant ring could be held past its window (Neon, Astra, Fable) | Accepted | Readiness and cap room required; grant rings never held (§4.5, §4.6). Tests 18 and 21 |
| `Store::prune` deletes inactive rows and their tickets; `resumable: false` rows cannot be resumed into the same row (Astra, Neon) | Accepted (verified in `mail.rs`, `board.rs`) | Prune exempts parked T3 rows; `not_resumable` refusal (§4.2, §4.6). Tests 2 and 21 |
| "Attached" lasted 60 s after a kill (Fable) | Accepted | For T3 rows, attached means a heartbeat within 25 s (§4.3). Test 21 |
| REST refusals carry no `accepted` list (Neon) | Accepted (verified in `error.rs`) | Tiered stripping (§4.1). Test 9 |
| The binding directory differs per provider (Neon) | Accepted | One fixed per-user path (§4.2, §9 question 4). Test 11 |
| A staggered send had no receipt row; the audit label overwrote `host_state` (Astra, Neon) | Accepted | `staggered` row; `unattended_at` column (§4.5, §4.8). Test 23 |
| Park filters applied to unparked urgent rings (Neon) | Accepted | Filters only with a live park (§4.5). Test 14 |
| The `attention` exclusion turned `hinted` into rings for T3 Claude rows, a change of decision (Fable) | Accepted as scope creep | Removed; decisions unchanged in phase 2a (§4.6). Test 22 |
| §6.2's phase 3 text lacked the T3 Codex clause (Fable) | Accepted | Added (§6.2) |

### 10.3 Found while preparing round 5

Superseded in part by §10.4: `turn_open`, `fresh`, `since`, the 25 s rule
and `lifecycle.ps1` below were replaced in round 5's revision.

| Item | Verdict | Where it is now |
| --- | --- | --- |
| Round 4's answer ended holds at "the Stop gate runs", but the gate is never asked on a continuation's Stop, StopFailure makes no daemon call, a Stop the gate blocks does not end the turn, and a disabled or absent hook sends nothing | Accepted (verified in `stop-wake.sh`, `lifecycle.ps1`, `hooks.json`) | An explicit turn-end report on every allowed Stop and on StopFailure, none on a blocked Stop (§4.5). Tests 18 and 19a, probe 27 |
| Stand-down assumed the reporter exists; Antigravity has no hooks | Accepted | Offered only after the row's first turn-end report; the shim declines when its hook is disabled (§4.1). Test 7 |
| "A turn has ended since the attachment began" stalled after a recovery re-attach, which opens no turn | Accepted (verified in `adapter.rs`) | `turn_open`, set only by a process's first attach (§4.5). Test 14 |
| A model that ignores the gate ends its turn anyway, because the gate blocks once per turn | Accepted as a bounded gap | That ring is terminal; only held rings can start one more turn, under the cap (§4.5) |
| The 60 s no-attach rule fired for a recipient already attached at `sent_at`, letting its own shim claim during the notice's turn | Accepted | The rule applies only to a recipient not attached at `sent_at`; the covering send holds the rest until the notice's turn reports its end (§4.5, §4.9 case 3). Test 18 |
| `ring_mode` was described both per attachment and per row; an older shim resuming a stood-down row would not withdraw | Accepted | Per row; any attach that does not confirm withdraws, including one with no `stand_down` (§4.1 step 3, skew table). Test 7 |
| A forged turn-end report was not in the threat model | Accepted | §4.10 accepted gaps; reports are refused for rows of another principal (§4.5). Test 19a |

### 10.4 Round 5 blocking items

Each member gave a closed list of what blocks a 9. Every item is below,
with where it went. "Verified" means checked in the named file.

| Item (who) | Verdict | Where it is now |
| --- | --- | --- |
| The notice's turn was found by comparing a hook's whole-second client stamp with the daemon's `sent_at`, taken after the CLI returned (Fable 1, Neon 1, Astra 2) | Accepted | Turns are identified by order, not clock: a per-session turn sequence, attachment opening times and `spawned_at`, all compared only within one source (§4.5). Tests 18 and 19 |
| Turn state rode on one unacknowledged post; a lost one froze `turn_open`; reports were not fenced by attachment (Fable 2, Astra 3) | Accepted | The heartbeat relays `turn` and `turn_end` from local files; the post is a fast path carrying the attachment id; `fresh` is gone (§4.5). Tests 14 and 19a |
| A turn can end with no hook, leaving the own shim barred indefinitely (Fable 3, Neon 5) | Accepted | The own shim claims a ring due for 60 s even while a turn is open (§4.5). Test 14 |
| The Stop gate and a claimant's fence could both act on one ring; a held sibling blocked while its cover was queued (Astra 1) | Accepted | The block takes `claimed` rings back to `pending` with `retry_at` 60 s ahead in the fence's lock; held rings follow their cover's rule (§4.5). Test 19 |
| `park_gate`'s `rung_since_park` counts every `rung` wake, so it would block a turn the T3 rule allows (Neon 3) | Accepted (verified in `store.rs`) | Narrowed to listener rings (§4.5). Test 19 |
| Ambiguous sends ran two 60 s deadlines back to back; §4.8 promised a resend that `unknown` never makes (Astra 4) | Accepted | Both clocks run from the claim and `spawned_at`; the receipt text no longer promises a resend (§4.5, §4.8, §4.9 case 5); round 7 added one board re-send on a no-turn signal (§10.6). Test 18 |
| Cap room was checked, not reserved, for a grant (Astra 5) | Accepted | The settle reserves the slot in the grant's transaction (§4.5, §4.6). Tests 20 and 21 |
| Rollback stripping missed the new fields; a `not_started` after withdrawal stranded its ring (Astra 6, Neon 4) | Accepted | One stripping rule for every phase 2a field on attach and heartbeat; any return to `pending` on a withdrawn row moves the ring to the listener (§4.1, §4.5). Tests 8 and 9 |
| One-fault suspension stopped the recipient's own retries; a `failed` withdrawal was re-offered at once (Astra 7, Neon 2) | Accepted | Only originators are suspended; the recipient retries at 20 s and 40 s; no offer on that attachment after `failed` (§4.1, §4.3). Tests 8 and 10 |
| §4.9 case 6 and §4.10 said the own shim claims only between turns, against §4.5 (Neon 5, Fable) | Accepted | True again for every turn, with the 60 s exception stated in both (§4.9, §4.10) |
| Found in self-review: the 60 s exception would fire on a resume's first heartbeat for a ring that waited through a release, and stale stamp files could show a resumed turn closed | Accepted | The 60 s counts from the latest of due, attachment opening and a gate block; a new attachment is open until it reports a turn end of its own (§4.5). Test 14 |

Non-blocking items: attached is now 45 s, with the 75 s margin (Fable 5);
one combined block message (Fable 6); grant rings are claimed alongside
(Fable 7); `lifecycle.ps1` is out of phase 2a (Fable 8). A lone failed
notice turn stays an accepted gap (Fable 4, §4.10), because reopening it
would retry a send T3 accepted. The `<key>.t3` marker is kept, touched and
swept with the shim's other files (Neon 6).

Corrections:
- §10.3 said `lifecycle.ps1` would post the report, including on
  StopFailure. It is Codex's Windows override and exits on StopFailure
  (verified, `lifecycle.ps1`); Claude Code runs `stop-wake.sh` on every
  platform.
- `owner_principals` on a stale store drops only stored owners (Astra,
  verified in `console.rs`); §4.1 and test 8 now say so.
- T3's release does not guarantee a detach either way (Neon; §3.5, §4.3).
- The gate no longer "uses the message's `created_at`" (Neon).

### 10.5 Round 6 items

Scores on commit e46d6898d: Fable 5.2 9 (assuming item 1), Astra 6.2 8,
Neon 8.5. The maintainer asked for three more rounds, with each item fixed
by the class it belongs to, not only the instance raised. Each row names
the class and the forms checked against the fix.

Superseded in part by §10.6: row 1's baseline rule and untagged ends were
replaced by attachment-id tags from shim start, row 4's claim-time
generation check by a detached check, and the lone-`unknown` gap by one
re-send.

| Item (who) | Class and forms considered | Where it is now |
| --- | --- | --- |
| 1. A first turn ending before the first heartbeat reads open, because the first relay became the baseline (Fable, Neon, Astra); turn-end reports were not tagged by attachment (Astra) | **Which attachment a turn end belongs to.** Forms: a first turn ending before the first heartbeat, with its post lost; one ending before the attach reply; the previous process's last end never received and relayed by the new process; a post delayed across a recovery re-attach; duplicate post and relay; a baseline taken as a report | Attach and re-attach carry the baseline; turn-end records, posts and relays carry the attachment id and attachment generation; ownership by tag, or by the baseline when untagged; all reports idempotent; a baseline never satisfies the offer (§4.1, §4.5). Tests 9, 14, 19a. One residue is an accepted gap (§4.10): a whole turn ending before the new shim starts |
| 2. A `claimed` ring returning to `pending` before its fence left its held rings held; the gate deferred only `claimed` rings (Neon, Astra) | **Holds and deferrals that outlive their cause.** Forms: a lapse, a refused originator fence, a gate block, `not_started`, satisfaction and capping of the cover; `pending`, `not_started` and just-released rings during a continuation; an existing backoff later than the gate's | Holds re-checked against the cover on every transition of the covering ring, in that transaction; the gate's `retry_at` is the later of the old value and now + 60 s for every pre-fence ring it blocks for (§4.5). Tests 14, 18, 19 |
| 3. A late fence stretched the cover to about 120 s after the claim (Astra) | **Windows that restart instead of running from the claim.** Forms: claim to fence, fence to report, the CLI's 30 s timeout, the detached no-turn rule, the attached no-turn rule | Fence within 20 s of the claim; `spawning` ends at the claim plus 60 s; the detached no-turn rule fires at the claim plus 80 s (§4.4, §4.5). Tests 13, 18 |
| 4. A resumed attachment was recognised by comparing wall-clock times (Astra) | **Ordering by timestamps.** Forms: attachment against spawn; the originator's fence against a re-attach; "detached at `spawned_at`"; the offer's "since admission"; the turn open at the claim ending after a recovery re-attach | The fence snapshots the attachment generation, whether the recipient was attached, and `fence_turn`; "after the send" needs both a higher sequence and a qualifying generation; timestamps measure durations only (§4.1, §4.4, §4.5). Tests 13, 16, 18 |
| 5. `settle` and receipts used weaker eligibility than claims; an attached waiter's grant reserved no slot (Astra) | **One answer to "who can carry this ring".** Forms: claim selection, both `settle` paths, the `recipient_executor` and `host_unattended` receipts, the stale-store split between stored owners and environment-token owners, suspension | One predicate, `can_carry`, used by all three; every T3 grant reserves a slot (§4.5, §4.6, §4.8). Tests 14, 20, 21 |
| 6. The asynchronous Stop hook can read a sequence a queued notice already raised (Fable) | Accepted gap: upward only, at most one empty turn | §4.10; test 19a |
| Pre-existing (Fable): an attached recipient's `unknown` send that T3 refused kept its other rings held until session-gone | **Covers with no end while the recipient stays attached.** | The attached no-turn rule (§4.5). Fable's other suggestion, blocking on `unknown` in every turn, is not taken: it gives one ring two turns whenever T3 did accept, and a lone such ring's mail waiting for the next turn is an accepted gap like a lone failed notice (§4.10). Test 18 |

Fable's note that the 60 s own-shim bound should be revisited with
`board-audit` stands; it is a tuning constant, not a design change.

### 10.6 Round 7 items

Scores on commit e5ecc07df: Fable 5.2 9, Astra 6.2 8.5, Neon 8.5. Each
member also named what separates its score from 9.5; those items are
below too, with the ones not taken and why.

| Item (who) | Class and forms considered | Where it is now |
| --- | --- | --- |
| An untagged end from a dead process, or one left by any turn with no marker (an older shim, a refused route, an outage), is credited to a new attachment by the lower-of baseline; it can satisfy the offer and close a turn (Astra 1, Neon 1) | **Which attachment a turn end belongs to**, again. Forms: a dead process's untagged pre-reply end; stale untagged files from markerless turns; a replacement against a survivor | The shim writes its own attachment id into the marker at start, before attaching, so every end it records names it; an end belongs only to the attachment its tag names, and the baseline rule is gone (§4.5). Tests 14 (paired), 19a |
| A Stop-gate call before the attach reply carries no usable generation, so a `sent` notice turn is allowed to end unread (Neon 2) | **Running turns judged with an incomplete tag.** Forms: a pending attach, `attachment_busy` behind an unexpired lease | A tag whose attachment id has not attached counts as a later generation; a wrong block costs a mail read (§4.5). Test 19a |
| The attached no-turn rule waited for the end of a turn merely presumed open after a recovery re-attach (Astra 3, Neon 3) | **Presumed state used as observed state.** Forms: recovery between turns, a new attachment before its prompt hook | The fence records whether a turn was observed running (`turn` above the latest end); the rule counts from the fence otherwise, and from that turn's accepted end when there was one, whose time is now stored (§4.5, §8). Test 18 (paired) |
| The gate's 60 s was counted twice in the own-shim claim rule (Astra 4) | **Deadlines composed from other deadlines.** | One comparison: `now` ≥ the latest of due + 60 s, opening + 60 s and `retry_at` (§4.5). Test 14, at the deadline |
| A successful fence whose reply arrives late could launch after the daemon moved on (Astra 2) | **Daemon deadlines the shim cannot see.** Forms: a late fence request, a late fence reply | The shim's own monotonic launch deadline, 25 s from sending the request that carried the claim, checked just before spawn; a dropped launch is `not_started`, not a fault (§4.4). Test 13 |
| `detach` also bumps the generation, so a clean detach refused an originator's fence (Neon 4); §4.4 compared a claim-time generation no column stored (Fable) | **Counters with a second writer.** | The originator's fence checks only that the recipient is detached; §4.5 uses only generations an attach returned (§4.4, §4.5). Test 13 |
| A lone `unknown` that T3 never accepted woke nobody (Fable, for 9.5) | **Receipts whose ring can end with nothing done.** | When a no-turn rule fires on an `unknown` cover, the cover returns to `pending` once; a wrong signal costs one notice turn, bounded by the cap; a second `unknown` is terminal (§4.5, §4.8, §4.10). Test 18. This bends "never retry `unknown`" only where the design already trusts the same evidence to release held rings; the maintainer may rule it out, and §4.10 then says so |
| Order rests on `<key>.turn-seq` never going back, and a future sweep could reset it (Fable, for 9.5) | **Counters that order events must be monotonic for life.** | The files are outside the 24-hour sweep and must stay so; a lost counter is raised by a floor from the attach reply, kept in the marker and honoured by the prompt hook, which stays the only writer (§4.5). Test 19a |
| A lapsed cover could keep a ring held until some sweep ran (Neon, for 9.5) | **Lazy expiry** | Lapses and no-turn deadlines are applied by every read of ring state, in its transaction (§4.5). Test 13 |
| Small edits (Fable) | | The gate call named in the sequence-race gap; a capped T3 waiter passed over even while attached (§4.6, §4.10); an `attachment_busy` resume in test 14 |
| Allow a new attach on a T3 row once the old attachment has had no heartbeat for 45 s, closing the ~15 s `attachment_busy` window after a hard kill (Neon, for 9.5) | Not taken | It changes the attach guard every row relies on, and a stalled but live process would then lose its row to a second one. The window costs only a delayed attach, and turn ends written in it are tagged with the new id (§4.5) |

### 10.7 Round 8 items

Scores on commit ef9c2aed5: Fable 5.2 9.5, Astra 6.2 8.5, Neon 9.5. Neon
found no new defect. Fable found none that makes the design wrong and
asked for four edits to the re-send before build. Astra's four items are
its whole list for 9.5.

| Item (who) | Class and forms considered | Where it is now |
| --- | --- | --- |
| A re-send reused the ring's one `spawned_at`, so the first spawn's cap charge could be overwritten, and a grant's single reservation covered two spawns (Astra 1) | **Accounting keyed by ring instead of by spawn.** Forms: a re-send overwriting the first charge; a grant's reservation spent twice; `not_started` after a re-send reversing the wrong charge | The cap counts spawns: each fence records its own charge in `spawn_charges`; `not_started` removes only its own; every claim, a re-send's included, needs an unreserved slot, and a grant's reservation covers its first spawn only (§4.5 caps, §8). Test 20 |
| With the counter files lost, the notice turn's prompt and Stop can both run before the attach reply's floor, so sequence 1 reads as not after the send and the turn ends unread (Astra 2; Fable's scope flag) | **Order judged before a lost counter is repaired.** Forms: prompt and Stop before the floor; the turn's end releasing holds; reports below the daemon's counters | The fence also records its attachment id; a turn of another attachment id with a sequence not above `fence_turn`, which only a lost counter produces, counts as after the send, and the daemon's counters only rise (§4.5). Test 19a, with the recovery re-attach near-miss |
| A detached recipient could resume, acknowledge and detach inside the claim's 20 s, and the fence still launched an empty turn (Astra 3) | **Satisfaction checked at some steps toward a spawn but not all.** Forms: claim, hold end, fence, re-send | Satisfaction is checked at every step that can still lead to a spawn, the fence included; a satisfied ring at the fence ends `satisfied` and nothing launches (§4.4, §4.5). Test 13, paired with the unread case |
| `host_unconfirmed` promised a re-send that may be exhausted, capped or without an executor, and its 80 s was the detached figure only (Astra 4, Fable 3, Neon) | **Receipts that promise a later action unconditionally.** Forms: the first `unknown`; a replay after the second; a cap or no executor at the deadline; an attached recipient's timing | The first text says the notice is sent once more when the cap has room and a session on the recipient's machine can carry it, with both timings; a new row says no further attempt follows after the re-send (§4.8, §4.9 case 5). Test 23 |
| The no-turn rules were stated only as ways a hold ends, and `unknown` was not a claim candidate, so a lone `unknown` holding nothing was never revisited (Fable 1, Neon) | **Deadlines reached only through another ring.** Forms: a lone mail ring; a lease-grant ring, never held | The no-turn rules run for every `unknown` ring not yet re-sent, held rings or not, grant rings included; claim selection applies due deadlines for every recipient the caller could carry before picking (§4.5). Test 18 |
| A read after two passed deadlines could apply the no-turn rule after session-gone had already ended the cover, re-sending a notice T3 accepted (Fable 2) | **Lazy evaluation that loses the order of events.** | Passed deadlines are applied in the order they fell due, and a ring ended first by a turn end, session-gone or the backstop is never re-sent (§4.5). Test 18 |
| The close-time removal in `adapter.rs` also deletes hook files (Fable) | **Counters that order events must be monotonic for life**, again | Both deleters are named; each matches `<key>.turn` exactly and the sequence files must join neither (§4.5). Test 19a |
| The shim generates its attachment id inside `enter_steps`; the fence_running clock could start from an earlier turn's end (Neon, implementation notes) | Precision | Phase 2a generates the id once at shim start, reused by every attach attempt; the clock starts from an owned end at or above `fence_turn` (§4.5, §8) |
| Found while folding in: the lost-counter rule as first written covered any other attachment id, and deadline order leaves a killed own-shim send never re-sent | Precision; **accepted gaps named** | The rule covers only a later attachment than the fence's and ends it owns (test 19a near-miss: a stale record of an id that never attached); the killed own-shim case is an accepted gap (§4.10) |
| The counter floor is more than the sentence and test asked for (Fable, scope flag) | Kept | It is three lines in existing writers, and with the lost-counter rule above the repaired counter and the turn before the repair are both judged correctly |

### 10.8 Round 9 items

Scores on commit 21201ed7e, the last round: Fable 5.2 9.5, Astra 6.2 8.5,
Neon 9. The target of 9 from every member was not reached: Astra holds at
8.5. Every item below was checked against the code and folded in after
the round, by class; no member has reviewed these edits.

| Item (who) | Class and forms considered | Where it is now |
| --- | --- | --- |
| The Stop hook asks the gate only when `<key>.agent` exists; a clean close removes it and the shim rewrites it only after its attach reply, so a notice turn whose prompt and Stop precede that reply is never gated (Astra 1, Fable 1) | **Hook inputs that arrive only with the attach reply.** Forms: the agent address, the attachment id, the generation, the admitted flag | The shim writes `<key>.agent` and the marker before its attach request; only the generation and the admitted flag wait for the reply, and the rules already handle their absence (§4.5). Test 19a through the real hook |
| The cap was tested at the claim and charged at the fence, so a grant reserved in between could make thirteen spawns, while a literal "every claim needs an unreserved slot" capped a grant's own first spawn (Astra 2, Fable 2, Neon 2) | **Check-then-act on a shared limit.** Forms: a grant reserved between a claim and its fence; two rows naming one thread; a grant's own reservation | The fence consumes the ring's own reservation or an unreserved slot in its transaction, or ends the ring `capped` with nothing launched and no fault; claim selection runs the same test as a pre-check (§4.4, §4.5 caps). Test 20, the interleaving |
| A replay could promise a re-send the board had ruled out, and a ring satisfied at the fence had no receipt (Astra 3 and 4, Fable) | **Terminal states without a receipt row.** | The exhausted `host_unconfirmed` row covers every `unknown` with no automatic attempt left; a `not_needed` / `host_satisfied` row covers every ring satisfied before a launch; every state a ring can end in has a row (§4.8). Tests 13, 23 |
| A cover ended by session-gone was not stored, and an attach could erase that evidence, so a later read re-fired the attached no-turn rule and re-sent a notice T3 had accepted (Neon 1) | **Deadline outcomes recomputed from mutable liveness.** Forms: an attach before any read; an attach after a read; the backstop and a late hook | The first rule to end a cover is stored (`cover_ended`); liveness writes apply reports, then due deadlines, then the liveness change, in one transaction; the attached no-turn rule is judged only while the fence's attachment is current (§4.5). Test 18 |
| A predecessor that died mid-turn kept a lost-counter successor open forever, because open was judged from the row's counters (Neon 3) | **Turn state judged across attachments.** | Open and observed running are judged from the current attachment's own reports (§4.5). Test 18 |
| Found while folding in: the early `<key>.agent` write needed a defined point and its other readers named; the reduced rule had to say how a tag with the fence's id and no generation is judged, and what "observed running" means before an attachment's first end | Precision | The write is in `enter_steps` after registration and the binding check, for T3 shims only; the daemon's recorded generation judges such a tag; running needs a reported `turn` and no owned end yet or one below it (§4.5, §8). Test 19a |
| A heartbeat carrying the notice turn's start could be beaten by the deadline it answers (Fable) | **Reports and deadlines in one transaction.** | A request's own reports are applied before deadlines (§4.5) |
| §4.10 said session-gone always precedes the fence plus 60 s (Fable) | Precision | Only when the shim dies before its next heartbeat; otherwise the wrong-signal gap applies (§4.10) |
| State the lost-counter rule in a reduced form (Fable) | Simplification | A later attachment's turn is after the send whatever its sequence; sequence decides only within the fence's own attachment. Equivalent to the round 8 rules, in one statement (§4.5) |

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
- **The prompt hook under T3 Claude, for probe 27 (read-only):** this
  work's own thread has a `<key>.turn` stamp of 03:28:34 (16:28:34), 4 s
  after its shim wrote `<key>.agent`, so the plugin's prompt hook, which
  will also raise the turn sequence (§4.5), runs in a T3 Claude session.
  Whether a turn started by `t3 thread send` runs it, whether the Stop-hook
  continuation does, and whether StopFailure runs, are still owed by
  probe 27.
