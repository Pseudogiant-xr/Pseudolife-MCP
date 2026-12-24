import { describe, expect, it } from "vitest";
import { ApiError } from "./api/client";
import type { MaintainerStatus, Passkey } from "./api/maintainer";
import {
  deviceUnlock,
  FOLLOW_FAST_FOR_MS,
  FOLLOW_IDLE_MS,
  FOLLOW_MS,
  FOLLOW_REST_MS,
  followDelay,
  keyAddress,
  passkeyStep,
  signsIn,
  type StepInput,
} from "./passkeySteps";

const NOW = 1_800_000_000;
const PAGE = "https://console.example.com:8443";

const key = (k: Partial<Passkey> = {}): Passkey => ({
  credential_id: "cred-laptop",
  label: "Chrome on Windows",
  state: "active",
  enrolled_by: "bootstrap",
  active_from: NOW - 10,
  created_at: NOW - 100,
  last_used_at: null,
  revoked_at: null,
  signs_in_as: "default",
  ...k,
});
const pending = key({ state: "pending", active_from: null });
const revoked = key({ state: "revoked", revoked_at: NOW - 5 });
const waits = key({ credential_id: "cred-phone", active_from: NOW + 3600 });

const bank = (...passkeys: Passkey[]): MaintainerStatus => ({ available: true, origin: PAGE, passkeys });
const at = (i: Partial<StepInput>) =>
  passkeyStep({
    status: null,
    error: null,
    pageOrigin: PAGE,
    support: { ok: true },
    fixtures: false,
    nowMs: NOW * 1000,
    code: false,
    asked: null,
    own: [],
    onDevice: [],
    madeHere: "",
    ...i,
  });
const refused = (status: number, code: string) => new ApiError(status, code, { error: code });

