### Fixed (2027-01-01 — Dreams work beside a proxy setting)

- With a proxy in the memory daemon's environment (`HTTP_PROXY`, `HTTPS_PROXY`
  or `ALL_PROXY`; Docker can put one into every container), the daemon asked for
  the model server on your own computer through that proxy, which cannot reach
  it. Dreams failed until `NO_PROXY` named the server. The daemon now asks a
  server at `127.0.0.1`, `localhost` or `host.docker.internal`, or the bundled
  `pseudolife-extractor`, directly. There is nothing to set. The review judges,
  the dream status and `doctor`'s check of the model server do the same.
- A model server at any other address is asked by the proxy settings as before.
- The installer's check of a model server on this computer uses no proxy either.
- A dream fallback whose name does not exist is now reported also beside a proxy
  setting, when the daemon asks that name directly: `host.docker.internal`,
  `pseudolife-extractor` or a name that `NO_PROXY` excludes.
