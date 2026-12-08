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
scored 8 to 8.5. This revision answers its findings in §4; §10 records
where each item from rounds 3 and 4 went, and what a check of the hooks
found before round 5.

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
   daemon answers `ring_offer: {generation}` on an attach or heartbeat
   reply only when all of these hold for the row's stored values from that
   process's latest attach: the route is admitted, the executor declaration is
   accepted (owner principal, and the same environment as the route), the
   row is neither a subagent nor `resumable: false` (§4.2), and the daemon
   has received a turn-end report (§4.5) for this row since its route was
   admitted at the current generation. Nothing changes yet: `ring_mode`
   stays `listener`.
   - **Why the report is a condition.** The design rests on turn ends
     reaching the daemon, so their reporter must be shown present, not
     assumed. A host without hooks (Antigravity) never reports, and nor
     does a session whose wake hook is disabled, because `hooks.json` then
     skips `stop-wake.sh` entirely. Neither is ever offered, and both keep
     today's listeners.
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
    - a principal store that is not fresh, which only pauses claims until
      it is;
    - an unreachable T3 server, which retries.

  A released row whose mode was withdrawn reads as a listener row again,
  so only the recipient's own failure can bring back today's
  `listener_expired`.
- **Older daemons.** A daemon that does not know a parameter refuses with
  `unexpected_parameter`. Over REST the refusal carries only its code and
  detail text (`error.rs`, `rest_body`), so the shim strips in fixed tiers:
  first `stand_down` and `executor`, then `host`. That is at most two
  retries per process. No retry stands down.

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
back to `pending` for another executor. That executor gets no further
claims until it attaches again. Only faults at the recipient's own shim
count toward the ring's `failed` (§4.5).

A non-owner sender's shim never executes. A ring it caused can still be
carried by the recipient's own shim.

**Attached** means, for a T3 row, a heartbeat within the last 25 s. T3's
release sends no detach (§3.5), and the attachment lease lasts 60 s
(`store.rs`), so the lease alone would count a killed session as attached
for up to a minute. The heartbeat runs every 20 s.

**Phase 2b**, built only if `board-audit` shows `host_unattended` often
enough to matter: any accepted executor in the environment, at its
heartbeat.

### 4.4 Wire contract

- **Claims ride on responses** to authenticated board requests (`send`,
  `lease`, `release`, `agents`) and on `heartbeat`, and only to rows whose
  executor declaration was accepted and is not suspended, as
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
  - `state: spawning` is the fence. It also needs an unlapsed claim, an
    unchanged route generation, the recipient's `ring_mode` still `t3`,
    and the ring's `route` still `t3`. The shim starts the CLI only after
    it succeeds.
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
`route = t3`. The sender's receipt (`rung`, `pending`, `no_path`, §4.8) is
derived from the route and the host state, and stored as the message's
`wake.receipt`. The message's `wake.decision` stays `rung`, and `queued` is
never set, for every T3 ring, so the delivery read keeps returning that
mail if the row falls back to listening (§4.1). So every query that looks for
"the daemon decided to ring" (`serve_wake`, `park_gate`, `board-audit`)
sees T3 rings, and each one says below how it treats them.

New wake columns (phase 2a bump): `route`, `origin_agent_id`, `claimed_by`,
`claim_token`, `claim_until`, `host_state`, `host_attempts`, `retry_at`,
`held_by`, `sent_at`, `unattended_at`.

| State | Entered when | Next |
| --- | --- | --- |
| `pending` | The daemon decides to ring a row whose `ring_mode` is `t3`, a hold ends, or another executor's claim was refused | `held`, `claimed`, `satisfied`, `capped` |
| `held` | Another send to the recipient covers it (below) | `pending` when the hold ends, `satisfied` |
| `claimed` | An eligible executor takes it (`claim_until` = now + 60 s) | `spawning`; `not_started` for a refusal before the spawn; back to `pending` if the claim lapses |
| `spawning` | The fenced report succeeds | `sent`, `unknown`, `not_started`, `rejected` |
| `sent` | The CLI exits 0 and its `--json` thread id matches. The run id and `sent_at` are stored, and `served_at` is set, as for a listener ring | Terminal |
| `unknown` | Timeout or lost reply after the spawn, or the claim lapsed in `spawning`. `sent_at` is stored | Terminal. Never retried |
| `not_started` | The spawn failed, or the T3 server was unreachable, before T3 accepted anything; or the executor refused the claim | `pending`, with `retry_at` backoff (20 s, doubling to 10 min) for the recipient's own shim; `failed` after three faults there. An unreachable server is not a fault and retries until the ring is satisfied |
| `rejected` | T3 answered and refused: thread not found or archived | Terminal. The route is marked stale and `ring_mode` is withdrawn (§4.1) |
| `failed` | Three local faults at the recipient's own shim | Terminal, logged. `ring_mode` is withdrawn (§4.1) |
| `satisfied` | The ring's purpose is gone | Terminal |
| `capped` | The host-send cap is reached | Terminal, logged |