describe("the one next step", () => {
  it("goes from nothing to a working key", () => {
    expect(at({})).toEqual({ kind: "reading" });
    expect(at({ status: bank() })).toEqual({ kind: "start", again: false });
    expect(at({ status: bank(), code: true })).toEqual({ kind: "create" });
    expect(at({ status: bank(pending), own: ["cred-laptop"], madeHere: "cred-laptop" })).toMatchObject({
      kind: "confirm",
      own: true,
      fresh: true,
    });
    expect(at({ status: bank(key()) })).toMatchObject({ kind: "ready", signsIn: true });
  });

  it("starts the same way on a bank whose address is not set yet", () => {
    expect(at({ status: { available: false, reason: "maintainer_https_required" } })).toEqual({ kind: "start", again: false });
  });

  it("shows a waiting key days later, and in a browser that did not make it", () => {
    expect(at({ status: bank(pending), own: ["cred-laptop"] })).toMatchObject({ kind: "confirm", own: true, fresh: false });
    expect(at({ status: bank(revoked, pending) })).toMatchObject({ kind: "confirm", own: false, fresh: false });
  });

  it("follows a key made in another tab although a code is still in hand", () => {
    expect(at({ status: bank(pending), code: true })).toMatchObject({ kind: "confirm" });
    expect(at({ status: bank(key()), code: true })).toMatchObject({ kind: "ready" });
  });

  it("offers a new start when every key is gone", () => {
    expect(at({ status: bank(revoked) })).toEqual({ kind: "start", again: true });
    expect(at({ status: bank(revoked), asked: "replace" })).toEqual({ kind: "start", again: true });
  });

  it("replaces on request, also a key that does not work yet, never a waiting one by accident", () => {
    expect(at({ status: bank(key()), asked: "replace" })).toEqual({ kind: "replace" });
    expect(at({ status: bank(waits), asked: "replace" })).toEqual({ kind: "replace" });
  });

  it("adds a device only with a key that works, and knows whether this browser has one", () => {
    expect(at({ status: bank(key()), asked: "add", onDevice: ["cred-laptop"] })).toEqual({ kind: "add", hasKeyHere: true });
    expect(at({ status: bank(key()), asked: "add", onDevice: ["cred-gone"] })).toEqual({ kind: "add", hasKeyHere: false });
    // A phone that signed in here is this person's key, but not a key on this device.
    expect(at({ status: bank(key()), asked: "add", own: ["cred-laptop"] })).toEqual({ kind: "add", hasKeyHere: false });
    expect(at({ status: bank(waits), asked: "add" })).toMatchObject({ kind: "later" });
  });

  it("names a key that signs messages but nobody in; an older daemon's silence is not that", () => {
    expect(at({ status: bank(key({ signs_in_as: null })) })).toMatchObject({ kind: "ready", signsIn: false });
    const old = key();
    delete old.signs_in_as;
    expect(signsIn(old)).toBe(true);
    expect(at({ status: bank(old) })).toMatchObject({ kind: "ready", signsIn: true });
  });

  it("sends the person to the address where keys work, before anything else", () => {
    for (const status of [bank(), bank(pending), bank(key())]) {
      expect(at({ status, pageOrigin: "http://10.0.0.5:8765", code: true })).toEqual({
        kind: "elsewhere",
        origin: PAGE,
        here: true,
      });
    }
    const local = { ...bank(), origin: "http://localhost:8765" };
    // The daemon's own computer: 127.0.0.1 and localhost are the same place.
    expect(at({ status: local, pageOrigin: "http://127.0.0.1:8765" })).toMatchObject({ kind: "elsewhere", here: true });
    // Another computer's localhost is not the daemon's.
    expect(at({ status: local, pageOrigin: "http://10.0.0.5:8765" })).toMatchObject({ kind: "elsewhere", here: false });
    expect(at({ status: bank(), pageOrigin: "http://10.0.0.5:8765", fixtures: true })).toMatchObject({ kind: "start" });
  });

  it("tells a daemon that cannot from a browser that is not signed in", () => {
    expect(at({ error: refused(404, "http_404") })).toEqual({ kind: "outdated" });
    expect(at({ error: refused(401, "authentication_required") })).toEqual({ kind: "tokenless" });
    expect(at({ error: refused(401, "unauthorized") })).toEqual({ kind: "signed-out", replaced: false });
    expect(at({ error: refused(401, "unauthorized"), asked: "replace" })).toEqual({ kind: "signed-out", replaced: true });
    expect(at({ error: refused(403, "principal_not_allowed") })).toEqual({ kind: "refused", code: "principal_not_allowed" });
    expect(at({ error: refused(0, "network") })).toEqual({ kind: "reading" });
  });

  it("keeps the last step while the daemon does not answer", () => {
    expect(at({ status: bank(pending), error: refused(0, "network") })).toMatchObject({ kind: "confirm" });
  });

  it("asks for another browser only where a key would be made", () => {
    const support = { ok: false, why: "no_webauthn", message: "x" } as const;
    expect(at({ status: bank(), support })).toEqual({ kind: "browser" });
    expect(at({ status: bank(pending), support })).toMatchObject({ kind: "confirm" });
  });
});

describe("reading on by itself", () => {
  it("is quick while someone looks from the terminal to the page, then slower", () => {
    for (const kind of ["start", "create", "confirm", "replace"] as const) {
      expect(followDelay(kind, 0)).toBe(FOLLOW_MS);
      expect(followDelay(kind, FOLLOW_FAST_FOR_MS)).toBe(FOLLOW_IDLE_MS);
    }
    expect(followDelay("ready", 0)).toBe(FOLLOW_REST_MS);
    expect(followDelay("reading", FOLLOW_FAST_FOR_MS)).toBe(FOLLOW_MS);
  });

  it("stops where only the person can change something", () => {
    for (const kind of ["signed-out", "outdated", "tokenless", "refused"] as const) expect(followDelay(kind, 0)).toBeNull();
  });
});

it("calls the device's unlock by its system's name", () => {
  expect(deviceUnlock("Mozilla/5.0 (Windows NT 10.0; Win64; x64) Chrome/143.0")).toBe("Windows Hello");
  expect(deviceUnlock("Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) Safari/605")).toBe("Touch ID");
  expect(deviceUnlock("Mozilla/5.0 (iPhone; CPU iPhone OS 20_0 like Mac OS X)")).toBe("Face ID or Touch ID");
  expect(deviceUnlock("Mozilla/5.0 (X11; Linux x86_64) Firefox/150.0")).toBe("this device");
  expect(deviceUnlock(null)).toBe("this device");
});

it("links only to a plain http(s) address", () => {
  expect(keyAddress(PAGE)).toBe(`${PAGE}/ui/#/settings?section=passkeys`);
  expect(keyAddress("javascript:alert(1)//")).toBe("#/settings");
});
