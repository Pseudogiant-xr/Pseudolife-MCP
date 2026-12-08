// Which Pseudolife the Console is talking to, from GET /health: `version`
// (the crate version) and, when the daemon was built with a stamp,
// `build: {git_sha, dirty, built_at, source}`. A checkout-built daemon
// reports the last release's version, so only `source: "release"` is shown
// as a plain release; every other build is qualified so it cannot be
// misread as one.

export interface VersionLine {
  /** The short line the sidebar shows. */
  line: string;
  /** The same in full, for the tooltip and screen readers. */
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
  const source = typeof build?.source === "string" ? build.source : null;

  const commit = sha ? `build ${sha}${dirty ? " (modified)" : ""}` : "build unknown";
  const commitDetail = sha
    ? `commit ${sha}${dirty ? " with uncommitted changes" : ""}`
    : "an unrecorded commit";

  if (source === "release") {
    return {
      line: `v${v}, ${commit}`,
      detail: `A release build of Pseudolife ${v}, ${commitDetail}.`,
    };
  }
  if (source === "checkout") {
    return {
      line: `checkout ${commit}, based on ${v}`,
      detail:
        `Built from a source checkout at ${commitDetail}. A checkout build reports ` +
        `the last release's version (${v}), so it is not necessarily that release.`,
    };
  }
  return {
    line: `reports ${v}, ${commit}`,
    detail:
      `This daemon reports version ${v} but not whether it is a release or a ` +
      `checkout build; its build is ${commitDetail}.`,
  };
}
