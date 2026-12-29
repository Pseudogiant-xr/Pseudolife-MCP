### Changed (2026-12-29 — The installer asks Docker which address is this computer's bank)

- Before the installer gives an app this computer's own login, it asks Docker whether the address in the settings is one at which the daemon's container is published. `localhost`, any address of this computer that the container is published at, and the one that `pseudolife-mcp expose` set up count too. A first install does not have to wait until the daemon answers.
- For any other address the installer leaves the app as it is and says why, with the next step: the address of this computer's bank, or, for a bank on another computer, `--client-only --client <app> --daemon-url <address> --pairing-code <code>` with a code from `pseudolife-mcp invite <name>` there. For Antigravity it names the steps in `docs/guide/providers.md`.
- If Docker works on another computer or through a TCP address (`DOCKER_HOST=tcp://...`), or the program that `PSEUDOLIFE_DOCKER` names has no `docker context inspect`, Docker cannot say where the container is published, and the same line comes.
- `--client-only` works as before.
- The installer waits for the daemon at the address Docker publishes. An installation on another port than 8765 ended with "daemon not healthy yet" although its daemon was healthy.
