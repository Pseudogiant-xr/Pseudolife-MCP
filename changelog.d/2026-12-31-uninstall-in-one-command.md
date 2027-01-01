### Added (2026-12-31 — Remove Pseudolife with one command) [#2641]
- `pseudolife-mcp uninstall` removes Pseudolife from a computer that uses a bank elsewhere: its entries in your apps, its background jobs, its logins and the program itself. It shows what goes and what stays, then asks once. Your own settings stay as they are, and an entry that you changed is kept and named.
- On the computer that runs the bank, `pseudolife-mcp uninstall --clients-only` does the same and leaves everything in Docker as it is.
