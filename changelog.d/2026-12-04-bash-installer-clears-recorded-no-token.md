### Fixed (2026-12-04 — the bash installer can clear a recorded --no-token) [#1983]
- `ops/install.sh` (and `ops/install-native.sh`) take `--no-token=0`, the
  bash spelling of PowerShell's `-NoToken:$false`: it clears a `--no-token`
  an earlier run recorded in `ops/.env`, so the run mints a bearer token, and
  it is recorded, so later reruns mint too. Until now a recorded `--no-token`
  was replayed on every rerun and nothing on the command line cleared it, so
  a host that once installed with it could never pass the Rust daemon's
  bearer refusal, whose fix ("rerun without --no-token") the rerun ignored
  (#1983, #1950).
- The refusals and the board line that named that fix now name the clearing
  flag in both installers (`--no-token=0`, `-NoToken:$false`). `--no-token`
  together with `--no-token=0`, or `--no-token=<other value>`, is refused
  before anything changes, and so is the clear on a client-only install
  (`--no-token=0`, `-NoToken:$false`), whose daemon and its choices live on
  another machine.
