// Which one step Settings, "Your passkeys" shows. The page follows the
// daemon's record of the keys: it never asks the person what they already
// did, and it shows only what comes next. Rare cases are handled by the
// command on the daemon's computer or stand in the guide. Pure, so every
// state is tested without a browser.

import type { ApiError } from "./api/client";
import type { MaintainerStatus, Passkey } from "./api/maintainer";
import { inQuarantine, usableKey } from "./maintainer";
import { safeHttpUrl } from "./safe";
import type { Support } from "./webauthn";

/** The one command: it goes on wherever things were left. */
export const SETUP_COMMAND = "pseudolife-mcp maintainer setup";
/** The same command for a key that works but is lost or unwanted. */
export const REPLACE_COMMAND = `${SETUP_COMMAND} --replace`;
export const UPDATE_COMMAND = "pseudolife-mcp update";

/** What a person asked for on a page whose key works. */
export type Asked = "add" | "replace" | null;

export type Step =
  | { kind: "reading" }
  | { kind: "outdated" }
  | { kind: "tokenless" }
  | { kind: "refused"; code: string }
  /** `replaced`: they were replacing the key that signed this browser in. */
  | { kind: "signed-out"; replaced: boolean }
  /** `here`: the address opens from this browser (false: another computer's localhost). */
  | { kind: "elsewhere"; origin: string; here: boolean }
  /** `own`: this browser made the key; `fresh`: during this visit. */
  | { kind: "confirm"; key: Passkey; own: boolean; fresh: boolean }
  | { kind: "later"; key: Passkey }
  | { kind: "ready"; keys: Passkey[]; signsIn: boolean }
  | { kind: "add"; hasKeyHere: boolean }
  | { kind: "replace" }
  | { kind: "browser" }
  | { kind: "create" }
  | { kind: "start"; again: boolean };

export interface StepInput {
  status: MaintainerStatus | null;
  error: ApiError | null;
  pageOrigin: string;
  support: Support;
  fixtures: boolean;
  nowMs: number;
  /** A one-time key code is in hand, from the link or typed. */
  code: boolean;
  asked: Asked;
  /** Credential ids this browser made or signed with. */
  own: Iterable<string>;
  /** The ones this device itself unlocked, not a phone or a security key. */
  onDevice: Iterable<string>;
  /** The credential id made during this visit. */
  madeHere: string;
}

export function isLoopback(origin: string): boolean {
  try {
    const host = new URL(origin).hostname;
    return host === "localhost" || host.endsWith(".localhost") || host === "[::1]" || /^127\./.test(host);
  } catch {
    return false;
  }
}

/** This page at the address the daemon names for keys. */
export function keyAddress(origin: string): string {
  return safeHttpUrl(`${origin}/ui/#/settings?section=passkeys`) ?? "#/settings";
}

/** Pending, active or still inside its first 24 hours. */
export function liveKeys(status: MaintainerStatus | null): Passkey[] {
  return (status?.passkeys ?? []).filter((k) => k.state === "pending" || k.state === "active");
}

/** False only when the daemon says the key signs nobody in; an older daemon says nothing. */
export function signsIn(k: Passkey): boolean {
  return k.signs_in_as !== null && k.signs_in_as !== "";
}

export function passkeyStep(i: StepInput): Step {
  const { status, error } = i;
  if (error && !status) {
    if (error.status === 404) return { kind: "outdated" };
    if (error.code === "authentication_required") return { kind: "tokenless" };
    if (error.status === 401) return { kind: "signed-out", replaced: i.asked === "replace" };
    if (error.status === 403) return { kind: "refused", code: error.code };
    return { kind: "reading" };
  }
  if (!status) return { kind: "reading" };

  // The command sets the address too, so a bank without one starts the same way.
  if (status.reason === "maintainer_https_required") return { kind: "start", again: false };
  if (status.origin && status.origin !== i.pageOrigin && !i.fixtures) {
    return {
      kind: "elsewhere",
      origin: status.origin,
      here: !isLoopback(status.origin) || isLoopback(i.pageOrigin),
    };
  }

  const live = liveKeys(status);
  const usable = live.filter((k) => usableKey(k, i.nowMs));
  if (live.length && i.asked === "replace") return { kind: "replace" };
  const own = new Set(i.own);
  if (usable.length) {
    if (i.asked === "add") {
      const here = new Set(i.onDevice);
      return { kind: "add", hasKeyHere: live.some((k) => here.has(k.credential_id)) };
    }
    return { kind: "ready", keys: usable, signsIn: usable.some(signsIn) };
  }
  const pending = live.find((k) => k.state === "pending");
  if (pending) {
    return {
      kind: "confirm",
      key: pending,
      own: own.has(pending.credential_id),
      fresh: pending.credential_id === i.madeHere,
    };
  }
  const later = live.find((k) => inQuarantine(k, i.nowMs));
  if (later) return { kind: "later", key: later };

  if (!i.fixtures && !i.support.ok) return { kind: "browser" };
  if (i.code) return { kind: "create" };
  return { kind: "start", again: (status.passkeys ?? []).length > 0 };
}

/** Steps that wait for something to happen on the daemon's computer. */
const WAITING = new Set<Step["kind"]>(["start", "create", "confirm", "replace"]);

// How often an open, visible page reads the state (a design choice, not a
// measurement): 3 s while the person looks from the terminal to the page,
// slower for a page left open, since each read takes the board's connection
// for a few short queries.
export const FOLLOW_MS = 3_000;
export const FOLLOW_IDLE_MS = 15_000;
export const FOLLOW_REST_MS = 30_000;
export const FOLLOW_FAST_FOR_MS = 10 * 60_000;

/** Milliseconds until the next read, or null: reading on cannot change anything. */
export function followDelay(kind: Step["kind"], inStepMs: number): number | null {
  if (kind === "signed-out" || kind === "outdated" || kind === "tokenless" || kind === "refused") return null;
  if (kind === "reading") return FOLLOW_MS;
  if (!WAITING.has(kind)) return FOLLOW_REST_MS;
  return inStepMs < FOLLOW_FAST_FOR_MS ? FOLLOW_MS : FOLLOW_IDLE_MS;
}

/** The device's own unlock, as its system calls it. */
export function deviceUnlock(ua: string | null | undefined): string {
  const s = ua ?? "";
  if (/iPhone|iPad|iPod/.test(s)) return "Face ID or Touch ID";
  if (/Windows/.test(s)) return "Windows Hello";
  if (/Mac OS X|Macintosh/.test(s)) return "Touch ID";
  return "this device";
}
