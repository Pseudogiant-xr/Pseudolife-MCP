### Changed (2027-01-01 — An agent's install asks you first, and the installer says plainly what is missing)

- A first install that runs without a terminal and without a choice, as an agent
  often starts it, no longer takes the defaults. It changes nothing, prints the
  questions for you with the flag, disk, memory and privacy of each answer, and
  exits with status 2. `--yes` (`-Yes`), an `--extractor` (`-Extractor`),
  `PSEUDOLIFE_UNATTENDED=1`, a client-only install and a rerun go through as
  before.
- The installer ends with one list: the apps that are set up, then "Done." or what
  still needs you. It used to print "Done." after warnings on another stream,
  also when Codex had no hooks or the daemon could not reach the chosen model.
  Where Codex hooks are missing, the line says what `--codex-hook-trust yes`
  allows and that you decide.
- The exit status says the same: 0 everything is set up, 5 one or more points
  need you, 2 refused and nothing was changed, 1 failed after something may
  have changed. Warnings,
  detected apps and Codex hooks that await approval used to end with 0, and a
  refusal with 1, so a script that checks for 0 or 1 needs a look.
- An agent's rerun on the bank's computer keeps your recorded choices. Claude
  Code hands the address that the installer wrote into its settings on to what
  it runs, and the installer took that for a new choice and went back to the
  defaults, the local model among them.
