import { describe, expect, it, vi } from "vitest";
import { SIGNOUT_KEY, TOKEN_KEY } from "./storage";
import { matchNav } from "./nav";
import { PENDING_AT_KEY, PENDING_KEY, verifyToken, validSessions } from "./signin";
import { bootstrapReadiness } from "./maintainer";

describe("Console access", () => {
  it("finds tasks without changing exact route names", () => {
    for (const query of ["Windows Hello", "token", "passkeys", "sign in", "browsers"]) {
      expect(matchNav(query)?.id).toBe("settings");
    }
    expect(matchNav("sessions")?.id).toBe("episodes");
    expect(matchNav("review")?.id).toBe("review");
  });

  it("requires authentication and a verified answer before accepting a paste", async () => {
    const get = vi.fn(async () => Response.json({ sessions: [], available: true, operator: false }));
    expect(await verifyToken("candidate", false, get)).toBe("open");
    expect(await verifyToken("bad\nvalue", true, get)).toBe("invalid");
    expect(await verifyToken("smart“quote", true, get)).toBe("invalid");
    expect(get).not.toHaveBeenCalled();
    expect(await verifyToken("candidate", true, get)).toBe("accepted");
    expect(get).toHaveBeenCalledWith("/api/console/sessions", expect.objectContaining({ redirect: "error" }));
    for (const reply of [Response.json({}), Response.json({ error: "oops" }), new Response("", { status: 503 })]) {
      expect(await verifyToken("candidate", true, async () => reply)).toBe("unknown");
    }
    expect(await verifyToken("candidate", true, async () => new Response("", { status: 401 }))).toBe("refused");
  });

  it("checks whether a token mattered when sessions are unavailable", async () => {
    const empty = () => Response.json({ available: false, operator: true, sessions: [] });
    for (const required of [false, true]) {
      const get = vi.fn(async () => required ? new Response("", { status: 401 }) : empty())
        .mockResolvedValueOnce(empty());
      expect(await verifyToken("candidate", true, get)).toBe(required ? "accepted" : "unknown");
      expect(get).toHaveBeenLastCalledWith("/api/console/sessions", { cache: "no-store", redirect: "error" });
    }
  });

  it("can still verify through protected settings when the sessions table is down", async () => {
    for (const status of [200, 401, 503]) {
      const get = vi.fn(async (path: string, init: RequestInit) => {
        if (path === "/api/console/sessions") return Response.json({ error: "signin_unavailable" }, { status: 503 });
        if (path !== "/api/config") throw new Error("unexpected fallback");
        return init.headers ? Response.json({ groups: [] }) : new Response(null, { status });
      });
      expect(await verifyToken("candidate", true, get)).toBe(status === 401 ? "accepted" : "unknown");
    }
  });

  it("checks a protected overview when an older daemon lacks sessions", async () => {
    const get = vi.fn(async (url: string) => url === "/api/overview"
      ? Response.json({ counts: {}, health: {} }) : new Response("", { status: 404 }));
    expect(await verifyToken("candidate", true, get)).toBe("accepted");
    expect(get).toHaveBeenCalledTimes(2);
  });

  it("protects edits and forgets only the pending attempt the user confirmed, even offline", async () => {
    const saved = new Map([[TOKEN_KEY, "original"]]);
    const reload = vi.fn();
    vi.stubGlobal("location", { hash: "#/settings", reload });
    vi.stubGlobal("localStorage", {
      getItem: (key: string) => saved.get(key),
      setItem: (key: string, value: string) => saved.set(key, value),
      removeItem: (key: string) => saved.delete(key),
    });
    vi.resetModules();
    try {
      const { saveToken, ui } = await import("./state.svelte");
      ui.settingsDirty = true;
      expect(await saveToken("replacement")).toBe(false);
      expect(saved.get(TOKEN_KEY)).toBe("original");
      ui.settingsDirty = false;
      saved.set(PENDING_KEY, "in-flight");
      saved.set(PENDING_AT_KEY, "attempt");
      expect(await saveToken("", undefined, "older")).toBe(false);
      expect(saved.get(PENDING_KEY)).toBe("in-flight");
      expect(reload).not.toHaveBeenCalled();
      expect(await saveToken("", undefined, "in-flight")).toBe(true);
      expect(saved.size).toBe(0);
      expect(reload).toHaveBeenCalledOnce();
    } finally {
      vi.unstubAllGlobals();
      vi.resetModules();
    }
  });

  it("invalidates earlier verification before revoke returns and allows a later sign-in", async () => {
    const saved = new Map([[TOKEN_KEY, "original"]]);
    vi.stubGlobal("location", { hash: "#/settings", origin: "https://example.test", reload: vi.fn() });
    vi.stubGlobal("localStorage", {
      getItem: (key: string) => saved.get(key),
      setItem: (key: string, value: string) => saved.set(key, value),
      removeItem: (key: string) => saved.delete(key),
    });
    let release!: () => void;
    const held = new Promise<void>((resolve) => { release = resolve; });
    let verifying!: () => void;
    const started = new Promise<void>((resolve) => { verifying = resolve; });
    vi.stubGlobal("fetch", async (url: string) => {
      if (url === "/health") return Response.json({ auth: true });
      verifying();
      await held;
      return Response.json({ sessions: [], available: true, operator: false });
    });
    vi.resetModules();
    try {
      const { prepareSignOut, saveToken, ui } = await import("./state.svelte");
      const { pasteToken } = await import("./signinFlow.svelte");
      ui.tokenOpen = true;
      const early = pasteToken("earlier");
      await started;
      expect(await prepareSignOut("")).toBe(true);
      release();
      await early;
      expect(saved.get(TOKEN_KEY)).toBe("original");
      await pasteToken("later");
      expect(saved.get(TOKEN_KEY)).toBe("later");
      expect(await saveToken("")).toBe(false);
      expect(saved.get(TOKEN_KEY)).toBe("later");
    } finally {
      vi.unstubAllGlobals();
      vi.resetModules();
    }
  });

  it("abandons the confirmed pending attempt before revoke, even if its reply is lost", async () => {
    const saved = new Map([[TOKEN_KEY, "original"], [PENDING_KEY, "new"], [PENDING_AT_KEY, "time"]]);
    vi.stubGlobal("location", { hash: "#/settings" });
    vi.stubGlobal("localStorage", {
      getItem: (key: string) => saved.get(key),
      setItem: (key: string, value: string) => saved.set(key, value),
      removeItem: (key: string) => saved.delete(key),
    });
    vi.resetModules();
    try {
      const { prepareSignOut } = await import("./state.svelte");
      expect(await prepareSignOut("older")).toBe(false);
      expect(saved.get(PENDING_KEY)).toBe("new");
      expect(await prepareSignOut("new")).toBe(true);
      expect(saved.get(SIGNOUT_KEY)).toBeTruthy();
      expect(saved.get(TOKEN_KEY)).toBe("original");
      expect(saved.has(PENDING_KEY)).toBe(false);
      expect(saved.has(PENDING_AT_KEY)).toBe(false);
      saved.set(TOKEN_KEY, "replacement");
      expect(await prepareSignOut("")).toBe(false);
      expect(saved.get(TOKEN_KEY)).toBe("replacement");
    } finally {
      vi.unstubAllGlobals();
      vi.resetModules();
    }
  });

  it("strips a sign-in link before it can unmount settings with unsaved edits", async () => {
    const events = new EventTarget();
    const replaceState = vi.fn();
    vi.stubGlobal("window", events);
    vi.stubGlobal("location", { hash: "#/settings?section=browsers" });
    vi.stubGlobal("history", { state: null, replaceState });
    vi.resetModules();
    try {
      const { ui, startRouter } = await import("./state.svelte");
      const stop = startRouter();
      ui.settingsDirty = true;
      location.hash = "#/signin?code=example&to=board";
      events.dispatchEvent(new Event("hashchange"));
      expect(replaceState).toHaveBeenCalledWith(null, "", "#/settings?section=browsers");
      expect(ui.route).toBe("settings");
      expect(ui.tokenOpen).toBe(true);
      expect(ui.query).toEqual({ section: "browsers" });
      stop();
    } finally {
      vi.unstubAllGlobals();
      vi.resetModules();
    }
  });

  it("distinguishes an empty list from an incomplete answer", () => {
    expect(validSessions({ sessions: [], operator: false, available: true })).toBe(true);
    expect(validSessions({ sessions: [null], operator: true })).toBe(false);
    expect(validSessions({ error: "unavailable" })).toBe(false);
    const input = { statusError: null, support: { ok: true as const }, fixtures: true, pageOrigin: "" };
    expect(bootstrapReadiness({ ...input, status: { available: false, reason: "maintainer_not_enrolled" } }).ok).toBe(false);
    expect(bootstrapReadiness({ ...input, status: { available: false, reason: "maintainer_not_enrolled", passkeys: [] } }).ok).toBe(true);
  });
});
