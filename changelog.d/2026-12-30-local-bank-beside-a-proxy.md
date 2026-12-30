### Fixed (2026-12-30 — Memory on this computer works beside a proxy setting)

- On a computer whose environment names a proxy (`HTTP_PROXY`, `HTTPS_PROXY`
  or `ALL_PROXY`), the client asked for the memory daemon at `127.0.0.1` or
  `localhost` through that proxy, which cannot reach it. Memory and the board
  did not work, pairing ended with an error and `doctor` reported a fault,
  until the user set `NO_PROXY`.
  The client, the installers and the restore scripts now ask a daemon on this
  computer directly. There is nothing to set.
- A daemon at any other address, and every download, uses the proxy as before.
- A health check of a daemon on this computer no longer follows a redirect to
  another computer. `doctor` and `connect` report such a daemon as not
  answering instead of healthy.
- `doctor` no longer advises `NO_PROXY` for a daemon on this computer.
