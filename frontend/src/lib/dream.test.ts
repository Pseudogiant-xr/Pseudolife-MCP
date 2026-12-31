import { describe, expect, it } from "vitest";
import type { DreamRunning, DreamStatus } from "./api/types";
import {
  describeDreamRun,
  describeLastRun,
  dreamBacklogLines,
  dreamHeadline,
  dreamStateTag,
  pollInterval,
  runningProgress,
  stallNotice,
  WATCH_GRACE_MS,
  watchStep,
} from "./dream";
import { splitBackticks } from "./insight";

// Shapes from service_dream.dream_run: _held() returns no error and no
// skipped, only extractor_failed with the phase and the extractor's error.
describe("describeDreamRun", () => {
  it("reports a held dream as held, never as finished", () => {
    const o = describeDreamRun({
      pulled: 12,
      claims: 0,
      inserted: 0,
      extractor_failed: true,
      hold_phase: "extract",
      extractor_error: { reason: "auth_expired", error: "CLI login expired" },
    });
    expect(o.tone).toBe("danger");
    expect(o.message).toContain("held");
    expect(o.message).toContain("CLI login expired");
    expect(o.message).not.toContain("next sweep");
    expect(o.message).not.toContain("finished");
  });

  it("names the database for a write-phase hold", () => {
    const o = describeDreamRun({ pulled: 3, extractor_failed: true, hold_phase: "write" });
    expect(o.tone).toBe("danger");
    expect(o.message).toContain("database");
  });

  it("warns when every pulled memory was set aside", () => {
    const o = describeDreamRun({ pulled: 1, claims: 0, quarantined: 1 });
    expect(o.tone).toBe("warn");
    expect(o.message).not.toContain("finished");
  });

  it("summarises a real run, edges and lessons included", () => {
    const o = describeDreamRun({ pulled: 2, claims: 5, inserted: 3, superseded: 1, relations: 4, lessons: 1, extractor: "primary" });
    expect(o.tone).toBe("ok");
    expect(o.message).toBe(
      "The dream finished with the primary extractor: 2 memories pulled, 5 claims, 3 new, 1 superseded, 4 edges, 1 lesson.",
    );
  });

  it("keeps error, skipped and empty answers distinct", () => {
    expect(describeDreamRun({ error: "dream_in_progress" }).tone).toBe("danger");
    expect(describeDreamRun({ skipped: "already_running" }).message).toContain("already running");
    expect(describeDreamRun({ pulled: 0 }).message).toContain("Nothing was waiting");
  });
});

// GET /api/dream/status and /api/overview's dream block carry stall_line:
// the daemon's rendered line while dreams are stalled, else null.
describe("stallNotice", () => {
  const NOTICE =
    "Pseudolife-MCP: dreams stalled since 2026-10-27 03:01+11:00 (login_expired): the Claude Code CLI is signed out on the machine running the Pseudolife daemon; sign it in there as svc: run `claude`, then `/login`.";

  it("shows the daemon's notice verbatim", () => {
    expect(stallNotice({ stall_line: NOTICE })).toBe(NOTICE);
  });

  it("shows nothing for a null, missing, blank or non-string notice", () => {
    expect(stallNotice({ stall_line: null })).toBeNull();
    expect(stallNotice({})).toBeNull();
    expect(stallNotice(undefined)).toBeNull();
    expect(stallNotice(null)).toBeNull();
    expect(stallNotice({ stall_line: "" })).toBeNull();
    expect(stallNotice({ stall_line: "   " })).toBeNull();
    expect(stallNotice({ stall_line: 42 })).toBeNull();
  });

  it("renders the notice's backticked commands as inline code", () => {
    const code = splitBackticks(stallNotice({ stall_line: NOTICE })).filter((s) => s.code);
    expect(code.map((s) => s.text)).toEqual(["claude", "/login"]);
  });
});

// The dream status's `running` (null when idle) and `last_run`, and the skip
// reply that names the running dream (issue #2240).
const NOW = 1_800_000_000_000; // ms
const run = (over: Partial<DreamRunning> = {}): DreamRunning => ({
  trigger: "sweep",
  started_at: NOW / 1000 - 120,
  phase: "write",
  pulled: 40,
  extracted: 40,
  done: 12,
  claims: 30,
  claims_done: 9,
  ...over,
});

