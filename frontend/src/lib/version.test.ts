import { describe, expect, it, vi } from "vitest";
import { daemonVersion, onVisibleAgain } from "./version";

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

  it("names another build source instead of saying it is unknown", () => {
    const v = daemonVersion(health({ build: { git_sha: SHA, dirty: false, source: "ci" } }));
    expect(v?.line).toBe("ci build fc78c490c, reports 0.28.1");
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

describe("onVisibleAgain", () => {
  function fakeDoc() {
    const listeners = new Set<() => void>();
    return {
      visibilityState: "visible" as DocumentVisibilityState,
      addEventListener: (_t: string, l: () => void) => listeners.add(l),
      removeEventListener: (_t: string, l: () => void) => listeners.delete(l),
      fire() {
        for (const l of listeners) l();
      },
      listeners,
    };
  }

  it("rechecks when the page comes back into view, not when it is hidden", () => {
    const doc = fakeDoc();
    const fn = vi.fn();
    onVisibleAgain(doc as never, fn);
    doc.visibilityState = "hidden";
    doc.fire();
    expect(fn).not.toHaveBeenCalled();
    doc.visibilityState = "visible";
    doc.fire();
    expect(fn).toHaveBeenCalledTimes(1);
  });

  it("stops listening after cleanup", () => {
    const doc = fakeDoc();
    const fn = vi.fn();
    const stop = onVisibleAgain(doc as never, fn);
    stop();
    doc.fire();
    expect(fn).not.toHaveBeenCalled();
    expect(doc.listeners.size).toBe(0);
  });
});
