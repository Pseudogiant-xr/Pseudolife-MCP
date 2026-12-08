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
// A build source other than release or checkout is named only after the
// "reports <version>" qualifier, and only when it is a plain word: letter-led,
// not "v" plus a digit, not "release..." (so `--build-arg BUILD_SOURCE=v0.28.1`
// or "release-1" is never shown as if it were a version or a release).
const SOURCE = /^[a-z][a-z0-9._-]{0,23}$/;
const VERSION_LIKE = /^(v\d|release)/;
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
  const source = typeof build?.source === "string" ? build.source.trim().toLowerCase() : "";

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
  if (SOURCE.test(source) && !VERSION_LIKE.test(source) && source !== "unknown") {
    return {
      line: `reports ${v}, ${source} ${sha ? commit : `build, ${commit}`}`,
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

// Long enough to fold the visibilitychange/focus pair of one return into one
// /health request, short enough that a real second return still rechecks (a
// design bound, not a measurement).
const RETURN_DEDUPE_MS = 1000;

type Listenable = Pick<EventTarget, "addEventListener" | "removeEventListener">;

/**
 * Runs `fn` each time the user comes back to the Console: its tab becomes
 * visible again, or its window regains focus (a window left on screen beside
 * a terminal never goes hidden). A Console left open across an update then
 * shows the new build. Returns the cleanup.
 */
export function onReturn(doc: Listenable & Pick<Document, "visibilityState">, win: Listenable, fn: () => void): () => void {
  // Coming back to a tab fires visibilitychange and then focus: one recheck.
  let last = -Infinity;
  const once = () => {
    const now = Date.now();
    if (now - last < RETURN_DEDUPE_MS) return;
    last = now;
    fn();
  };
  const visible = () => {
    if (doc.visibilityState === "visible") once();
  };
  doc.addEventListener("visibilitychange", visible);
  win.addEventListener("focus", once);
  return () => {
    doc.removeEventListener("visibilitychange", visible);
    win.removeEventListener("focus", once);
  };
}
