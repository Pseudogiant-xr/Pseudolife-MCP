### Fixed (2026-12-15 — Remote client updates and Codex hook verification)
- On a client without a local daemon container, `update --clients-only` can find the daemon from the private Codex connection. An explicit daemon URL still wins.
- When a credential override conflicts with the saved Codex connection, `doctor` names the active setting and shows how to test the saved connection without changing your settings.
- Running an update inside T3 Code no longer lets the parent app replace the setup client's name during Codex version verification. Hook reapproval still requires consent and verified prior approval.
