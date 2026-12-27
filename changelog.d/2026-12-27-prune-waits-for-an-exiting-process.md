### Fixed (2026-12-27 — Old client copies are removed on a busy Linux machine too)

- **An update no longer keeps old runtimes because some other program was just
  exiting.** On a busy Linux machine the client could report "a live process
  image is unreadable; no runtime was removed" although nothing was wrong. It
  now looks again for up to half a second. A process that still cannot be read
  after that keeps every old runtime, as before.
