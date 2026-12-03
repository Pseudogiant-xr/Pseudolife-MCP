### Fixed (2026-12-04 — a sidecar install on a 4 GiB host is refused instead of crash-looping) [#1860]
- The installers (`ops/install.sh`, `ops/install.ps1`) read Docker's memory
  (`docker info`; under Docker Desktop its VM's memory) once the extractor
  mode is chosen, before anything is pulled or started. A mode that runs the
  bundled sidecar model (`sidecar`, the default, or a `-fallback` mode) on a
  host of 4 GiB or less is refused with what was read, what the sidecar
  needs and the modes that run no sidecar (`claude-only`, `openai-only`,
  `endpoint`). Such an install used to exit 0 and then crash-loop: the
  kernel killed the daemon and the model server in turn.
- Between 4 and 10 GiB a sidecar install goes on with a one-line note, and
  so does a daemon-only install below 4 GiB, because those sizes are not
  measured. A host whose memory Docker does not report is not checked.
- The install guide states the measured memory points for every host.