**Satisfied** is decided from acknowledgement and the grant, never from
activity or from reading. An attach, a heartbeat or an unrelated send all
advance `last_activity` before anything is read. A `receive` without
acknowledgement is how a subagent reads its parent's board
(`plugin/hooks/subagent-board-guard.sh` lets it through and refuses its
`ack`). It is checked at every claim and whenever a hold ends:

- every message the ring is for is acknowledged or expired;
- for a lease grant, the recipient no longer holds the grant;
- the recipient has a live park and the park filters refuse the ring.
  These are the done-park reopen rule and `park_authorized`, which the
  claim selector applies to every row with a live park. `serve_wake`
  computes them only for Codex rows (`wake.rs`, `live_park` is read only
  when `codex`), and they never apply to a row without a park. So urgent
  mail to an unparked T3 row, which the daemon decided to ring, is never
  filtered out here.

**Holds.** A ring is never satisfied because another ring exists. It is
held, and checked again when the hold ends, only while another T3 send to
the same recipient covers it:

- **Covered:**
  - while that send is `claimed` or `spawning`, so there is one send in
    flight per recipient;
  - after it reaches `sent` or `unknown`, until the turn it should start
    has ended. That is either:
    - **turn end:** a turn-end report (below) for a turn that began after
      `sent_at`;
    - **no turn:** the recipient was not attached at `sent_at`, and 60 s
      pass with no new attachment. In Appendix A, T3 started the provider
      session within a second of the CLI call, so 60 s with no attach
      means T3 did not start a turn. A recipient attached at `sent_at`
      gets the notice in its live process, at once or behind its current
      turn, so this rule never applies to it; or
    - **session gone:** the recipient was attached at or after `sent_at`
      and has since stopped heartbeating (no longer attached in §4.3's
      sense), so its process died or was released without a turn-end
      report.
- **Ends at once** when the covering send ends `not_started`, `rejected`
  or `failed`, or its claim lapses.
- **Backstop:** 30 minutes after the covering send, whatever else is true.
- **Never held:** a lease-grant ring, because its grant lapses about five
  minutes after it is made (`lease.rs`, the grant window), and a hold
  could outlast it.
- **Why every hold ends while an executor still exists.** Under T3, both
  the recipient's own shim and the originator's live at least 120 s after
  their turns end.
  - A turn-end hold ends while the recipient's own shim is attached, so
    that shim claims whatever is left at its next heartbeat.
  - A no-turn hold ends 60 s after the send, inside the originator's 120 s.
  - A session-gone hold ends 25 s after the last heartbeat. The originator
    is then alive if the resumed turn died within about 95 s of the send.
  - A later death, or the 30-minute backstop, can find both gone. The ring
    then gets `unattended_at`, as any ring nobody can carry does, and the
    recipient's next attach carries it.

**The Stop gate.** `Store::park_gate` blocks a parked session's Stop when
mail rang after its park. Today it compares the ring's `served_at` (for
queued receipts) or `created_at` with the turn's start. For a row whose
`ring_mode` is `t3`, an explicit predicate runs first, for parked and
unparked rows alike, over unacknowledged, unexpired mail with a T3 ring.
It uses the message's `created_at`, and the turn start the Stop hook
already passes. T3 Claude sessions run the plugin's Stop hook: the probe
thread in Appendix A was held for a status update by it.

- **Block** when the ring is `pending`, `held`, `claimed`, `not_started`,
  `failed` or `capped`. Reading it in the running turn is cheaper than a
  new turn, and acknowledging it satisfies the ring. This also stops a
  turn the user started, or a fallback turn, from ending without the mail.
- **Block** when the ring is `spawning`, `sent` or `unknown` and the
  running turn began after `sent_at` (or the claim, for `spawning`). This
  is the notice's own turn, and it must read what it was woken for.
