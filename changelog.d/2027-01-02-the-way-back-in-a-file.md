### Added (2027-01-02 — An update writes down the way back) [#2962]

- The commands that bring the previous server back were only on the terminal
  that ran the update. They are now also in a file on the server's computer,
  together with the command that restores the backup when the update changed
  how the bank is stored, in the order that works. `pseudolife-mcp update
  --check` and `pseudolife-mcp doctor` say where the file is, as long as it
  applies. A nightly run that finds nothing to do leaves it alone.
- Each update run also writes down what it did, how far it came and how it
  ended. The record holds no password, token or connection address, and an
  update never fails because it cannot write it.
