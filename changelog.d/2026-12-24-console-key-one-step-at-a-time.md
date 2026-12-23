### Changed (2026-12-24 — making, answering for and replacing a Console key takes one obvious step at a time) [#2554]

- **Settings, Your passkeys, shows only the next step** and moves on by itself:
  the command to run, "Use Windows Hello" (or Touch ID, or this device), "answer
  y in the terminal", "Your key works". No installation to choose, no port,
  container name or prefix to fill in, no Refresh. A phone or a security key is
  the second choice, and the key's name is filled in.
- **`pseudolife-mcp maintainer setup` goes on wherever things were left.** It
  finds the daemon's container and port, prints one link that signs the browser
  in and opens the page with the code in it, waits, shows the name, time and ID
  of the key that arrives and asks "Is this yours?". `y` uses the key, `n`
  removes it and prints a new link, Enter asks again. Ctrl-C or a closed
  terminal now leaves the key waiting; before, Ctrl-C removed it.
- **A key that waits for your answer is named** by the page, by `maintainer
  setup --check` (exit 1, as before), by `pseudolife-mcp update` and by the
  installers. Before, `--check` said "not set up" and the key could wait
  unnoticed.
- **A way back from a lost key:** "I lost my key" on the page and "Lost your
  key, or never made one?" in the sign-in dialog show `pseudolife-mcp maintainer
  setup --replace`, which asks once, removes the old key and prints a link that
  signs you in again and makes the new one. Every browser the old key signed in
  is signed out within seconds. With several keys it asks which.
- **Signing in asks for this device first**, and says what else works on a
  device that has no key.
- **The first key still needs both** a one-time code from the daemon's computer
  and the owner's yes there. The API returns no code and accepts no key.
- `GET /api/maintainer` tells for each key whom it signs in as
  (`signs_in_as`), so the page can say when a key signs Board messages only.
- The page no longer removes a key by its own signature; `--replace` does it.
  `POST /api/maintainer/revoke` is unchanged.