describe("the dream in flight", () => {
  const due: DreamStatus = { backlog: 1, would_fire: true, running: null };

  it("never says consolidating without a running dream", () => {
    expect(dreamHeadline(due)).not.toMatch(/consolidat|dreaming/i);
    expect(dreamHeadline(due)).toBe("Awake, with a backlog ready for a dream.");
    expect(dreamBacklogLines(due, NOW).join(" ")).toContain("The backlog is ready. Automatic retries may be paused.");
    expect(dreamStateTag(due).text).toBe("backlog ready");
    // An older daemon sends no running field at all: the same answer.
    expect(dreamHeadline({ backlog: 1, would_fire: true })).toBe("Awake, with a backlog ready for a dream.");
  });

  it("says a dream is running, who started it, when and how far it got", () => {
    const d: DreamStatus = { backlog: 41, would_fire: true, running: run() };
    expect(dreamHeadline(d)).toBe("Awake and dreaming now.");
    const lines = dreamBacklogLines(d, NOW).join(" ");
    expect(lines).toContain("Dreaming now, started by the background sweep 2 m ago: 12 of 40 memories done, 9 of 30 claims handled.");
    expect(lines).not.toContain("The backlog is ready.");
    expect(dreamStateTag(d)).toEqual({ tone: "ok", text: "dreaming now" });
  });

  it("idle with a backlog that is not yet due says it waits", () => {
    const d: DreamStatus = { backlog: 3, would_fire: false, running: null };
    expect(dreamHeadline(d)).toBe("Awake, with memories waiting.");
    expect(dreamBacklogLines(d, NOW).join(" ")).toContain("waits for a fuller batch");
    expect(dreamStateTag(d).text).toBe("waiting");
    expect(dreamHeadline({ backlog: 0, running: null })).toBe("Awake and up to date.");
  });

  it("shows the phase where no memory counter moves", () => {
    expect(runningProgress(run({ phase: "pull", pulled: null }))).toBe("pulling the backlog");
    expect(runningProgress(run({ phase: "extract", pulled: 1 }))).toBe("extracting 1 memory");
    expect(runningProgress(run({ phase: "extract_each", extracted: 3 }))).toBe("extracting one at a time, 3 of 40 memories");
    expect(runningProgress(run({ phase: "follow_up", pulled: 0 }))).toBe("no new memories, running the follow-up stages");
    expect(runningProgress(run({ phase: "write", claims: 0 }))).toBe("12 of 40 memories done");
  });

  it("turns the skip into a plain warning naming the running dream", () => {
    const o = describeDreamRun(
      { skipped: "dream_in_progress", pulled: 0, claims: 0, running: run({ trigger: "mcp", phase: "extract" }) },
      NOW,
    );
    expect(o.tone).toBe("warn");
    expect(o.message).toBe(
      "A dream is already running, started by an agent through memory_dream 2 m ago (extracting 40 memories). Only one runs at a time, so this press did not start another; the running dream's result will show here when it finishes.",
    );
    expect(o.message).not.toMatch(/skipped|failed/i);
    // An older daemon's bare code still reads as running, not as a failure.
    const bare = describeDreamRun({ skipped: "dream_in_progress" }, NOW);
    expect(bare.tone).toBe("warn");
    expect(bare.message).toContain("already running");
  });

  it("reports how the watched dream ended", () => {
    const base = {
      trigger: "sweep",
      started_at: 1,
      finished_at: 2,
      pulled: 4,
      claims: 7,
      quarantined: 0,
      hold_phase: null,
      error: null,
      detail: null,
    };
    expect(describeLastRun({ ...base, outcome: "finished" })).toEqual({
      tone: "ok",
      message: "The dream started by the background sweep finished: 4 memories pulled, 7 claims.",
    });
    // A hold or failure names its cause, and the next step.
    const held = describeLastRun({ ...base, outcome: "held", hold_phase: "extract", detail: "HTTP 500" });
    expect(held.tone).toBe("danger");
    expect(held.message).toContain("the extractor failed (HTTP 500)");
    expect(held.message).not.toContain("next sweep");
    const failed = describeLastRun({ ...base, outcome: "failed", error: "dream_disabled", detail: "dreaming is off" });
    expect(failed.message).toContain("failed: dream disabled (dreaming is off)");
    const internal = describeLastRun({ ...base, outcome: "failed", error: "internal_error" });
    expect(internal.message).toContain("failed: internal error");
    expect(internal.message).toContain("daemon log");
    // Only a daemon error abandons a run: say so, not "cancelled".
    const abandoned = describeLastRun({ ...base, outcome: "abandoned" });
    expect(abandoned.tone).toBe("warn");
    expect(abandoned.message).toContain("daemon log");
    expect(abandoned.message).not.toMatch(/cancel/);
    // Every pulled memory set aside: not a success, as describeDreamRun says.
    const aside = describeLastRun({ ...base, outcome: "finished", pulled: 1, claims: 0, quarantined: 1 });
    expect(aside.tone).toBe("warn");
    expect(aside.message).not.toContain("finished");
  });
});

