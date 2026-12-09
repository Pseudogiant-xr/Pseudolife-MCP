import { describe, expect, it } from "vitest";
import type { DreamRunning, DreamStatus } from "./api/types";
import {
  describeDreamRun,
  describeLastRun,
  dreamBacklogLines,
  dreamHeadline,
  dreamStateTag,
  runningProgress,
  stallNotice,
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
  claims_written: 9,
  ...over,
});

describe("the dream in flight", () => {
  const due: DreamStatus = { backlog: 1, would_fire: true, running: null };

  it("never says consolidating without a running dream", () => {
    expect(dreamHeadline(due)).not.toMatch(/consolidat|dreaming/i);
    expect(dreamHeadline(due)).toBe("Awake, with a dream due.");
    expect(dreamBacklogLines(due, NOW).join(" ")).toContain("A dream is due on the next sweep.");
    expect(dreamStateTag(due).text).toBe("due on the next sweep");
    // An older daemon sends no running field at all: the same answer.
    expect(dreamHeadline({ backlog: 1, would_fire: true })).toBe("Awake, with a dream due.");
  });

  it("says a dream is running, who started it, when and how far it got", () => {
    const d: DreamStatus = { backlog: 41, would_fire: true, running: run() };
    expect(dreamHeadline(d)).toBe("Awake and dreaming now.");
    const lines = dreamBacklogLines(d, NOW).join(" ");
    expect(lines).toContain("Dreaming now, started by the background sweep 2 m ago: 12 of 40 memories done, 9 of 30 claims written.");
    expect(lines).not.toContain("due on the next sweep");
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
      "A dream is already running, started by an agent through memory_dream 2 m ago (extracting 40 memories). Only one runs at a time; its result will show here when it finishes.",
    );
    expect(o.message).not.toMatch(/skipped|failed/i);
    // An older daemon's bare code still reads as running, not as a failure.
    const bare = describeDreamRun({ skipped: "dream_in_progress" }, NOW);
    expect(bare.tone).toBe("warn");
    expect(bare.message).toContain("already running");
  });

  it("reports how the watched dream ended", () => {
    const base = { trigger: "sweep", started_at: 1, finished_at: 2, pulled: 4, claims: 7, quarantined: 0, hold_phase: null, error: null };
    expect(describeLastRun({ ...base, outcome: "finished" })).toEqual({
      tone: "ok",
      message: "The dream started by the background sweep finished: 4 memories pulled, 7 claims.",
    });
    expect(describeLastRun({ ...base, outcome: "held", hold_phase: "extract" }).tone).toBe("danger");
    expect(describeLastRun({ ...base, outcome: "failed", error: "internal_error" }).message).toContain("failed: internal error");
    expect(describeLastRun({ ...base, outcome: "abandoned" }).tone).toBe("warn");
  });
});
