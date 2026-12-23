import { describe, expect, it } from "vitest";
import type { KnobGroup } from "./api/config";
import type { Health } from "./api/types";
import { daemonKind, restartStep, waitingForRestart, waitingLine } from "./restart";

const health = (extra: Partial<Health> = {}): Health => ({ status: "ok", version: "0.32.0", ...extra });

describe("how this daemon is restarted", () => {
  it("names the container command for a release image", () => {
    const h = health({ build: { git_sha: "abc1234", source: "release" } });
    expect(daemonKind(h)).toBe("container");
    expect(restartStep(h)).toBe("On the daemon's host, run `docker restart pseudolife-mcp-daemon`.");
  });

  it("gives a checkout build both ways, each with its condition: its stamp does not prove a container", () => {
    const h = health({ build: { git_sha: "abc1234", dirty: true, source: " Checkout " } });
    expect(daemonKind(h)).toBe("checkout");
    expect(restartStep(h)).toBe(
      "On the daemon's host, run `docker restart pseudolife-mcp-daemon` if it runs in Docker; " +
        "otherwise stop the daemon and start it again the way it was started.",
    );
  });

  it("gives a native daemon, which carries no build stamp, no Docker command", () => {
    expect(daemonKind(health())).toBe("native");
    expect(restartStep(health())).toBe("On the daemon's host, stop the daemon and start it again the way it was started.");
    expect(restartStep(health())).not.toMatch(/docker/i);
  });

  it("gives both ways while /health could not be read, or names a build it does not know", () => {
    for (const h of [null, health({ build: { git_sha: "abc1234", source: "ci" } }), health({ build: {} })]) {
      expect(daemonKind(h)).toBe("unknown");
      expect(restartStep(h)).toMatch(/`docker restart pseudolife-mcp-daemon` if it runs in Docker/);
      expect(restartStep(h)).toMatch(/the way it was started/);
    }
  });
});

describe("settings that wait for a restart", () => {
  const groups: KnobGroup[] = [
    { name: "Reranker", knobs: [{ path: "memory.reranker.top_n", label: "Rerank top n", type: "int", restart: true, value: 20, saved: 30 }] },
    { name: "Recall", knobs: [{ path: "memory.recall.default_hops", label: "Default hops", type: "int", restart: true, value: 3 }] },
    { name: "Cortex", knobs: [{ path: "memory.cortex.pin_constraints", type: "bool", restart: true, value: true, saved: false }] },
  ];

  it("are the ones whose saved value differs from the running one", () => {
    expect(waitingForRestart(groups).map((k) => k.path)).toEqual(["memory.reranker.top_n", "memory.cortex.pin_constraints"]);
    expect(waitingForRestart([groups[1]])).toEqual([]);
  });

  it("are counted and named in one line with the restart step", () => {
    expect(waitingLine(waitingForRestart(groups), health({ build: { source: "release" } }))).toBe(
      "2 saved settings wait for a daemon restart: Rerank top n, memory.cortex.pin_constraints. " +
        "On the daemon's host, run `docker restart pseudolife-mcp-daemon`.",
    );
    expect(waitingLine(waitingForRestart([groups[0]]), health())).toMatch(/^1 saved setting waits for a daemon restart: Rerank top n\. /);
    expect(waitingLine([], health())).toBe("");
  });

  it("names at most three and counts the rest", () => {
    const many = Array.from({ length: 5 }, (_, i) => ({ ...groups[0].knobs[0], path: `p${i}`, label: `L${i}` }));
    expect(waitingLine(many, health())).toMatch(/^5 saved settings wait for a daemon restart: L0, L1, L2 and 2 more\. /);
  });
});
