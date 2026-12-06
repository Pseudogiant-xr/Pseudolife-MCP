# docs/

Three kinds of content live here. **`guide/` is user-facing documentation** —
the deep material behind the top-level [README](../README.md) (which stays
the short front door). `dev/`, `atlas/`, `i18n/` and `evidence/` are
maintained reference material. Everything else is internal
design history.

| Directory | What's in it |
|---|---|
| `guide/` | **User-facing guides**: [install and move](guide/install-and-move.md), [configuration](guide/configuration.md), [providers](guide/providers.md), [retrieval](guide/retrieval.md), [dreaming](guide/dreaming.md), [episodes & sessions](guide/episodes.md), [the memory model](guide/memory-model.md), [benchmarks](guide/benchmarks.md), [comparison](guide/comparison.md), [security posture](guide/security-posture.md), [sharing one bank across machines](guide/remote-bank.md), [agent isolation](guide/agent-isolation.md), [coordination recovery](guide/coordination-recovery.md), [Secure MCP Tunnels (retired)](guide/tunnels.md) |
| `dev/` | Contributor procedures the project conventions point to (merge batches, dev machines, the CI budget, install UX, the glossary) |
| `atlas/` | The System Atlas: a hand-curated architecture map of the codebase (`atlas.json` and its viewer) |
| `i18n/` | The translated README front doors and the English source they are synced from |
| `evidence/` | Committed evidence receipts that the Rust port's records cite |
| `specs/` | Design documents for shipped features (problem → decision → shape) |
| `plans/` | Implementation plans derived from those specs |
| `runbooks/` | Operational procedures for the live deployment |
| `superpowers/` | Older specs/plans written under a plan-review workflow of that name — same kind of content as `specs/` + `plans/`, kept where their inbound links expect them |
| `images/` | README assets |

Top-level files are point-in-time investigation reports (e.g. the neural-memory
investigation that led to the v0.5 cosine spine). They describe the state of
the project *when written* and are kept for the paper trail, not maintained.
The `guide/` pages, by contrast, **are** maintained — they're part of the
release docs-currency pass alongside the README.
