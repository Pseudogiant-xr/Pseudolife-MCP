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

const KEY_FIRST = "If a new address has another key, or none, change the key first";
const KEPT = "a restart alone keeps the old one";
const STACK = "If a stack manager runs the daemon, redeploy the stack there instead, and change the key there first if the new address needs it.";
const CHECKOUT = "`ops/update.sh` or `ops/update.ps1`";

function reinstall(version: string | null | undefined): string {
  return `\`pseudolife-mcp update --reinstall --daemon-only --tag ${version || "<the running version>"}\``;
}

/**
 * The step while the daemon has a provider key. Key and address take effect
 * together, and a container started again keeps the environment it was created
 * with, a key among it. So this names one way only, the one that creates the
 * container anew: beside it, a plain restart would be the easier command and
 * the wrong one.
 */
function keyedStep(health: Health | null | undefined): string {
  switch (daemonKind(health)) {
    case "container":
      return `${KEY_FIRST}. Then recreate the daemon's container, because ${KEPT}: on its host, run ${reinstall(health?.version)}. ${STACK}`;
    case "checkout":
      return `${KEY_FIRST}. If the daemon runs in Docker, then recreate its container, because ${KEPT}: on its host, run ${CHECKOUT} from the checkout. ${STACK} Outside Docker, ${BY_HAND}.`;
    case "native":
      return `${KEY_FIRST}, where the daemon gets it: its environment or, for the extractor and its fallback, also its config file. Then, on the daemon's host, ${BY_HAND}.`;
    default:
      return `${KEY_FIRST}. If the daemon runs in Docker, then recreate its container, because ${KEPT}: on its host, run ${reinstall(health?.version)}, or ${CHECKOUT} from a checkout. ${STACK} Outside Docker, ${BY_HAND}.`;
  }
}

/**
 * The restart step; commands sit between backticks. While the daemon has a
 * provider key (`keySet`) it is the same one for every setting, also one that
 * has nothing to do with a provider: a new address may wait beside it, saved
 * from another page.
 */
export function restartStep(health: Health | null | undefined, keySet: boolean): string {
  return keySet ? keyedStep(health) : plainStep(health);
}

function plainStep(health: Health | null | undefined): string {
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
export function waitingLine(waiting: Knob[], health: Health | null | undefined, keySet: boolean): string {
  if (!waiting.length) return "";
  const n = waiting.length === 1 ? "1 saved setting waits" : `${waiting.length} saved settings wait`;
  return `${n} for a daemon restart: ${nameSome(waiting.map((k) => k.label || k.path))}. ${restartStep(health, keySet)}`;
}