describe("watching a dream to its end", () => {
  const start = NOW / 1000 - 120;
  const last = (started_at: number) => ({
    trigger: "sweep", started_at, finished_at: started_at + 60, outcome: "finished",
    pulled: 4, claims: 7, quarantined: 0, hold_phase: null, error: null,
  });
  const idle: DreamStatus = { backlog: 1, would_fire: true, running: null, last_run: null };

  it("keeps a raced-into dream across a stale answer, then reports how it ended", () => {
    // The press got the skip at NOW; the overview still holds an idle answer.
    let w = { start, since: NOW };
    let step = watchStep(w, idle, NOW - 5_000);
    expect(step).toEqual({ watch: w, outcome: null });
    // An answer arriving after the skip but before the run ended reads idle too.
    step = watchStep(w, idle, NOW + 1_000);
    expect(step.watch).toEqual(w);
    // The run finished before any answer saw it running.
    step = watchStep(w, { ...idle, last_run: last(start) }, NOW + 10_000);
    expect(step.watch).toBeNull();
    expect(step.outcome?.message).toBe("The dream started by the background sweep finished: 4 memories pulled, 7 claims.");
  });

  it("notices a dream that starts while the page sits idle", () => {
    let step = watchStep(null, idle, NOW);
    expect(step).toEqual({ watch: null, outcome: null });
    step = watchStep(null, { ...idle, running: run({ started_at: start }) }, NOW + 30_000);
    expect(step.watch).toEqual({ start, since: NOW + 30_000 });
    step = watchStep(step.watch, { ...idle, last_run: last(start) }, NOW + 40_000);
    expect(step.outcome?.tone).toBe("ok");
    expect(pollInterval(idle, false)).toBe(30_000);
    expect(pollInterval({ ...idle, running: run() }, false)).toBe(10_000);
    expect(pollInterval(idle, true)).toBe(10_000);
  });

  it("never re-reports the page's own run, and gives up on a run that vanished", () => {
    const step = watchStep(null, { ...idle, running: run({ started_at: start }) }, NOW, start);
    expect(step.watch).toBeNull();
    expect(watchStep({ start, since: NOW }, { ...idle, last_run: last(start) }, NOW + 1, start).outcome).toBeNull();
    // A daemon restart forgets the run: fresh answers past the grace drop it quietly.
    const w = { start, since: NOW };
    expect(watchStep(w, idle, NOW + WATCH_GRACE_MS - 1).watch).toEqual(w);
    expect(watchStep(w, idle, NOW + WATCH_GRACE_MS)).toEqual({ watch: null, outcome: null });
  });

  it("reports a watched run that ended before the next one started", () => {
    const next = start + 300;
    const step = watchStep({ start, since: NOW }, { ...idle, running: run({ started_at: next }), last_run: last(start) }, NOW + 10_000);
    expect(step.watch).toEqual({ start: next, since: NOW + 10_000 });
    expect(step.outcome?.tone).toBe("ok");
  });
});
