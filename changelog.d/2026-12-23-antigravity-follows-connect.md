### Fixed (2026-12-23 — Google Antigravity follows your bank to its new address)

- `pseudolife-mcp connect` and `pseudolife-mcp move` now bring Google
  Antigravity along with your other clients, so there is no file to edit by
  hand. The address and the token file in its entry change together, and a new
  token from pairing this machine again reaches it too. Restart Antigravity
  afterwards, as you do with the other clients. `--client antigravity` selects
  it alone.
- Your other clients are always moved first. If Antigravity's entry cannot
  follow, for example because the new bank does not accept its token, it stays
  complete on the old address and the command says what finishes it. Running
  the same `connect` again also finishes a run that was stopped half way.
- An entry you customised is left exactly as it is and named once, with what to
  set. Its token is not read or sent anywhere.
