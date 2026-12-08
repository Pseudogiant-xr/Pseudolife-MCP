// Which Pseudolife the Console is talking to, from GET /health: `version`
// (the crate version) and, when the daemon was built with a stamp,
// `build: {git_sha, dirty, built_at, source}`. A checkout-built daemon
// reports the last release's version, so only `source: "release"` is shown
// as a plain release; every other build is qualified so it cannot be
// misread as one.

export interface VersionLine {
  /** The short line the sidebar shows. */
  line: string;
  /** Why the line reads as it does, for the tooltip and screen readers. */
  detail: string;
}

// The image's build args default to the literal "unknown"; only a real
// commit id counts.
const SHA = /^[0-9a-f]{7,40}$/i;
// The length `git log --oneline` prints in this repository.
const SHORT_SHA = 9;

function record(v: unknown): Record<string, unknown> | null {
  return v !== null && typeof v === "object" && !Array.isArray(v) ? (v as Record<string, unknown>) : null;
}

/**
 * The version line for a /health answer, or null when there is nothing
 * trustworthy to show: no answer, an older daemon that sends no version, or
 * a daemon that stopped answering (`unreachable`), whose last answer may
 * predate an update.
 */
export function daemonVersion(health: unknown, unreachable = false): VersionLine | null {
  if (unreachable) return null;
  const h = record(health);
  const version = h?.version;
  if (typeof version !== "string" || version.trim() === "") return null;
  const v = version.trim();

  const build = record(h?.build);
  const rawSha = build?.git_sha;
  const sha = typeof rawSha === "string" && SHA.test(rawSha.trim()) ? rawSha.trim().slice(0, SHORT_SHA) : null;
  const dirty = sha !== null && build?.dirty === true;
  // Matched as the daemon matches it (session_hook.rs `checkout_built`).
  const source = typeof build?.source === "string" ? build.source.trim().toLowerCase().slice(0, 24) : "";

  const commit = sha ? `build ${sha}${dirty ? " (modified)" : ""}` : "commit unknown";
  const commitDetail = sha
    ? `commit ${sha}${dirty ? " with uncommitted changes" : ""}`
    : "an unrecorded commit";
  const notThatRelease = `so it is not necessarily release ${v}.`;

  if (source === "release") {
    return {
      line: `v${v}, ${commit}`,
      detail: `A release build of Pseudolife ${v}, ${commitDetail}.`,
    };
  }
  if (source === "checkout") {
    return {
      line: `checkout ${sha ? commit : `build, ${commit}`}, based on ${v}`,
      detail:
        `Built from a source checkout at ${commitDetail}. A checkout build reports ` +
        `the last release's version, ${notThatRelease}`,
    };
  }
  if (source !== "" && source !== "unknown") {
    return {
      line: `${source} ${sha ? commit : `build, ${commit}`}, reports ${v}`,
      detail: `A "${source}" build at ${commitDetail}, not a release build, ${notThatRelease}`,
    };
  }
  return {
    line: `reports ${v}, ${commit}`,
    detail:
      `This daemon reports version ${v} but not whether it is a release or a ` +
      `checkout build; it was built at ${commitDetail}.`,
  };
}

/**
 * Runs `fn` each time the page becomes visible again, so a Console left open
 * across an update shows the new build when the user comes back. Returns the
 * cleanup.
 */
export function onVisibleAgain(doc: Pick<Document, "visibilityState" | "addEventListener" | "removeEventListener">, fn: () => void): () => void {
  const handler = () => {
    if (doc.visibilityState === "visible") fn();
  };
  doc.addEventListener("visibilitychange", handler);
  return () => doc.removeEventListener("visibilitychange", handler);
}
