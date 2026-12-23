### Fixed (2026-12-23 — Google Antigravity reaches your bank after an update, with nothing to edit) [#2510]

- `pseudolife-mcp update` completes an Antigravity entry that has only the two settings the provider guide used to show. It takes the address and token from the bank on this machine, or from your other clients when they all use the same bank.
- After the token of the bank on this machine changes, `update` or an installer rerun gives Antigravity the new one. Before, the rerun refused its own entry.
- An installer rerun that you give another bank's address moves the entry the installer wrote to that bank and shows both addresses. A rerun without an address leaves an entry of another bank as it is and says so.
- If Antigravity is the only app on a computer that uses a bank elsewhere, run the installer there once more, with the bank's address and a pairing code. The update of 0.31.0 does not know Antigravity.
- An entry you customised stays exactly as it is. When the update cannot tell which bank to use, it changes nothing and shows the one command that finishes the setup.
