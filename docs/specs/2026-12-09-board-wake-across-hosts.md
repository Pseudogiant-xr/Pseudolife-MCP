# Board wake across hosts

Board mail is meant to wake a parked agent session when a peer sends what it
is waiting for. Today that wake lives inside the recipient's own process: a
Claude Code Stop hook, a Codex doorbell, or a `wait-mail` command. Any host
that reclaims idle sessions kills it, and T3 Code does so 120 s after every
turn. This spec maps how each host we support keeps, kills and restarts
sessions. It proposes that the board record how each session's host can be
reached, and that a live Pseudolife client on the same machine carries out a
ring through that host when the recipient's own listener is gone, so a
sender's receipt says truthfully what will happen.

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
| Codex app-server under T3 | T3 keeps the thread subscribed for 120 s after the last turn T3 started [repo][t3 src] | The doorbell inside the window, but T3 does not show that turn (t3code #23919) [repo]. `t3 thread send` at any time [t3 src] | The thread is unsubscribed, MCP servers stop, the shim exits [repo] | `thread/resume`, which restarts MCP servers [t3 src] | A T3 send | **Misclassified**: a T3 Codex probe row got `wake_disabled` with the Claude fallback text [probe] |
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
  [probe: names read from the shim process]. `CLAUDE_CODE_ENTRYPOINT`'s
  values are undocumented. The binary contains `sdk-ts`, `sdk-py` and
  `sdk-cli` [unverified].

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
- **What pins a session.** A release is skipped and re-checked every 120 s
  while any of these hold [t3 src]:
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
- **On this PC Antigravity is not on the board** [probe]:
  - The T3 Antigravity probe reported that the `pseudolife-memory` server
    exposed none of the board tools.
  - The installed `mcp_config.json` sets `PSEUDOLIFE_MCP_NO_SPAWN=1` with no
    daemon URL or bearer, and the server's own instructions file says the
    daemon "did not answer when this session started".
  - This is an install-path bug, tracked separately (§9). Until it is
    fixed, Antigravity rows do not exist, so nothing in §4 applies to them.

## 3. Current state in this repository

### 3.1 Listeners

- **`plugin/hooks/stop-wake.sh`** (Windows: `lifecycle.ps1 -Event Stop`,
  which runs only the park gate for Codex):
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
    key, which is the optional live-bridge flag, not the doorbell;
  - since the board does not know the host, the Claude fallback lists three
    host paths and says "the board cannot tell which host it is".
- Defects this work observed:
  1. **A T3 Claude row reads `no_path` / `listener_rearming` for about
     20 s after each turn end even when the ring will fire.** The watcher
     was armed 3 s after the turn. The daemon only learns
     `ring_armed_until` at the next heartbeat. The ring then fired 14 s
     after the send [probe].
  2. **A T3 Codex probe row answered `wake_disabled` with the Claude
     fallback text and `t3_thread_send` in its paths** [probe]. The
     doorbell had not armed, and the row was not recognised as Codex.
     Root cause not yet traced; a phase 1 PR item.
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
  exact "gone" signal (attachment lapsed), which this design reuses as the
  trigger for a host send.

### 3.5 Open issues

- **#2230:** this spec.
- **#1906:** a doorbell row stays armed for up to a minute after its shim
  stopped. Phase 1 adds the clean-shutdown detach it asks for, because the
  host path waits on that lapse.
- **#639:** `no_path` for a Codex bell that does wake. Settled here only as
  receipt vocabulary (§4.5).
- **#1262:** T3 host identity fields. This design reuses its field names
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

### 4.1 Principle

A ring is carried out by the cheapest path that is alive:

1. **The recipient's own listener**, while its session process is attached
   and armed (Stop hook, doorbell, `wait-mail`). This is today's path,
   unchanged.
2. **The recipient's host**, when the session process is gone but the host
   that owns it is not. Only T3 Code offers this today: `t3 thread send`
   resumes a released thread. A live Pseudolife client on the same machine
   runs the command.
3. **Nothing.** The receipt says `no_path` with one action the sender can
   take.

The daemon still decides *whether* to ring: park rules, clears, urgency,
caps and the 2 October 2026 ruling that plain mail never wakes are
unchanged. This design changes only *who carries out* a ring the daemon has
already decided, and what the receipt says.

### 4.2 Host route

At attach, the shim reports a host route as part of its capabilities, using
#1262's names:

```json
"host": {"kind": "t3", "thread_id": "<T3CODE_THREAD_ID>", "env": "<T3 environment id>", "provider": "claude|codex|antigravity"}
```

The shim sets `kind: "t3"` only when all of these hold. Anything else
reports no route, which is today's behaviour.

- `T3CODE_THREAD_ID` is present and matches a recognised T3 thread-id shape:
  `mcp:<uuid>`, `mcp:launch:<64 hex>`, or another shape added from T3's
  source with a test.
- The T3 environment id file exists under the T3 home (`T3CODE_HOME`,
  otherwise `~/.t3`).
- The shim's own host is the thread's provider, not a nested CLI started
  from that thread's shell:
  - Claude: `CLAUDE_CODE_ENTRYPOINT` is an SDK entrypoint and
    `CLAUDE_CODE_CHILD_SESSION` is unset;
  - Codex: the writer is `codex` and the MCP request's `_meta.threadId`
    resolves;
  - Antigravity: the T3 ACP bridge variables are present.
- Once, at attach, the shim runs `t3 thread show <id> --json`. The returned
  thread id must equal it, the thread must not be archived, and its
  provider must match. The result is cached for the shim's life.

### 4.3 Who rings: the decision table

| Recipient state (from the row) | Ring carried out by | Receipt |
| --- | --- | --- |
| Attached, listener armed | Its own listener (today) | `rung`, `path: listener` |
| Attached, listener not armed (mid-turn, or the first heartbeat after a turn end) | Its own listener at the next arm, or its next tool result shows the mail (today) | `rung`, `path: listener_pending` when the row has a Stop hook or doorbell that re-arms at turn end; otherwise today's `no_path` / `listener_rearming` |
| Detached (attachment lapsed), `host.kind = t3`, a live executor exists (§4.4) | An executor's `t3 thread send` | `rung`, `path: host` |
| Detached, `host.kind = t3`, no live executor | Pending until an executor attaches on that machine | `no_path`, `reason: host_unattended`, one action |
| Detached, no host route | Nobody | `no_path`, today's reason, one action for the host the row names, or today's text when it names none |

"Detached" is the exact signal from the 2 November spec: `lease_until` in
the past. With phase 1's clean-shutdown detach it lapses as soon as the
shim exits.

A host send is never used for an attached row. The recipient's own path
handles that row, so one ring never produces two turns.

### 4.4 The executor

The executor is any live Pseudolife shim that satisfies all three:

- it has the same principal as the recipient row;
- it reports the same T3 environment id;
- it can run the T3 CLI.

Every eligible shim is a candidate, including the sender's own and the
recipient's own once it is resumed. No new process is started for this.

- **Claim.** The daemon keeps the ring as today's pending wake row, with
  `path: host`. An eligible shim claims it atomically: at its 20 s
  heartbeat, through the same `serve_wake` offer that already serves rings,
  or in the response to its own `send`, which takes the latency to zero in
  the usual case of one T3 thread mailing another on the same PC. The claim
  marks the wake served. A second claim gets nothing.
- **Run.**
  - The command is `<T3 CLI> thread send <thread_id> <notice>`.
  - It is spawned with an argv array and no shell. Its timeout is 30 s.
  - The CLI path is the executor's `T3CODE_CLI_PATH`, else `<T3 home>/bin/t3`
    (`t3.cmd` on Windows). It must be a regular file under the T3 home.
- **The notice is fixed and count-only:**

  > Pseudolife board: N addressed messages are waiting for this session.
  > Read them with memory_message receive. This notice is from the board,
  > not from the user.

  It never carries peer text, a sender's name or a subject, because the
  host delivers it as a user-role turn. This is the doorbell's rule from
  2026-09-12.
- **Report.**
  - The executor posts the CLI's exit status and the T3 run id to the
    daemon, as the Stop hook's `woke` marker does.
  - A failure clears the claim once, so another executor may retry.
  - A second failure leaves the mail queued and logs `host_send_failed`
    for `board-audit`.
- **Caps.** The existing per-recipient, nightly and urgent caps apply
  before the claim, and the Stop hook's 20 wakes an hour applies per
  recipient on the executor side.

### 4.5 Receipts

- **Wake paths in `fallback_paths`:**
  - `listener`: the recipient's own;
  - `host:t3`: a T3 send;
  - `codex_doorbell`;
  - `claude_desktop_send_message`;
  - `maintainer_types`.
- **One action.** `fallback` names one action, the host's, instead of
  listing three hosts the board "cannot tell apart". Examples:
  - T3 row with no executor: "Mail is queued. The session's T3 thread is
    released and no Pseudolife session on that machine is active to resume
    it. It rings when one is. To reach it now from a T3 thread on that
    machine, send to it with `t3_thread_send`."
  - Closed Claude CLI session: "The session is closed. Mail waits for its
    next start."
  - Codex doorbell row whose shim has gone: "Mail waits for the thread's
    next turn. The maintainer can type into it."
- **`decision` values stay as they are.** `rung` means a path is armed or
  claimable, never that the model read the mail. The new `path` field
  carries the distinction #639 asks for, so stored `coordination_wakes`
  values need no migration.
- **Senders without the host tool.** A recipient's thread id appears in
  `fallback` only to senders of the same principal. Others see "its host
  can reach it; the maintainer can type into it".

### 4.6 Threat model

A host send starts a turn with the maintainer's local T3 credentials, so it
is a guard that acts for the maintainer.

**What must never happen:**

- peer-controlled text reaches a turn;
- a thread is woken by a route its own session did not register;
- an executor acts for another principal or another T3 environment;
- a malformed thread id or CLI path reaches a process spawn;
- one ring produces more than one turn;
- the board's caps are bypassed.

**Controls:**

- the fixed notice;
- the route reported by the recipient's own shim, never taken from a
  sender's input;
- principal and environment-id equality checked by both the daemon and the
  executor;
- a positive allowlist of thread-id shapes and the CLI path rule, with
  anything else refused and logged;
- an argv spawn;
- an atomic claim;
- the caps applied before the claim.

**Accepted gaps:**

- A same-user process with a bearer could register any thread id as its own
  route. The same process can already run `t3 thread send` itself, so the
  board grants nothing new.
- A woken thread that has since been reused for other work gets one notice
  turn. It reads nothing addressed to it and ends.
- T3's queue gives no proof of reading. `rung` keeps meaning "carried out",
  not "read".

### 4.7 Ownership and upstream asks

Pseudolife owns:

- the host route;
- the executor claim and the T3 CLI call;
- the receipts;
- the doorbell's T3 exception: under T3 a Codex shim reports the T3 route
  and does not arm the doorbell, because a doorbell turn there is
  invisible;
- clean-shutdown detach;
- the Antigravity install fix.

T3 Code owns, and these are drafted for the maintainer to file or not:

> **A scoped wake capability that survives idle release.** External tools
> that coordinate agents (MCP servers, shared memory) need to start a turn
> in a T3 thread after T3 has released its provider session. Today the only
> path is the `t3` CLI with the user's full local credentials, which works
> only on the same machine. Please expose, per thread, a capability limited
> to queueing one message into that thread (for example a
> `T3CODE_WAKE_URL` with a token scoped to that thread, revocable, and
> stable across releases), and document `t3 thread send --json`'s output
> and exit codes as a stable interface in the meantime.

> **Show turns a provider starts on its own** (#23919), so a Codex thread
> woken by `codex queue` does not run invisibly.

**Not asked:** that T3 treat an `asyncRewake` Stop hook as pending work
(#2230's third item). Our hook waits 14 days, so that would pin every
Claude session forever and undo T3's release (§5).

## 5. Alternatives rejected

1. **Keep every parked session pinned.** A background `wait-mail` per
   session, or T3 treating the Stop hook as pending work.
   - It works today (the conductor uses it).
   - It keeps a `claude` process, a shim and a watcher alive per parked
     session indefinitely, which is the memory T3 releases them to recover.
   - It costs a re-arm turn every 2 hours under the background-task cap.
   - Codex has no equivalent.
   - Kept only as the phase 0 interim for a session that must stay
     reachable.
2. **A per-machine Pseudolife wake process.**
   - It is a surprise process and a new install, update and uninstall
     surface.
   - Live shims already fill the role.
   - Revisit only if `host_unattended` proves common in `board-audit`.
3. **The daemon calls T3's HTTP or WebSocket API.**
   - The daemon is often on another machine.
   - It would need a long-lived full-access T3 credential.
   - The WebSocket path rewrites the sender as `user` (#47523).
4. **A T3 scheduled-task webhook per thread.**
   - This is the right shape: a scoped capability URL.
   - It needs T3 Connect and an agent action to create it per thread.
   - It became the upstream ask instead.
5. **Claude Code cross-session messaging as the Claude wake.**
   - It is an official inbound path, but it lives in the `claude` process
     and dies on release like the Stop hook.
   - Inbound messages are held in sessions that bypass permissions, and
     Desktop drops them.
   - Claude only. No gain over the Stop hook.
6. **Channels.** A research preview: a launch flag, ignored under the SDK,
   and refused on the newer MCP revision.
7. **`codex queue` from an executor for a released Codex thread.** The
   queue dispatches only to a loaded thread. Under T3 the turn would be
   invisible anyway.
8. **Receipt-only as the end state** (#2230's first item alone): the sender
   calls `t3_thread_send` itself.
   - Every sender has to learn host mechanics.
   - Senders outside T3 cannot do it.
   - It does nothing for daemon-originated wakes (lease grants, maintainer
     mail).
   - Kept as phase 1, because it is cheap and stands on its own.
9. **Antigravity `agentapi send-message`.** Its behaviour on an idle
   conversation is undocumented, and it needs the language server's address
   and CSRF token. Revisit after a probe. Out of scope until Antigravity
   joins the board.

## 6. Proposed policy text (for maintainer approval, word for word)

### 6.1 CLAUDE.md, "Sharing the machine"

Replace these two bullets:

> - A park record does not keep a wake listener alive, the host does: …
> - **A Codex session run by T3 Code parks as `next-turn-only`**, …

**Phase 0 (now), with:**

> - A park record does not keep a wake listener alive, the host does: a
>   session in T3 Code is released two minutes after its turn ends, which
>   ends its Stop hook, doorbell and any `wait-mail`, so a T3 session that
>   must be reachable while parked keeps a main-session background
>   `pseudolife-mcp wait-mail --timeout 7000` (re-armed after a ring or
>   timeout; it keeps T3 from releasing the session) and otherwise says
>   `next-turn-only`; elsewhere the Stop hook or Codex doorbell listens while
>   the session is open.
> - **On a `no_path` receipt for a T3 Code recipient, send the same short
>   note with `t3_thread_send` to its thread** when you are a T3 thread on
>   the same machine, because the board cannot yet resume a released thread.

**Phase 3 (after the executor ships), with:**

> - A park record does not keep a wake listener alive, the host does: a
>   session in T3 Code needs no listener of its own, because a ring the
>   board decides resumes its thread through T3 while any Pseudolife
>   session on that machine is active; elsewhere the Stop hook or Codex
>   doorbell listens while the session is open, and a host with neither
>   says `next-turn-only`.
> - **Follow a `no_path` receipt's one action**, because it names the
>   recipient's host.

### 6.2 `examples/hook-instructions.md`, "Waiting and delivery"

Phase 3 text (it must keep the file under 3,500 bytes):

> A park does not arm a listener. Claude Code's Stop hook listens while the
> session is open; Codex uses its doorbell; a T3 Code session is resumed
> through T3 by the board. Otherwise say `next-turn-only`. `done` stays
> reachable: urgent mail from the maintainer, the maintainer's conductor for
> the project or the named clearer reopens it. `rung` means a path will
> carry the ring, not that it was read. On `no_path`, take the receipt's one
> action; tell the maintainer when urgent.

### 6.3 Skills and the global instructions

- No repo skill mentions wake paths.
- The global instructions' exception for this task ("if your mail receipt
  says `no_path`, also send … with `t3_thread_send`") becomes unnecessary
  after phase 2. That file is the maintainer's to edit.

## 7. Regression tests

Each test is watched RED before its fix. Near-miss cases are marked
(near-miss).

### Phase 1: daemon (`rust/daemon/src/board/wake.rs` unit tests and board integration)

1. A detached T3 row (`host.kind = t3`) with a lapsed listener gets
   `no_path` with the T3 action and `fallback_paths: ["host:t3"]`. A
   detached row with no host route in the same state keeps today's reason
   and text byte for byte (near-miss).
2. A Codex doorbell row with no `codex` capability key gets the Codex text,
   not the Claude text: the 9 December misclassification.
3. A same-principal sender sees the thread id in `fallback`; another
   principal does not.

### Phase 1: shim (`rust/shim` tests)

4. With `T3CODE_THREAD_ID` set, an SDK entrypoint and an environment id
   present, the shim reports the route.
5. Not a T3 route (near-miss each):
   - a Claude CLI started from a T3 thread's shell (`T3CODE_THREAD_ID` set,
     CLI entrypoint, `CLAUDE_CODE_CHILD_SESSION=1`);
   - a malformed thread id;
   - a missing environment id file;
   - `t3 thread show` returning another id, an archived thread or another
     provider.
6. A clean shutdown (stdin closed) detaches the row at once. A killed shim
   lapses by the documented expiry (#1906's two cases).

### Phase 2: executor

7. Two eligible shims race for one host wake: exactly one runs the CLI,
   which a fake `t3` records.
8. The fake CLI receives exactly the fixed notice and the route's thread
   id. A message whose text contains shell metacharacters, a sender name or
   a URL never appears in argv.
9. Refusals with no spawn:
   - an executor with another environment id;
   - another principal;
   - a CLI path outside the T3 home;
   - a thread id outside the allowlist.
10. No eligible shim: the receipt is `no_path` / `host_unattended`. When a
    shim on that machine attaches later, it claims the pending wake
    (near-miss: one from another machine does not).
11. An attached row whose listener is armed is never host-sent, even when
    an executor is live (near-miss: the 20 s window after a turn end gets
    `listener_pending`, not a host send).
12. The caps: past the recipient's hourly cap the decision is `capped` and
    nothing is claimable. A CLI failure releases the claim once, and a
    second failure logs `host_send_failed` and leaves the mail queued.
13. Plain mail to an unparked T3 row is never host-sent (the 2 October
    ruling).

### Live probes after deploy (CLAUDE.md "verify live")

14. Repeat Appendix A's T3 Claude probe:
    - a released thread is resumed by a ring with no hand-run CLI, and the
      receipt reads `rung` / `path: host`;
    - a probe on a CLI session's row is unchanged.

## 8. Phased implementation

Each phase is one PR, or two where marked, and each can stop there.

- **Phase 0. Docs and policy, no code.**
  - §6.1 phase 0 text, after approval.
  - Correct the configuration guide's host table and its "parent or the
    maintainer" claim.
  - Note the T3 pin facts (§2.4) in the guide.
  - Docs-only.
- **Phase 1. Host route and truthful receipts.** Shim plus daemon. The
  route is a capability, so no schema change.
  - The route report (§4.2).
  - Clean-shutdown detach (#1906).
  - One-action receipts and the `path` field (§4.5).
  - The Codex misclassification fix.
  - Tests 1 to 6.
  - Changelog fragment.
- **Phase 2. The executor.** Shim plus daemon; two PRs if the daemon claim
  lands first.
  - Claimable host wakes.
  - The executor.
  - The doorbell's T3 exception.
  - Tests 7 to 13.
  - Live probe 14.
  - Changelog fragment.
  - A board-audit counter for `host_unattended` and `host_send_failed`.
- **Phase 3. Policy.** §6.1 phase 3 and §6.2 text, after approval. Retire
  the interim rule.
- **Not planned:**
  - The upstream asks (§4.7). The maintainer files them or not. If T3 ships
    a scoped wake URL, a later design may let the daemon call it directly
    and retire the same-machine requirement.
  - The Antigravity board fix, tracked as its own issue.

## 9. Open questions and owed probes

1. **What `CLAUDE_CODE_ENTRYPOINT` reads** under the T3 SDK, the CLI and
   Desktop. Only the variable's presence was read. Needed for §4.2's
   nested-CLI check.
2. **Whether Codex under T3 passes `T3CODE_THREAD_ID`** to every MCP server
   or only because of our config. Only presence was observed.
3. **Why the T3 Codex probe's doorbell never armed** (`wake_disabled`, no
   wake inside the window). Phase 1 traces it.
4. **Antigravity install bug.** No daemon URL or bearer reaches the
   Antigravity MCP config, so it never joins the board. File an issue with
   the repro.
5. **How often `host_unattended` happens**, meaning no live Pseudolife
   session on the recipient's machine. Measure after phase 2 before
   considering alternative 2.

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
  - 00:52:48.6: `t3 thread send <thread> <fixed notice>` returns in 0.6 s
    with `delivery: started`.
  - 00:52:49.05: the run starts, with a new `claude` and shim.
  - 00:53:01: the model's first command.
  - 00:53:06: the run ends after receiving and acking the mail.
- **Environment variables read from the shim processes** (names only):
  - under T3 Claude: `T3CODE_THREAD_ID`, `T3CODE_CLI_PATH`,
    `CLAUDE_CODE_MESSAGING_SOCKET`, `CLAUDE_CODE_ENTRYPOINT`;
  - under T3 Codex: `T3CODE_THREAD_ID` only;
  - under T3 Antigravity: `T3CODE_THREAD_ID`, `T3CODE_CLI_PATH` and the T3
    ACP bridge variables.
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
