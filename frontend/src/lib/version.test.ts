import { describe, expect, it, vi } from "vitest";
import { daemonVersion, onReturn } from "./version";

const SHA = "fc78c490c0b1d2e3f4a5b6c7d8e9f00112233445";

function health(extra: Record<string, unknown> = {}) {
  return { status: "ok", version: "0.28.1", schema: 59, ...extra };
}

describe("daemonVersion", () => {
  it("shows a release build as its version and short commit", () => {
    const v = daemonVersion(health({ build: { git_sha: SHA, dirty: false, built_at: "x", source: "release" } }));
    expect(v?.line).toBe("v0.28.1, build fc78c490c");
    expect(v?.detail).toContain("release build of Pseudolife 0.28.1");
    expect(v?.detail).toContain("fc78c490c");
  });

  it("never shows a checkout build as the release whose number it carries", () => {
    const v = daemonVersion(health({ build: { git_sha: SHA, dirty: false, built_at: "x", source: "checkout" } }));
    expect(v?.line).toBe("checkout build fc78c490c, based on 0.28.1");
    expect(v?.line).not.toMatch(/^v0\.28\.1/);
    expect(v?.detail).toContain("not necessarily release 0.28.1");
  });

  it("marks a checkout build with uncommitted changes", () => {
    const v = daemonVersion(health({ build: { git_sha: SHA, dirty: true, built_at: "x", source: "checkout" } }));
    expect(v?.line).toBe("checkout build fc78c490c (modified), based on 0.28.1");
    expect(v?.detail).toContain("uncommitted changes");
  });

  it("keeps the checkout label when the commit is not recorded", () => {
    const v = daemonVersion(health({ build: { git_sha: "unknown", dirty: true, built_at: "x", source: "checkout" } }));
    expect(v?.line).toBe("checkout build, commit unknown, based on 0.28.1");
    expect(v?.detail).not.toContain("uncommitted");
  });

  it("matches the source as the daemon does, ignoring case and spaces", () => {
    const v = daemonVersion(health({ build: { git_sha: SHA, source: " Checkout " } }));
    expect(v?.line).toBe("checkout build fc78c490c, based on 0.28.1");
  });

  it("counts a release source the way the daemon does, ignoring case and spaces", () => {
    expect(daemonVersion(health({ build: { git_sha: SHA, source: "Release " } }))?.line).toBe("v0.28.1, build fc78c490c");
  });

  it("never names a source that is not a plain token, so it cannot mimic a release line", () => {
    for (const source of ["v0.28.1,", "release candidate", "release" + " ".repeat(20) + "x", "a".repeat(25)]) {
      const v = daemonVersion(health({ build: { git_sha: SHA, source } }));
      expect(v?.line, source).toBe("reports 0.28.1, build fc78c490c");
    }
  });

  it("never lets a source written like a version or a release lead or be named", () => {
    for (const source of ["v0.28.1", "v0.29.0", "0.28.1", "release-1", "release_2", "V1", "1.0"]) {
      const v = daemonVersion(health({ build: { git_sha: SHA, source } }));
      expect(v?.line, source).toBe("reports 0.28.1, build fc78c490c");
    }
  });

  it("leads with the real version only for a release, whatever the source", () => {
    const sources = ["release", "checkout", "ci", "nightly", "v0.28.1", "0.28.1", "release-1", "unknown", "", "x y", "v", "ci-v0.28.1"];
    for (const source of sources) {
      const line = daemonVersion(health({ build: { git_sha: SHA, source } }))?.line ?? "";
      if (source === "release") expect(line, source).toMatch(/^v0\.28\.1, /);
      else expect(line, source).toMatch(/^(reports 0\.28\.1, |checkout build )/);
    }
  });

  it("names another source without a commit", () => {
    expect(daemonVersion(health({ build: { git_sha: "unknown", source: "ci" } }))?.line).toBe("reports 0.28.1, ci build, commit unknown");
  });

  it("names another build source instead of saying it is unknown", () => {
    const v = daemonVersion(health({ build: { git_sha: SHA, dirty: false, source: "ci" } }));
    expect(v?.line).toBe("reports 0.28.1, ci build fc78c490c");
    expect(v?.detail).toContain('"ci" build');
    expect(v?.detail).toContain("not necessarily release 0.28.1");
    expect(v?.detail).not.toContain("not whether");
  });

  it("qualifies a build whose source is unknown instead of calling it a release", () => {
    const v = daemonVersion(health({ build: { git_sha: SHA, dirty: false, built_at: "x", source: "unknown" } }));
    expect(v?.line).toBe("reports 0.28.1, build fc78c490c");
    expect(v?.detail).toContain("not whether it is a release");
  });

  it("qualifies a daemon that reports no build at all (a bare cargo run)", () => {
    const v = daemonVersion(health());
    expect(v?.line).toBe("reports 0.28.1, commit unknown");
  });

  it("treats the image default git_sha \"unknown\" as no commit", () => {
    const v = daemonVersion(health({ build: { git_sha: "unknown", dirty: null, built_at: "unknown", source: "release" } }));
    expect(v?.line).toBe("v0.28.1, commit unknown");
  });

  it("ignores build fields of the wrong type", () => {
    const v = daemonVersion(health({ build: { git_sha: 42, dirty: "yes", source: ["release"] } }));
    expect(v?.line).toBe("reports 0.28.1, commit unknown");
    expect(daemonVersion(health({ build: "release" }))?.line).toBe("reports 0.28.1, commit unknown");
  });

  it("still shows the version of a degraded daemon", () => {
    const v = daemonVersion({ status: "degraded", version: "0.28.1", build: { git_sha: SHA, source: "release" } });
    expect(v?.line).toBe("v0.28.1, build fc78c490c");
  });

  it("shows nothing for an older daemon or a fixture that sends no version", () => {
    expect(daemonVersion({ status: "ok", schema: 59 })).toBeNull();
    expect(daemonVersion({ status: "ok", version: "" })).toBeNull();
    expect(daemonVersion({ status: "ok", version: 28 })).toBeNull();
    expect(daemonVersion({ status: "ok", build: { git_sha: SHA, source: "release" } })).toBeNull();
  });

  it("shows nothing when there is no health answer", () => {
    expect(daemonVersion(null)).toBeNull();
    expect(daemonVersion(undefined)).toBeNull();
    expect(daemonVersion("ok")).toBeNull();
  });

  it("shows nothing while the daemon is unreachable, not the last answer's version", () => {
    const last = health({ build: { git_sha: SHA, source: "release" } });
    expect(daemonVersion(last, true)).toBeNull();
  });
});

