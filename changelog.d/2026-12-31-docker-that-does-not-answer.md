### Fixed (2026-12-31 — A Docker that does not answer is told as that) [#2764] [#2766]

- When Docker was installed but could not be reached (not started, no
  permission, a context that is gone), several commands read its words as "this
  computer has no Pseudolife container". `maintainer setup`, `invite`, `lease`,
  `telemetry report`, `board-audit`, `restore` and the installers could then
  name the wrong cause, or go on as if nothing were installed. They now say
  that Docker did not answer and what to do; `maintainer`, `invite` and
  `restore` do so also where an old lite folder is left on the computer.
  Only Docker's own "no such container" counts as none. These commands, but not
  the installers, quote the start of Docker's own message, such as "permission
  denied".
- `invite` no longer calls the server's image too old when the container went
  away while it asked.
- `pseudolife-mcp update` on a computer whose apps reach the memory server at
  `127.0.0.1` updated the apps and said nothing about the server when the
  Docker in use has no container of it. It now adds one line: the server was
  not updated, and how to update it, in another Docker on this computer or on
  another computer behind a tunnel. The apps are updated as before.
