### Changed (2026-12-28 — The Console's maintainer pages serve the bank owner's logins)

- **Signed messages and their replies, passkeys, key changes and the giving or
  taking of roles are for the owner's logins only:** a Console session, a
  passkey or the token of any of your own clients that has Board access, as
  before. Someone you invited with `--someone-else`, or listed in
  `coordination.not_owner_principals`, keeps their own mail, and the Console
  tells them that these pages belong to the bank owner. So does
  `pseudolife-mcp doctor` for a login with Board access.
