### Fixed (2026-12-28 — the PowerShell installer knows a host whose name has a dot)

- On a Linux host with a dot in its name, such as `bank.example.com`,
  `ops/install.ps1` checks Docker's free disk like `ops/install.sh`. Before,
  it took that host for another machine, only said how much disk it needs and
  went on, so a first install could still fill the disk (#2732).