describe("onReturn", () => {
  function target() {
    const listeners = new Map<string, Set<() => void>>();
    return {
      visibilityState: "visible" as DocumentVisibilityState,
      addEventListener: (t: string, l: () => void) => {
        if (!listeners.has(t)) listeners.set(t, new Set());
        listeners.get(t)!.add(l);
      },
      removeEventListener: (t: string, l: () => void) => listeners.get(t)?.delete(l),
      fire(t: string) {
        for (const l of listeners.get(t) ?? []) l();
      },
      count: () => [...listeners.values()].reduce((n, set) => n + set.size, 0),
    };
  }

  it("rechecks when the page comes back into view, not when it is hidden", () => {
    const doc = target();
    const win = target();
    const fn = vi.fn();
    onReturn(doc as never, win as never, fn);
    doc.visibilityState = "hidden";
    doc.fire("visibilitychange");
    expect(fn).not.toHaveBeenCalled();
    doc.visibilityState = "visible";
    doc.fire("visibilitychange");
    expect(fn).toHaveBeenCalledTimes(1);
  });

  it("rechecks when a window that stayed on screen regains focus", () => {
    const doc = target();
    const win = target();
    const fn = vi.fn();
    onReturn(doc as never, win as never, fn);
    win.fire("focus");
    expect(fn).toHaveBeenCalledTimes(1);
  });

  it("fetches once when coming back fires both visibilitychange and focus", () => {
    vi.useFakeTimers();
    try {
      const doc = target();
      const win = target();
      const fn = vi.fn();
      onReturn(doc as never, win as never, fn);
      doc.fire("visibilitychange");
      win.fire("focus");
      expect(fn).toHaveBeenCalledTimes(1);
      vi.advanceTimersByTime(1500);
      win.fire("focus");
      expect(fn).toHaveBeenCalledTimes(2);
    } finally {
      vi.useRealTimers();
    }
  });

  it("stops listening after cleanup", () => {
    const doc = target();
    const win = target();
    const fn = vi.fn();
    const stop = onReturn(doc as never, win as never, fn);
    stop();
    doc.fire("visibilitychange");
    win.fire("focus");
    expect(fn).not.toHaveBeenCalled();
    expect(doc.count() + win.count()).toBe(0);
  });
});
