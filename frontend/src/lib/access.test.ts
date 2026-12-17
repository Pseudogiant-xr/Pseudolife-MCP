import { describe, expect, it, vi } from "vitest";
import { matchNav } from "./nav";
import { verifyToken, validSessions } from "./signin";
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

  it("checks a protected overview when an older daemon lacks sessions", async () => {
    const get = vi.fn(async (url: string) => url === "/api/overview"
      ? Response.json({ counts: {}, health: {} }) : new Response("", { status: 404 }));
    expect(await verifyToken("candidate", true, get)).toBe("accepted");
    expect(get).toHaveBeenCalledTimes(2);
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
