### Performance (2026-12-24 — recall and `memory_graph` hold up other sessions for a shorter time)

- `memory_recall`, the Console's recall view and `memory_graph` for one entity read the graph of entities and links several times per call, and other sessions cannot save while they do. Each read now takes much less time on a bank with many entities and links. The answers, and the moments at which the graph is read, are the same.
