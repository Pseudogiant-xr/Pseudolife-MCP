### Fixed (2026-12-04 — a default install on a 4 GiB host is refused instead of crash-looping) [#1860]
- The installers (`ops/install.sh`, `ops/install.ps1`) read Docker's memory
  (`docker info`; under Docker Desktop its VM's memory) once the extractor
  mode is chosen, before anything is pulled or started. On a host of 4 GiB
  or less, an install that would take the default mode, `sidecar` (a bundled
  local model beside the daemon), because no mode was given is refused with
  what was read, what the sidecar needs, the modes that run no sidecar
  (`claude-only`, `openai-only`, `endpoint`) and `--extractor sidecar`
  (`-Extractor sidecar`) to install it anyway. Such an install used to exit
  0 and then crash-loop: the kernel killed the daemon and the model server
  in turn.
- A sidecar mode the user gave by flag, chose in the menu or recorded in an
  earlier run is not refused on such a host but warned about, so a host
  with swap or a lighter sidecar model, and a repair rerun, still install.
- Between 4 and 10 GiB a sidecar install goes on with a one-line note, and
  so does a daemon-only install below 4 GiB, because those sizes are not
  measured. A host whose memory Docker does not report is not checked.
- The install guide states the measured memory points for every host.
