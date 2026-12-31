// What "Run a dream now" tells the person. A dream can come back without an
// error and still have consolidated nothing: the service holds the cursor when
// the extractor (or the write) fails, and the per-memory retry can set aside
// every memory it pulled. Neither may read as "finished".

import type { DreamLastRun, DreamRunResult, DreamRunning, DreamStatus } from "./api/types";
import { fmtNum, fmtRelative, plural, words } from "./format";

export interface DreamOutcome {
  tone: "ok" | "warn" | "danger";
  message: string;
}

export function describeDreamRun(r: DreamRunResult, nowMs = Date.now()): DreamOutcome {
  if (r.error) return { tone: "danger", message: `The dream did not run: ${r.error}` };
  // Single flight: another dream holds it. Not a failure; its result shows
  // when it finishes. Older daemons send the bare code.
  if (r.skipped === "dream_in_progress") {
    const who = r.running ? ` ${startedBy(r.running, nowMs)}` : "";
    const where = r.running ? ` (${runningProgress(r.running)})` : "";
    return {
      tone: "warn",
      message: `A dream is already running${who ? `,${who}` : ""}${where}. Only one runs at a time, so this press did not start another; the running dream's result will show here when it finishes.`,
    };
  }
  if (r.skipped) return { tone: "warn", message: `The dream was skipped: ${words(r.skipped)}.` };
  const why = r.extractor_error?.error || words(r.extractor_error?.reason) || "";
  if (r.extractor_failed) {
    const what = r.hold_phase === "write" ? "writing its results to the database failed" : "the extractor failed";
    return {
      tone: "danger",
      message: `The dream was held because ${what}${why ? ` (${why})` : ""}. Nothing was consolidated. The backlog stays queued. You can retry after fixing the problem.`,
    };
  }
  const pulled = r.pulled ?? 0;
  if (!pulled) return { tone: "ok", message: "Nothing was waiting, so the dream pulled no memories." };
  if ((r.quarantined ?? 0) >= pulled) {
    return {
      tone: "warn",
      message: `The extractor failed on every memory the dream pulled${why ? ` (${why})` : ""}, so they were set aside to retry.`,
    };
  }
  const parts = [
    plural(pulled, "memory", "memories") + " pulled",
    r.claims !== undefined ? plural(r.claims, "claim") : "",
    r.inserted !== undefined ? `${fmtNum(r.inserted)} new` : "",
    r.confirmed !== undefined ? `${fmtNum(r.confirmed)} confirmed` : "",
    r.contested !== undefined ? `${fmtNum(r.contested)} contested` : "",
    r.superseded !== undefined ? `${fmtNum(r.superseded)} superseded` : "",
    r.relations !== undefined ? plural(r.relations, "edge") : "",
    r.lessons !== undefined ? plural(r.lessons, "lesson") : "",
    r.quarantined ? `${fmtNum(r.quarantined)} set aside to retry` : "",
  ].filter(Boolean);
  const by = r.extractor ? ` with the ${r.extractor} extractor` : "";
  return { tone: "ok", message: `The dream finished${by}: ${parts.join(", ")}.` };
}

/**
 * The daemon's stall notice (GET /api/dream/status `stall_line`), the line
 * the session-start hook shows: the daemon writes the whole sentence, remedy
 * included, so the Console only decides whether to show it. Anything but a
 * non-empty string reads as no notice.
 */
export function stallNotice(d: { stall_line?: unknown } | null | undefined): string | null {
  const n = d?.stall_line;
  if (typeof n !== "string") return null;
  const t = n.trim();
  return t ? t : null;
}

// ---- the dream in flight (dream status `running` / `last_run`) -------------

const TRIGGERS: Record<string, string> = {
  sweep: "the background sweep",
  session_end: "a session ending",
  rest: "the Console or the REST API",
  mcp: "an agent through memory_dream",
};

/** Who started a dream, as a sentence's subject. */
export function triggerText(trigger: string | null | undefined): string {
  return (trigger && TRIGGERS[trigger]) || (trigger ? words(trigger) : "an unknown caller");
}

/** "started by the background sweep 2 m ago" ("just now" under a minute). */
export function startedBy(r: Pick<DreamRunning, "trigger" | "started_at">, nowMs = Date.now()): string {
  const when = fmtRelative(r.started_at, nowMs);
  return `started by ${triggerText(r.trigger)}${when ? ` ${when}` : ""}`;
}

/**
 * Where a running dream is. The extractor answers for the whole batch in one
 * call, so no memory counter moves during "extract"; counts appear only where
 * the daemon really advances them.
 */
export function runningProgress(r: DreamRunning): string {
  const n = r.pulled ?? 0;
  const mems = (k: number) => plural(k, "memory", "memories");
  switch (r.phase) {
    case "pull":
      return "pulling the backlog";
    case "extract":
      return `extracting ${mems(n)}`;
    case "extract_each":
      return `extracting one at a time, ${fmtNum(r.extracted)} of ${mems(n)}`;
    case "write": {
      const claims = r.claims ? `, ${fmtNum(r.claims_done)} of ${plural(r.claims, "claim")} handled` : "";
      return `${fmtNum(r.done)} of ${mems(n)} done${claims}`;
    }
    case "events":
      return `extracting events from ${mems(n)}`;
    case "commit":
      return `committing ${mems(n)}`;
    case "follow_up":
      return n
        ? `${mems(n)} consolidated, running the follow-up stages`
        : "no new memories, running the follow-up stages";
    default:
      return words(r.phase);
  }
}

/** The hero line while a dream runs: "Dreaming now, started by ... 2 m ago: 12 of 40 memories done." */
export function describeRunning(r: DreamRunning, nowMs = Date.now()): string {
  return `Dreaming now, ${startedBy(r, nowMs)}: ${runningProgress(r)}.`;
}