- **Allow** when the ring is `spawning`, `sent` or `unknown` and the turn
  began before. The notice is queued behind this turn and will start the
  turn that reads it; blocking too would give one ring two turns.
- **The block reason** names the fix: acknowledge the mail
  (`memory_message receive` with `ack: true`).
- **The gate blocks once per turn.** `stop-wake.sh` asks it only when the
  Stop is not already a continuation (`stop_hook_active`), so the
  continuation's Stop is never asked and the turn then ends. A model that
  ignores the block therefore ends its turn with the mail unread. That
  ring is `sent` and terminal, so it is not sent again; only the
  recipient's other rings, held until now, can start one more notice turn
  after the turn-end report, and the host-send cap bounds that.

**The turn-end report.** The park gate cannot double as the turn-end
signal: it is not asked on a continuation's Stop, StopFailure skips it,
and a Stop it blocks does not end the turn. So the turn's end is reported
separately.

- `stop-wake.sh` and `lifecycle.ps1` post `POST
  /api/hook/turn-end?agent=<id>&since=<turn start>` once the Stop is
  allowed: after the gate answers allow (an error counts as allow), on a
  continuation's Stop, and on StopFailure with `failure=1`. A Stop the gate
  blocks posts nothing, because that turn continues.
- It is new behaviour inside the existing scripts, so `hooks.json` and the
  pins in `tests/test_codex_hook_launcher.py` are unchanged. Like the
  `woke` marker it runs in the background with a 2 s limit, and its answer
  is ignored.
- It is sent only when the shim has written a `<key>.t3` marker beside
  `<key>.agent`. The shim writes it when an attach or heartbeat reply
  shows the row stood down (`ring_via`) or waiting only on a report
  (`no_turn_report`, §4.1), and removes it otherwise. Every other
  listener row's turns post nothing.
- The daemon authenticates it as it does the park gate: the bearer's
  principal must own the agent row. A forged report can only end a hold
  early and cost one extra turn, which the cap bounds.
- `since` comes from the `<key>.turn` stamp the prompt hook writes on every
  prompt (`coordination-prompt.sh`). A report without one counts for a
  hold only if the row's latest process opened its attachment after
  `sent_at` and no report has arrived since, so that report is the first
  turn of the resumed process.
- **`turn_open`** governs only rings no send covers. While a `sent` or
  `unknown` notice covers the recipient, its other rings are held until a
  turn that began after `sent_at` reports its end, so the recipient's own
  shim cannot claim during the notice's turn whatever `turn_open` says.
  It is set by the first attach of each shim
  process (the shim sends `fresh: true` once per process, because a T3
  provider process starts for a turn) and cleared by a turn-end report. A
  recovery re-attach (`adapter.rs`, `reattach`) leaves it unchanged, since
  it starts no turn. The flag is not set by a turn the user starts in a
  live process; a ring claimed during such a turn queues its notice behind
  it, and the gate then allows that turn's Stop (above), so the ring still
  costs exactly one turn.

**Claim selection.** A new `claim_host_wakes(caller)`, not `serve_wake`,
offers claims, because `serve_wake` assumes a listening row: it returns
nothing for a non-listening Claude row, sends a non-listening Codex row to
`no_steer_path`, and never re-offers a ring served more than 25 s ago.

- It reuses `serve_wake`'s mail join (decision `rung`, unacknowledged,
  unexpired, a lease grant still held) and its privileged-first order. It
  applies the park filters as above.
- Its candidates are `route = t3` rings that are due (`ring_at`), `pending`
  (or `claimed` past `claim_until`, or `not_started` past `retry_at`), not
  held, whose recipient has `ring_mode = t3` and a route in the caller's
  accepted environment. The caller's claims must not be suspended (§4.3),
  and it must be one of:
  - the ring's `origin_agent_id`, while the recipient is not attached. An
    attached recipient is in a turn or between turns, and its own shim
    covers both;
  - the attached recipient itself, while `turn_open` is false (above).
    During the first turn of a resume, the Stop gate makes that turn read
    its mail, so a claim then would only queue a second turn behind it.
- It offers at most one claim per recipient. That recipient's other rings
  are then held by it.
- It has no listening precondition and no `no_steer_path` branch.
  Re-offers are governed by `claim_until`, `retry_at` and holds, not by
  `served_at`.
- `serve_wake` skips `route = t3` rings, so a listener and an executor are
  never both offered one ring.

