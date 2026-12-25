### Fixed (2026-12-24 — a checkout made under a strict umask no longer deploys a Console that answers 500) [#2548]

- A daemon image built from a checkout took over the file modes of that checkout. After an update under `umask 077` the daemon could not read its own Console and hook files: `/ui/` answered HTTP 500 while the update reported the daemon as healthy. The image now sets the modes itself, whatever the checkout's are.
