import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const CODE = "ABCDEFGHJK";

function stubSession(initial: Record<string, string> = {}) {
  const map = new Map(Object.entries(initial));
  vi.stubGlobal("sessionStorage", {
    getItem: (k: string) => map.get(k) ?? null,
    setItem: (k: string, v: string) => void map.set(k, v),
    removeItem: (k: string) => void map.delete(k),
  });
  return map;
}

beforeEach(() => {
  vi.resetModules();
  vi.useFakeTimers({ now: 1_800_000_000_000 });
});
afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

describe("the codes of a key link", () => {
  it("accepts a code however it was typed, and nothing else", async () => {
    const { keyCode } = await import("./keyLink.svelte");
    expect(keyCode(" abcde-fghjk ")).toBe(CODE);
    for (const bad of ["", null, undefined, "ABCD-EFGH-JKMN", "ABCDEFGHJ", "ABCDEFGHJ&"]) expect(keyCode(bad)).toBe("");
  });

  it("stay in memory until a sign-in reloads the page, and cross exactly that reload", async () => {
    const map = stubSession();
    const first = await import("./keyLink.svelte");
    first.holdKeyLink(CODE, "ABCD-EFGH-JKMN");
    expect(map.size).toBe(0);
    first.carryKeyLink();
    expect(map.size).toBe(1);
    // Never the sign-in code: it was just used.
    expect([...map.values()].join()).not.toContain("ABCD-EFGH");

    vi.resetModules();
    const reloaded = await import("./keyLink.svelte");
    expect(reloaded.keyLink).toMatchObject({ code: CODE, signin: "" });
    expect(map.size).toBe(0);
    vi.resetModules();
    expect((await import("./keyLink.svelte")).keyLink.code).toBe("");
  });

  it("are not carried when there are none, nor past their ten minutes", async () => {
    const map = stubSession();
    const m = await import("./keyLink.svelte");
    m.carryKeyLink();
    expect(map.size).toBe(0);
    m.holdKeyLink(CODE);
    m.carryKeyLink();
    vi.setSystemTime(Date.now() + m.KEY_LINK_MS + 1);
    vi.resetModules();
    expect((await import("./keyLink.svelte")).keyLink.code).toBe("");
    expect(map.size).toBe(0);
  });

  it("drops a damaged entry without failing", async () => {
    for (const raw of ["not json", "{}", '{"code":"ABCDEFGHJK"}', '{"code":"<b>","at":1800000000000}']) {
      const map = stubSession({ pl_key_link: raw });
      vi.resetModules();
      expect((await import("./keyLink.svelte")).keyLink.code).toBe("");
      expect(map.size).toBe(0);
    }
  });

  it("remembers whether a refused code was the link's or typed", async () => {
    const { dropKeyLink, holdKeyLink, keyLink } = await import("./keyLink.svelte");
    holdKeyLink(CODE, "x");
    dropKeyLink(true);
    expect(keyLink).toMatchObject({ code: "", signin: "", dead: "link" });
    holdKeyLink(CODE, "", true);
    expect(keyLink.dead).toBe("");
    dropKeyLink(true);
    expect(keyLink.dead).toBe("typed");
    dropKeyLink();
    expect(keyLink.dead).toBe("");
  });
});
