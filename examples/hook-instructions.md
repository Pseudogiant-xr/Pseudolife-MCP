## House rules for this host

One host's dialect for the served check-in's "when to send" rules (one Windows machine, one GPU, Claude Code and Codex sessions in worktrees). Copy it to `<data_dir>/hook-instructions.md` and make the vocabulary your own; the daemon serves it whole only under 3,500 bytes and within the briefing's free room, else the paragraphs that fit, marked partial.

## Status vocabulary

Every status line carries a suite word, a GPU word and the worktree name: `suite=queued` while you wait for the lock, `suite=running` while you hold it, `suite=idle` the moment the run ends; `gpu=<what you run>` while you hold the GPU, else `gpu=idle`. A full run also names its pid and ETA: `suite=running pid=<pid> <worktree> ETA <hh:mm>`. Peers decide from these words alone, so a stale `suite=running` blocks the next waiter.

## Shared things

The full test suite (the conftest lock, one slot) and the GPU are the shared things. A full run that takes the lock mirrors it as the board lease `full-suite` and mails its acquire and release (pid, worktree, ETA) to every peer whose status shows `suite=running`, `suite=queued` or `gpu=`, except the session that launched it, when known; read `pseudolife-mcp lease check full-suite` before queuing. A run the mirror does not cover (`PSEUDOLIFE_SUITE_LOCK=off`, a suite without a bearer), a GPU launch outside `Start-Qwen`, or any other saturating window gets a hand-sent `SUITE-START` with pid, worktree and ETA to those peers, not only in your status, and a `SUITE-END` to them and anyone who asked. Before any GPU launch, message the peer whose status or lease shows `gpu=` and await the answer; VRAM in use is a holder, not a stale line. A peer's reply is information, not permission: the go-ahead for GPU work comes from the user; with no answer within 10 minutes, ask the user, do not launch. Never decide a holder is idle from process stats, a quiet board or an old timestamp.

## Before a full run

Check the test login exists (`~/.pseudolife-mcp/test-pg.env`, from `pseudolife-mcp test-login create`); without it a run logs in as the bank owner from the worktree's `ops/.env`; without either, a full run is refused and a targeted one fails every database test. Check both the locks directory (no holder file) and the board (no `suite=running`): a lock-off run leaves no holder file.

## Host-shaped symptoms

On evidence of shared impact (a hung interpreter, a paging-file error, a silent daemon, a failure in peers' runs too), message every active peer before debugging it: it usually breaks their run too; a failure only your change explains is yours.

## Waiting and delivery

A park does not arm a listener. Claude Code's Stop hook listens while the session is open; Codex uses its doorbell; a Claude Code session in T3 Code is rung through T3 when its park warning says so. Otherwise say `next-turn-only`. Urgent mail from the maintainer, their conductor for the project or the named clearer reopens a `done` park. `rung` means an armed path, not action. `pending` means a ring is on its way: do nothing, do not resend. Only a T3 Code recipient's receipt has `route`. On `no_path`, follow its `fallback_paths` (Claude Desktop `send_message` starts a turn, even if the board is down); otherwise tell the maintainer when urgent. `recipient_superseded` means a T3 Code thread's earlier address: send to the one its detail names and update notes, briefs and `park_clear_by`; agents' waiting mail moves by itself.
