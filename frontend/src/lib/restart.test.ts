import { describe, expect, it } from "vitest";
import type { Knob, KnobGroup } from "./api/config";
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

describe("the restart step for a setting that waits because of a key", () => {
  const keyed: Knob[] = [{ path: "memory.dream.extractor_base_url", type: "string", restart: true, keyed: true, value: "a", saved: "b" }];
  const plain: Knob[] = [{ path: "memory.top_k", type: "int", restart: true, value: 5, saved: 6 }];
  const release = health({ build: { source: "release" } });

  it("names the key before the restart, because key and address take effect together", () => {
    for (const h of [release, health(), health({ build: { source: "checkout" } }), null]) {
      const said = restartStep(h, [...plain, ...keyed]);
      expect(said).toMatch(/^If a new address has another key, or none, change the key first/);
      expect(said.endsWith(restartStep(h))).toBe(true);
      expect(restartStep(h, plain)).toBe(restartStep(h));
      expect(waitingLine(keyed, h)).toMatch(/change the key first/);
      expect(waitingLine(plain, h)).not.toMatch(/key/);
    }
  });

  it("says that a container keeps its key through a restart, and what recreates it", () => {
    expect(restartStep(release, keyed)).toMatch(
      /`docker restart` keeps a key from the env file, .* with `pseudolife-mcp update --reinstall --daemon-only --tag 0\.32\.0`\./,
    );
    expect(restartStep(health({ build: { source: "checkout" } }), keyed)).toMatch(/keeps a key from the env file.*`ops\/update\.sh`/);
    expect(restartStep(health(), keyed)).not.toMatch(/docker/i);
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