/** How the last dream ended, once the Console saw it running. */
export function describeLastRun(l: DreamLastRun): DreamOutcome {
  const who = `The dream started by ${triggerText(l.trigger)}`;
  const cause = l.detail ? ` (${l.detail})` : "";
  switch (l.outcome) {
    case "finished": {
      const pulled = l.pulled ?? 0;
      if (!pulled) return { tone: "ok", message: `${who} finished; no new memories were waiting.` };
      // The per-memory retry can set aside every memory it pulled with no
      // error: not a success (describeDreamRun says the same).
      if ((l.quarantined ?? 0) >= pulled) {
        return {
          tone: "warn",
          message: `${who} ran, but the extractor failed on every memory it pulled, so they were set aside to retry.`,
        };
      }
      const parts = [
        plural(pulled, "memory", "memories") + " pulled",
        l.claims !== null && l.claims !== undefined ? plural(l.claims, "claim") : "",
        l.quarantined ? `${fmtNum(l.quarantined)} set aside to retry` : "",
      ].filter(Boolean);
      return { tone: "ok", message: `${who} finished: ${parts.join(", ")}.` };
    }
    case "held": {
      const what = l.hold_phase === "write" ? "writing its results to the database failed" : "the extractor failed";
      return {
        tone: "danger",
        message: `${who} was held because ${what}${cause}. Nothing was consolidated. The backlog stays queued. You can retry after fixing the problem.`,
      };
    }
    case "failed": {
      // An internal error's cause stays in the daemon log (detail is null).
      const tail = l.error === "internal_error" && !l.detail ? " The cause is in the daemon log." : "";
      return { tone: "danger", message: `${who} failed${l.error ? `: ${words(l.error)}` : ""}${cause}.${tail}` };
    }
    case "abandoned":
      // Only a daemon error (a panic mid-pass) ends a run without a result.
      return {
        tone: "warn",
        message: `${who} stopped unexpectedly. Check the daemon log for the cause and the backlog for memories still waiting.`,
      };
    default:
      return { tone: "warn", message: `${who} ended: ${words(l.outcome)}.` };
  }
}

/**
 * The hero headline's dream part, after the daemon, stall and tracking
 * checks: "consolidating" only while a dream really runs.
 */
export function dreamHeadline(dream: DreamStatus | undefined): string {
  if (dream?.running) return "Awake and dreaming now.";
  const backlog = dream?.backlog;
  if (backlog === undefined) return "Awake.";
  if (backlog === 0) return "Awake and up to date.";
  return dream?.would_fire ? "Awake, with a backlog ready for a dream." : "Awake, with memories waiting.";
}

/** The summary's backlog sentences (tracking failures are the caller's). */
export function dreamBacklogLines(dream: DreamStatus | undefined, nowMs = Date.now()): string[] {
  const s: string[] = [];
  if (dream?.running) s.push(describeRunning(dream.running, nowMs));
  const backlog = dream?.backlog;
  if (backlog === undefined) return s;
  if (backlog === 0) {
    if (!dream?.running) s.push("Every memory has been through a dream.");
    return s;
  }
  s.push(`${plural(backlog, "memory", "memories")} ${backlog === 1 ? "has" : "have"} arrived since the last dream.`);
  // While a dream runs it is consolidating them. "Ready" would read as idle.
  if (!dream?.running) {
    s.push(
      dream?.would_fire
        ? "The backlog is ready. Automatic retries may be paused."
        : "The next dream waits for a fuller batch or a longer idle spell.",
    );
  }
  return s;
}

// ---- watching a dream to its end -------------------------------------------

/** A dream the page is waiting on: its start (the run's `started_at`) and
 *  when the page began waiting (ms, the page's clock). */
export interface Watch {
  start: number;
  since: number;
}

/** How long a watch survives fresh answers that neither show the run nor
 *  report it ended (an answer already in flight, or a daemon restart). */
export const WATCH_GRACE_MS = 120_000;

/**
 * One overview answer applied to the watch. `at` is when the answer arrived
 * (ms); an answer from before the watch began says nothing about it. `ignore`
 * is a run the page's own POST already reported, never watched again.
 * Returns the next watch and, when the watched run ended, how it ended.
 */
export function watchStep(
  watch: Watch | null,
  dream: DreamStatus | undefined,
  at: number,
  ignore: number | null = null,
): { watch: Watch | null; outcome: DreamOutcome | null } {
  const running = dream?.running;
  const last = dream?.last_run;
  if (running && running.started_at !== ignore) {
    if (watch && watch.start === running.started_at) return { watch, outcome: null };
    // A new run; if the one watched ended in between, report it first.
    const ended = watch && last && last.started_at === watch.start ? describeLastRun(last) : null;
    return { watch: { start: running.started_at, since: at }, outcome: ended };
  }
  if (!watch) return { watch: null, outcome: null };
  if (last && last.started_at === watch.start) {
    return { watch: null, outcome: watch.start === ignore ? null : describeLastRun(last) };
  }
  if (at - watch.since < WATCH_GRACE_MS) return { watch, outcome: null };
  return { watch: null, outcome: null };
}

/** How often the Observatory re-reads the overview while it is visible: often
 *  while a dream runs or is watched, else enough to notice one starting. */
export function pollInterval(dream: DreamStatus | undefined, busy: boolean): number {
  return dream?.running || busy ? 10_000 : 30_000;
}

/** The Dream panel's state tag (stall and tracking failures come first). */
export function dreamStateTag(dream: DreamStatus): { tone: "ok" | "warn"; text: string } {
  if (dream.running) return { tone: "ok", text: "dreaming now" };
  if (dream.would_fire) return { tone: "warn", text: "backlog ready" };
  return { tone: "ok", text: "waiting" };
}