**Caps.** The existing caps apply before the ring is decided. One new
daemon cap counts sends that reached `spawning`, per recipient row and per
`(host_env, host_thread_id)`, across all reasons (maintainer, conductor and
lease grants included). `not_started` does not count, because T3 accepted
nothing. The default is 12 an hour, because each send can resume a whole
session.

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
  it. The waiter is eligible when:
  - it is attached in §4.3's sense (a heartbeat within 25 s), so its own
    shim claims at its next heartbeat; or
  - all of these hold:
    - it has a live park;
    - the settle's authenticated caller (§4.3) is an accepted executor in
      the waiter's environment, so it becomes the grant's originator and
      can claim it in the response;
    - the drain can run in that request, because it does nothing while the
      daemon is not ready (`notice.rs`);
    - the host-send cap has room for the waiter, so the grant's ring can be
      sent at once.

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
| The sender executed; `unknown` | `rung` | `host_unconfirmed` | None. The text says T3 may have accepted the notice and its acceptance is unconfirmed; do not resend, because the ring is sent again if no turn starts within a minute |
| The sender executed; `not_started`, retrying | `pending` | `host_retrying` | None. The ring is retried automatically |
| The sender can execute, but `ring_at` is still ahead (fan-out stagger) | `pending` | `staggered` | None. The sender's own session sends it when due |
| Held behind another send (§4.5) | `pending` | `held` | None. The text says a notice to this recipient is already in flight or has just been sent, and this ring follows if that notice does not start a turn that reads it |
| The recipient is attached (§4.3) | `pending` | `recipient_executor` | None. The recipient's own session reads it before its turn ends, or rings it between turns |
| No eligible executor now | `no_path` | `host_unattended` | The fallback below |
| `failed` (three faults at the recipient's own shim) | `no_path` | `host_send_failed` | The fallback below |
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
  starts a turn, and its shim attaches.
  - While it is attached, no originator may claim the pending ring, and
    its own shim may not either until that first turn's turn-end report
    (`turn_open`, §4.5).
  - The Stop gate blocks that turn's Stop until it acknowledges the mail,
    which satisfies the ring. The gate blocks once per turn, so a model
    that ignores it ends the turn anyway; the ring is then claimed after
    the turn-end report and costs one more turn.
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
   after its turn-end report, so they cost one more turn, not two. If the
   conductor is still attached when the first send goes out, the notice
   reaches its live process, at once or behind its current turn; the
   60 s no-attach rule does not apply, and the hold ends at the turn-end
   report of the turn that began after `sent_at`.
4. **The notice's turn dies before reading.** The first send reached
   `sent`, and the turn errored before acknowledging. StopFailure posts
   the turn-end report, which ends the hold. The conductor's own shim is
   attached for another 120 s, and at its next heartbeat it claims the
   pending rings. They start a new turn.
5. **The first notice's fate is unknown.** A worker's send to the parked
   conductor ends `unknown` (the CLI timed out after spawning), and its
   sender got `rung` / `host_unconfirmed`. A second worker's milestone
   arrives; its ring is held, and its sender gets `pending` / `held`.
   - If T3 accepted the first notice, the conductor attaches, and its
     turn cannot end before it acknowledges both messages.
   - If it did not, no attach follows, so 60 s after the first send the
     hold ends. Both workers are still inside their 120 s, and the second
     worker's shim claims its ring at its next request or heartbeat.
   - Each sender got one accurate action: none.
6. **A notice queued behind a long turn.** An attached recipient is in a
   long turn. No originator may claim while it is attached, and its own
   shim claims only between turns, so nothing queues behind the turn. The
   Stop gate makes the turn acknowledge the mail before it ends. If a
   notice was already queued (the recipient attached after the send), the
   gate allows Stop for it, and the queued notice starts the turn that
   reads it.
7. **A hard kill 110 s after the turn.** A sender on another machine gets
   `pending` / `recipient_executor`. If the recipient's heartbeat claims
   before the kill, the send starts a turn. If not, the recipient stops
   heartbeating, so 25 s later it no longer counts as attached, and the
   ring gets `unattended_at` unless an originator on its machine can
   claim it.
8. **A sender's fallback by hand.** A sender on another machine got
   `host_unattended` and sent the fixed line with `t3_thread_send`. The
   thread resumes and attaches. Nobody claims during its first turn, and
   the Stop gate keeps that turn from ending before it acknowledges the
   mail. There is no second turn.
9. **A broken executor elsewhere.** A worker's shim
   claims a ring but has no matching binding, perhaps because it runs
   under another OS user. Its refusal is charged to it: it gets no more
   claims until it attaches again, and the ring goes back to `pending`.
   The recipient's `ring_mode` is untouched.
10. **A broken CLI at the recipient.** Three faults at the recipient's own
    shim make the ring `failed`, and `ring_mode` is withdrawn. The next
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
- A notice can still queue behind a running turn in two narrow cases: the
  recipient's own shim claims between turns just as a new turn starts, or
  a send races a resume within the 25 s heartbeat window. Either costs one
  short turn, and the cap bounds it.
- A resumed turn that dies more than about 95 s after the send, without a
  hook, can leave its rings to the recipient's next attach (§4.5).
- `sent` proves T3 accepted the message, not that the model read the mail.
- A process of the owner's principal can post a turn-end report for its
  own row, ending a hold early. That costs at most one extra turn per
  report, and the cap bounds it; another principal's report is refused
  (§4.5).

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
   - No offer comes before the row's first turn-end report; the row shows
     `no_turn_report`, and the offer rides on the first heartbeat after
     the report (near-miss: everything else admitted).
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
   - A stale principal store pauses claims without withdrawing, and so
     does a `not_started` ring that is still retrying (both near-miss).
9. **Skew.** Over REST, a refused attach is retried without `stand_down`
   and `executor`, then without `host`, at most twice. Against a phase 1
   daemon, the first retry records `host`; against an older one, the
   second retry attaches as today. No retry stands down. A phase 1 shim
   against a phase 2a daemon gets no offer.
10. **Executors and fault charging.**
    - A Claude CLI shim on the same PC whose declaration was accepted
      receives its own send's claim.
    - A non-owner principal's declaration is ignored, including an invited
      friend's stored principal (near-miss).
    - An undeclared shim receives no `host_claims`.
    - An executor whose claim fails its own binding or CLI check is
      suspended until it attaches again. The ring returns to `pending`, and
      the recipient's `ring_mode` is untouched (near-miss: three faults at
      the recipient's own shim do withdraw it).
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
      successor claimed is refused at `spawning`.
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
    - A done park offers only privileged and reopen-authorised rings, for a
      Claude row as well as a Codex one.
    - Urgent mail to an unparked T3 row is offered (near-miss: the park
      filters do not apply without a park).
    - While the recipient is attached, its originator is not offered the
      ring. Its own shim is not offered it while `turn_open` is set (the
      first attach of a process sets it), and is after that turn's
      turn-end report.
    - A recovery re-attach between turns leaves `turn_open` clear, so the
      shim is still offered the ring (near-miss: a fresh process's attach
      sets it).
15. **The spawn.** The fake CLI receives exactly the fixed notice on stdin
    and the thread id in argv. Message text with shell or batch
    metacharacters never reaches argv or the environment, and no
    `PSEUDOLIFE_*` variable or bearer reaches the child. A cancelled tool
    call does not cancel the spawn.
16. **States.**
    - A lapse in `claimed` returns to `pending`; a lapse in `spawning`
      becomes `unknown` and is never retried.
    - An unreachable server keeps retrying with backoff and never counts
      against the cap.
    - A refusal by T3 becomes `rejected` and marks the route stale.
    - `sent` sets `served_at` and `sent_at`; `unknown` sets only `sent_at`.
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
    - A `sent` or `unknown` notice to a detached recipient with no attach
      within 60 s releases them, and the originator, still inside its
      120 s, claims. A notice to a recipient attached at `sent_at` keeps
      them held past 60 s until its turn reports its end (near-miss).
    - A resumed turn's turn-end report (Stop or StopFailure), or its
      heartbeat stopping, releases them while the recipient's own shim or
      the originator can still claim.
    - A turn-end report whose `since` predates `sent_at` releases nothing
      (near-miss); one without `since` releases only as the first report
      after a fresh attach that followed `sent_at`.
    - A lease-grant ring is never held (near-miss).
19. **The Stop gate.** For a stood-down row, parked or not:
    - Stop blocks for unacknowledged mail with a ring in `pending`, `held`,
      `claimed`, `not_started`, `failed` or `capped`, whenever the ring was
      decided.
    - Stop blocks for a `sent` ring in the turn that began after `sent_at`.
    - Stop is allowed for a `sent` or `spawning` ring in a turn that began
      before it (near-miss).
    - StopFailure never blocks.
19a. **The turn-end report** (hook tests for `stop-wake.sh` and
    `lifecycle.ps1`, plus the daemon handler).
    - An allowed Stop, a continuation's Stop (`stop_hook_active`) and
      StopFailure each post one report when the `<key>.t3` marker exists.
    - A Stop the gate blocks posts none (near-miss: the same Stop allowed
      posts one).
    - Without the marker nothing is posted, and a disabled wake hook posts
      nothing at all.
    - A report for an agent row the bearer's principal does not own
      changes nothing.
    - `hooks.json` is byte-identical, so the Codex hook pins hold.
20. **Caps.** The host-send cap counts maintainer, conductor and
    lease-grant reasons, ignores `not_started`, and is shared by two rows
    naming one thread.
21. **Reachability.**
    - `settle` grants to a T3 waiter that heartbeated within 25 s. It grants
      to a parked released one only when an authenticated accepted executor
      in its environment runs the settle, the drain is ready and the cap
      has room.
    - It skips a waiter whose attachment lease is still live but whose
      heartbeat stopped 30 s ago (near-miss: the old recency test, and the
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
27. In a T3 Claude thread, the prompt hook writes `<key>.turn` for a turn a
    T3 send started, and the Stop hook's turn-end report reaches the
    daemon with that `since`; a turn made to fail reports through
    StopFailure.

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
    `coordination_agents` `executor_env`, `ring_mode`, `turn_open`, and
    the time of the row's last turn-end report. The
    settle's caller goes in the existing `lease_grant` event payload and
    needs no column.
  - The two-step attach agreement, stand-down, activation and withdrawal.
  - Executors, fault charging, the wire contract and the fence.
  - The states, holds, the claim selector, the Stop-gate predicate and the
    cap.
  - The turn-end report: the `POST /api/hook/turn-end` handler, its posts
    from `stop-wake.sh` and `lifecycle.ps1`, and the shim's `<key>.t3`
    marker. These are `plugin/` and shim changes, so the deploy needs the
    client step (CLAUDE.md, shipping checklist item 6); `hooks.json` is
    unchanged.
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
     T3-sent turn's stamp and StopFailure. Without the
     prompt hook, reports carry no `since` and count only as a resumed
     process's first turn (§4.5); without StopFailure, an errored turn's
     holds end by the heartbeat timeout or the backstop.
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

| Item | Verdict | Where it is now |
| --- | --- | --- |
| Round 4's answer ended holds at "the Stop gate runs", but the gate is never asked on a continuation's Stop, StopFailure makes no daemon call, a Stop the gate blocks does not end the turn, and a disabled or absent hook sends nothing | Accepted (verified in `stop-wake.sh`, `lifecycle.ps1`, `hooks.json`) | An explicit turn-end report on every allowed Stop and on StopFailure, none on a blocked Stop (§4.5). Tests 18 and 19a, probe 27 |
| Stand-down assumed the reporter exists; Antigravity has no hooks | Accepted | Offered only after the row's first turn-end report; the shim declines when its hook is disabled (§4.1). Test 7 |
| "A turn has ended since the attachment began" stalled after a recovery re-attach, which opens no turn | Accepted (verified in `adapter.rs`) | `turn_open`, set only by a process's first attach (§4.5). Test 14 |
| A model that ignores the gate ends its turn anyway, because the gate blocks once per turn | Accepted as a bounded gap | That ring is terminal; only held rings can start one more turn, under the cap (§4.5) |
| The 60 s no-attach rule fired for a recipient already attached at `sent_at`, letting its own shim claim during the notice's turn | Accepted | The rule applies only to a recipient not attached at `sent_at`; the covering send holds the rest until the notice's turn reports its end (§4.5, §4.9 case 3). Test 18 |
| `ring_mode` was described both per attachment and per row; an older shim resuming a stood-down row would not withdraw | Accepted | Per row; any attach that does not confirm withdraws, including one with no `stand_down` (§4.1 step 3, skew table). Test 7 |
| A forged turn-end report was not in the threat model | Accepted | §4.10 accepted gaps; reports are refused for rows of another principal (§4.5). Test 19a |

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
  after its shim wrote `<key>.agent`, so the plugin's prompt hook runs in a
  T3 Claude session and stamps the turn start the turn-end report reuses.
  Whether a turn started by `t3 thread send` gets a stamp, and whether
  StopFailure runs, are still owed by probe 27.
