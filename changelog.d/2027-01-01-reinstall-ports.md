### Fixed (2027-01-01 — Reinstalling just after Docker shuts down) [#2883]
- The installer now waits up to 70 seconds for ports 8765 and 5433 to become
  available when closed connections linger, including on Windows with mirrored
  WSL networking. A listening service still stops the installation straight away.
