## House rules for this host

One host's dialect for the served check-in's "when to send" rules (one Windows machine, one full suite at a time, one GPU, Claude Code and Codex sessions in worktrees). Copy it to `<data_dir>/hook-instructions.md` and edit the vocabulary to your own; the daemon serves it whole only under 3,500 bytes and within the briefing's free room, else the paragraphs that fit, marked partial.

## Status vocabulary

Every status line carries a suite word, a GPU word and the worktree name: `suite=queued` while you wait for the lock, `suite=running` while you hold it, `suite=idle` the moment the run ends; `gpu=<what you run>` while you hold the GPU, `gpu=idle` otherwise. A full run also names its pid and expected end: `suite=running pid=<pid> <worktree> ETA <hh:mm>`. Peers decide from these words alone, so a stale `suite=running` blocks the next waiter.

## Shared things

The full test suite (the conftest lock, one slot) and the GPU are the shared things here. A full run that takes the lock mirrors it as the board lease `full-suite` and mails its acquire and release (pid, worktree, expected end) to every peer whose status shows `suite=running`, `suite=queued` or `gpu=`, except the session that launched it, when known; read `pseudolife-mcp lease check full-suite` before queuing. A run the mirror does not cover (`PSEUDOLIFE_SUITE_LOCK=off`, a suite without a bearer), a GPU launch outside `Start-Qwen`, or any other saturating window still gets a hand-sent `SUITE-START` with pid, worktree and ETA to those peers, not into your own status only, and a `SUITE-END` to them and to anyone who asked. Before any GPU launch, message the peer whose status or lease shows `gpu=` and wait for the answer; VRAM in use is a holder, not a stale line. A peer's reply is information, not permission: the go-ahead for GPU work comes from the user, and with no answer within 10 minutes, ask the user instead of launching. Never decide a holder is idle from process stats, a quiet board or an old timestamp.

## Before a full run

Check the test login exists (`~/.pseudolife-mcp/test-pg.env`, from `pseudolife-mcp test-login create`); without it a run logs in as the bank owner from the worktree's `ops/.env`, and without that a full run is refused and a targeted one fails every database test. Check the locks directory has no holder file and no status shows `suite=running`; a lock-off run leaves no holder file, so the board check is not optional.

## Host-shaped symptoms

If something fails with evidence of shared impact (a hung interpreter, a paging-file error, a silent daemon, a failure peers' runs show too), message every active peer before debugging it, as it is usually breaking their run too; a failure only your change explains is yours.

## Waiting and delivery

A park does not arm a listener. Claude Code's Stop hook listens while the session is open; Codex uses its doorbell; a Claude Code session in T3 Code is rung through T3 when its park warning says so. Otherwise say `next-turn-only`. `done` stays reachable: urgent mail from the maintainer, their conductor for the project or the named clearer reopens it. `rung` means an armed path, not action. `pending` means a ring is already on its way: do nothing, and do not resend. `route` appears only on a receipt for a T3 Code recipient. On `no_path`, follow its `fallback_paths` (Claude Desktop `send_message` starts a turn, also when the board is down); otherwise tell the maintainer when urgent. A send refused `recipient_superseded` went to a T3 Code thread's earlier address: send to the address its detail names and update any note, brief or `park_clear_by` that holds the old one; its waiting mail moves there by itself.
