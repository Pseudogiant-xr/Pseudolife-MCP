### Fixed (2027-01-02 — The installer's end names a missing daily backup)

- An install whose daily backup could not be set up, for example on a Linux
  computer without a per-user systemd, ended with "Done." and exit status 0.
  The end now lists it with the next steps, and the exit status is 5, as for
  every other part that still needs you. A daily backup that you switched off
  is not listed.
- The installer, `update` and `doctor` called a daily backup on Linux missing
  when they ran in a login that cannot reach your systemd, as after `su` or
  `sudo`, although its timer was running. They now say that it could not be
  checked, and the installer counts it as open only when there is no good
  backup from the last day.
- Where the service that asks Claude or Codex for facts does not start, the
  end now says to sign in to that app if it is signed out. It named only
  "the reported error", and a warning blamed systemd.
