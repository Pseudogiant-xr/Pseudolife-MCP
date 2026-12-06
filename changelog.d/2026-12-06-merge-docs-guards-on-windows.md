### Fixed (2026-12-06 — merge-docs passes its own doc guards on a Windows host)

- **`python ops/integrate.py merge-docs` no longer refuses a correct docs
  pull request on a Windows host.** The doc guards run with a reduced
  environment that dropped `PROCESSOR_ARCHITECTURE` and
  `PROCESSOR_ARCHITEW6432`. The PowerShell installer under test reads
  those to choose this host's build, so
  `test_a_registered_tunnel_service_refuses_before_anything_changes` failed
  under `merge-docs` alone. Any pull request touching
  `docs/guide/tunnels.md` was refused there although its hosted checks
  passed. The guard environment now keeps those two variables, which carry
  no credential. Every other variable the reduced environment drops
  stays out, the operator's tokens included.
