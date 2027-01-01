### Fixed (2027-01-01 — An install that cannot work says so before it downloads)

- The modes `claude-only` and `openai-only` need a service of the user's own
  (`systemd --user`) on Linux. Without one, a first install downloaded 3 GB,
  ran for four minutes and then ended with an extractor that does not run. The
  script `install.sh` now looks first and stops with what to do. With the bundled model as
  the fallback, and on a rerun, it goes on with a warning.
- The installers warn at the start when Claude Code does not look signed in and
  the extractor mode uses it.
- The command that starts the extractor's service by hand works as printed when
  a path holds a space.
- A first install no longer warns that Docker's storage could not be checked,
  right after the installer had checked it.
