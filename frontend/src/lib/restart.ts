// What a setting that waits for a daemon restart needs from the reader: the
// settings that wait, and how THIS daemon is restarted. The Console cannot
// restart it, so the text names the step and, where one is known, the command.

import type { Knob, KnobGroup } from "./api/config";
import type { Health } from "./api/types";

/**
 * How the daemon runs, as far as GET /health says. Only a release image is
 * stamped `source: "release"`, so only that proves a container. A checkout
 * stamp is an image built from a checkout as a rule, but a daemon started
 * straight from a checkout can carry one too. A native daemon has no stamp.
 */
export type DaemonKind = "container" | "checkout" | "native" | "unknown";

export function daemonKind(health: Health | null | undefined): DaemonKind {
  if (!health) return "unknown";
  if (!health.build) return "native";
  const source = typeof health.build.source === "string" ? health.build.source.trim().toLowerCase() : "";
  if (source === "release") return "container";
  return source === "checkout" ? "checkout" : "unknown";
}

// Every compose file of this repository gives the daemon's container this name.
const DOCKER = "`docker restart pseudolife-mcp-daemon`";
const BY_HAND = "stop the daemon and start it again the way it was started";

/** The restart step as one sentence; the command sits between backticks. */
export function restartStep(health: Health | null | undefined): string {
  switch (daemonKind(health)) {
    case "container":
      return `On the daemon's host, run ${DOCKER}.`;
    case "native":
      return `On the daemon's host, ${BY_HAND}.`;
    default:
      return `On the daemon's host, run ${DOCKER} if it runs in Docker; otherwise ${BY_HAND}.`;
  }
}

/** A setting whose saved value waits for the next daemon start. */
export function pendingRestart(knob: Knob): boolean {
  return Object.hasOwn(knob, "saved");
}

/** Every setting that waits for the next daemon start, in the page's order. */
export function waitingForRestart(groups: KnobGroup[]): Knob[] {
  return groups.flatMap((g) => g.knobs.filter(pendingRestart));
}

const NAMED = 3;

/** Up to three names, then how many more. */
export function nameSome(names: string[]): string {
  const rest = names.length - NAMED;
  return names.slice(0, NAMED).join(", ") + (rest > 0 ? ` and ${rest} more` : "");
}

/** The page's one line about everything that waits, or "" when nothing does. */
export function waitingLine(waiting: Knob[], health: Health | null | undefined): string {
  if (!waiting.length) return "";
  const n = waiting.length === 1 ? "1 saved setting waits" : `${waiting.length} saved settings wait`;
  return `${n} for a daemon restart: ${nameSome(waiting.map((k) => k.label || k.path))}. ${restartStep(health)}`;
}
