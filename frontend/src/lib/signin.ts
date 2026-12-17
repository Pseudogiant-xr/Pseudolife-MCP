// Console sign-in with a one-time code (docs/specs/2026-11-02-console-owner-signin.md,
// sections 3 and 4). The browser mints its own credential, keeps it as a
// pending token, and sends only its SHA-256 with the code to
// POST /api/console/session. Only a confirmed success moves the pending token
// into "pl_token", so a refused or expired code never touches a working
// sign-in. Everything here takes its fetch, storage and crypto as arguments
// so the state machine is testable without a browser.

import { ApiError } from "./api/client";
import { failureLine } from "./maintainer";
import { findNav, resolveRoute } from "./nav";
import { changeSignin, TOKEN_KEY } from "./storage";
import { b64urlEncode, CeremonyError, webauthnSupport, type AssertionJSON, type WebAuthnEnv } from "./webauthn";

/** Where a minted token waits until the daemon confirms its session. */
export const PENDING_KEY = "pl_token_pending";
/** Mint time and a digest binding this attempt to the sign-in it would replace. */
export const PENDING_AT_KEY = "pl_token_pending_at";
/**
 * How long a pending token the daemon refuses is kept and asked about again:
 * the daemon's redemption runs inside a 5 s connect and a 5 s statement
 * timeout, so a refusal seen before then may be a sign-in still committing
 * (a design bound from those timeouts, not a measurement).
 */
export const SETTLE_GRACE_MS = 20_000;

export const SESSION_PATH = "/api/console/session";
export const PASSKEY_CHALLENGE_PATH = "/api/console/passkey-challenge";
export const PASSKEY_BIND_PATH = "/api/console/passkey-bind";
export const SESSIONS_PATH = "/api/console/sessions";
export const REVOKE_PATH = "/api/console/sessions/revoke";

// Sign-in codes come from the pairing-code generator (principals.py):
// 12 Crockford base32 characters, shown as XXXX-XXXX-XXXX.
export const CODE_ALPHABET = "0123456789ABCDEFGHJKMNPQRSTVWXYZ";
export const CODE_LENGTH = 12;
const LOOKALIKES: Record<string, string> = { O: "0", I: "1", L: "1" };

/**
 * The 12-character canonical form of a typed code, or null when it is not
 * one. Case, dashes and whitespace are ignored, and O reads as 0, I and L as
 * 1, exactly as the daemon's normalize_pairing_code reads them.
 */
export function normalizeCode(text: string | null | undefined): string | null {
  if (typeof text !== "string") return null;
  const code = text
    .replace(/[\s-]+/g, "")
    .toUpperCase()
    .replace(/[OIL]/g, (c) => LOOKALIKES[c] ?? c);
  if (code.length !== CODE_LENGTH) return null;
  for (const c of code) if (!CODE_ALPHABET.includes(c)) return null;
  return code;
}

/** "ABCD-EFGH-JKMN" for a canonical code. */
export function formatCode(code: string): string {
  return code.match(/.{1,4}/g)?.join("-") ?? code;
}

// ---- capability ------------------------------------------------------------

export interface SigninCapability {
  link: boolean;
  passkey: boolean;
}

/**
 * What /health says this daemon offers, or null when it says nothing (an
 * older daemon): then only the pasted token works. Capability is read from
 * here only, never guessed from a 401, 404 or 501.
 */
export function signinCapability(health: unknown): SigninCapability | null {
  if (!health || typeof health !== "object") return null;
  const c = (health as { console_signin?: unknown }).console_signin;
  if (!c || typeof c !== "object") return null;
  const { link, passkey } = c as { link?: unknown; passkey?: unknown };
  return { link: link === true, passkey: passkey === true };
}

/**
 * Whether the dialog offers "Sign in with your passkey": the daemon says it
 * signs in with passkeys, and this page can run a passkey ceremony (a secure
 * context with WebAuthn). The demo's fixture mode needs no browser support.
 */
export function passkeyOffered(cap: SigninCapability | null, env: WebAuthnEnv | null, fixtures = false): boolean {
  if (cap?.passkey !== true) return false;
  return fixtures || (!!env && webauthnSupport(env).ok);
}

/**
 * What the sign-in dialog offers: the code form only when the daemon says it
 * redeems links, a passkey only when it says so and this page can use one
 * (`env`; none given, none offered), and otherwise the pasted token alone,
 * opened rather than tucked under Advanced.
 */
export function signinChoices(
  cap: SigninCapability | null,
  env: WebAuthnEnv | null = null,
  fixtures = false,
): { code: boolean; passkey: boolean; pasteOnly: boolean } {
  const code = cap?.link === true;
  const passkey = passkeyOffered(cap, env, fixtures);
  return { code, passkey, pasteOnly: !code && !passkey };
}

// ---- the link -----------------------------------------------------------------

/**
 * The route a sign-in link may land on: a sidebar route or one of the
 * classic aliases the router already accepts, resolved; anything else is
 * ignored (null), so a link cannot send the Console somewhere unexpected.
 */
export function signinTarget(to: string | null | undefined): string | null {
  if (typeof to !== "string" || !to) return null;
  const id = resolveRoute(to);
  return findNav(id) ? id : null;
}

/** The hash a finished sign-in lands on: the target, else the default route. */
export function landingHash(target: string | null): string {
  return target ? `#/${target}` : "#/";
}

// ---- crypto -------------------------------------------------------------------

/** Lowercase hex of a byte buffer. */
export function toHex(buf: ArrayBuffer | Uint8Array): string {
  const bytes = buf instanceof Uint8Array ? buf : new Uint8Array(buf);
  let out = "";
  for (const b of bytes) out += b.toString(16).padStart(2, "0");
  return out;
}

/** True when this page can mint and hash a token (a secure context). */
export function canMint(c: Crypto | undefined): c is Crypto {
  return !!c && typeof c.getRandomValues === "function" && !!c.subtle && typeof c.subtle.digest === "function";
}

/** 32 random bytes as unpadded base64url (43 characters). */
export function mintToken(c: Crypto): string {
  const bytes = new Uint8Array(32);
  c.getRandomValues(bytes);
  return b64urlEncode(bytes);
}

/** SHA-256 of the token's UTF-8 bytes, lowercase hex, as the daemon stores it. */
export async function sha256Hex(c: Crypto, text: string): Promise<string> {
  return toHex(await c.subtle.digest("SHA-256", new TextEncoder().encode(text)));
}

// ---- the label ----------------------------------------------------------------

/** "Firefox on Windows": how Settings lists this browser. At most 64 characters. */
export function browserLabel(ua: string | null | undefined): string {
  const s = ua ?? "";
  const browser = /Edg(e|A|iOS)?\//.test(s)
    ? "Edge"
    : /OPR\/|Opera/.test(s)
      ? "Opera"
      : /Firefox\/|FxiOS\//.test(s)
        ? "Firefox"
        : /Chrome\/|CriOS\/|Chromium\//.test(s)
          ? "Chrome"
          : /Safari\//.test(s)
            ? "Safari"
            : "";
  const os = /Windows/.test(s)
    ? "Windows"
    : /Android/.test(s)
      ? "Android"
      : /iPhone|iPod/.test(s)
        ? "iPhone"
        : /iPad/.test(s)
          ? "iPad"
          : /CrOS/.test(s)
            ? "ChromeOS"
            : /Mac OS X|Macintosh/.test(s)
              ? "macOS"
              : /Linux|X11/.test(s)
                ? "Linux"
                : "";
  const label = browser && os ? `${browser} on ${os}` : browser || (os ? `A browser on ${os}` : "A browser");
  return label.slice(0, 64);
}

// ---- the state machine -------------------------------------------------------

export interface KeyStore {
  read(key: string): string;
  write(key: string, value: string): void;
}

export interface SigninDeps {
  fetch: (url: string, init: RequestInit) => Promise<Response>;
  store: KeyStore;
  crypto: Crypto | undefined;
  userAgent: string;
  cancelled?: () => boolean;
  submitting?: () => void;
  canReplace?: () => boolean;
  /** Milliseconds since the epoch (Date.now when absent). */
  now?: () => number;
  /** Wait before asking again (setTimeout when absent). */
  sleep?: (ms: number) => Promise<void>;
}

const nowOf = (deps: Pick<SigninDeps, "now">): number => (deps.now ?? Date.now)();
const sleepOf = (deps: Pick<SigninDeps, "sleep">, ms: number): Promise<void> =>
  (deps.sleep ?? ((t: number) => new Promise<void>((resolve) => setTimeout(resolve, t))))(ms);

export function dropPending(store: KeyStore, token: string): void {
  if (store.read(PENDING_KEY) !== token) return;
  store.write(PENDING_KEY, "");
  store.write(PENDING_AT_KEY, "");
}

export type RefusalReason =
  | "bad_code"
  | "refused"
  | "forbidden_origin"
  | "rate_limited"
  | "unavailable"
  | "not_completed"
  | "passkey_unavailable"
  | "no_answer"
  | "ceremony"
  | "http";

export type RedeemResult =
  | { kind: "signed_in"; principal: string | null }
  /** Nothing changed: pl_token is untouched and no pending token is left. */
  | { kind: "refused"; reason: RefusalReason; message: string }
  /** The answer was lost and the daemon could not be asked: the pending
   *  token is kept, and the next start of the Console settles it. */
  | { kind: "unconfirmed"; message: string }
  /** This page cannot mint a token (not a secure context). */
  | { kind: "unsupported"; message: string }
  /** The person closed the passkey prompt: nothing was sent or changed. */
  | { kind: "cancelled"; message: string };

export const MESSAGES = {
  badCode: "A sign-in code has 12 letters and digits, like ABCD-EFGH-JKMN. Check it and try again.",
  refused: "That code has expired, was already used, was mistyped, or was made for another address. Check the address or create a new code in Console Settings.",
  forbiddenOrigin: "This code was made for another address of this Console. Use the address shown with the code.",
  rateLimited: "Too many sign-in attempts in a short time. Try again in a minute.",
  unavailable:
    "This daemon cannot sign browsers in right now. Refresh to check again.",
  notCompleted: "Sign-in did not complete. Create a fresh code in Console Settings and try again.",
  unconfirmed:
    "The daemon did not answer, so this sign-in is not confirmed yet. The Console checks again when you reload it.",
  unsupported:
    "Sign-in needs this Console at https or on this machine (localhost); open it there, or use Advanced.",
  cancelled: "Sign-in cancelled.",
  passkeyForbiddenOrigin:
    "Passkey sign-in works at your Console's HTTPS address; open the Console there, or sign in with a code.",
  passkeyRefused: "The passkey sign-in was not accepted. Try again; if it keeps failing, sign in with a code.",
  passkeyUnavailable:
    'No passkey is ready for sign-in here. Use a code or a client token, then check Console Settings → Your passkeys. An active key may need “Use this passkey to sign in”.',
  passkeyNoAnswer: "The daemon did not answer, so nothing changed. Check that it is running, then try again.",
  passkeyNotCompleted: "The passkey sign-in did not complete. Try again; if it keeps failing, sign in with a code.",
} as const;

export type Probe =
  | { state: "works"; principal: string | null }
  | { state: "refused" }
  | { state: "unknown" };

export function validSessions(value: unknown): value is ConsoleSessions {
  if (!value || typeof value !== "object" || "error" in value) return false;
  const r = value as Partial<ConsoleSessions>;
  return typeof r.operator === "boolean" && (r.available === undefined || typeof r.available === "boolean") &&
    Array.isArray(r.sessions) && r.sessions.every((s) =>
      s && typeof s.session_id === "string" && s.session_id && typeof s.principal === "string" &&
      typeof s.current === "boolean" && typeof s.label === "string" && typeof s.method === "string" &&
      typeof s.created_at === "number" && typeof s.expires_at === "number");
}

function bearer(token: string): RequestInit {
  return {
    method: "GET", headers: { Accept: "application/json", Authorization: "Bearer " + token },
    cache: "no-store", credentials: "same-origin", redirect: "error",
  };
}

/** A tokenless daemon answers even for garbage. Require fresh health and a protected read. */
export async function verifyToken(token: string, auth: boolean | undefined, get: SigninDeps["fetch"]) {
  if (!token || /[\x00-\x1f\x7f\u0100-\uffff]/.test(token)) return "invalid";
  if (auth !== true) return auth === false ? "open" : "unknown";
  try {
    let res = await get(SESSIONS_PATH, bearer(token));
    if (res.status === 503 && errorOf(await readJson(res)) === "signin_unavailable") {
      // The session table can be offline while local configuration still works.
      const control = await get("/api/config", { cache: "no-store", redirect: "error" });
      if (control.status !== 401) return "unknown";
      const settings = await get("/api/config", bearer(token));
      if (settings.status === 401) return "refused";
      const body = settings.ok ? await readJson(settings) : null;
      return body && typeof body === "object" && "groups" in body && Array.isArray(body.groups) && !("error" in body)
        ? "accepted" : "unknown";
    }
    const legacy = res.status === 404;
    if (legacy) res = await get("/api/overview", bearer(token));
    if (res.status === 401) return "refused";
    if (!res.ok) return "unknown";
    const body = await readJson(res);
    if (legacy) return body && typeof body === "object" && "counts" in body && "health" in body && !("error" in body)
      ? "accepted" : "unknown";
    if (!validSessions(body)) return "unknown";
    if (body.available === false) {
      const control = await get(SESSIONS_PATH, { cache: "no-store", redirect: "error" });
      return control.status === 401 ? "accepted" : "unknown";
    }
    return "accepted";
  } catch {
    return "unknown";
  }
}

/** Probe only the supplied credential. An unavailable session store cannot confirm a mint. */
export async function probeToken(token: string, deps: Pick<SigninDeps, "fetch">): Promise<Probe> {
  let res: Response;
  try {
    res = await deps.fetch(SESSIONS_PATH, bearer(token));
  } catch {
    return { state: "unknown" };
  }
  if (res.status === 401) return { state: "refused" };
  if (!res.ok) return { state: "unknown" };
  const body = await readJson(res);
  if (!validSessions(body) || body.available === false) return { state: "unknown" };
  return { state: "works", principal: currentPrincipal(body) };
}

function currentPrincipal(body: unknown): string | null {
  const sessions = (body as { sessions?: unknown } | null)?.sessions;
  if (!Array.isArray(sessions)) return null;
  const mine = sessions.find((s) => s && typeof s === "object" && (s as { current?: unknown }).current === true) as
    | { principal?: unknown }
    | undefined;
  return typeof mine?.principal === "string" && mine.principal ? mine.principal : null;
}

async function readJson(res: Response): Promise<unknown> {
  try {
    const text = await res.text();
    return text ? (JSON.parse(text) as unknown) : null;
  } catch {
    return null;
  }
}

const changed = "The saved sign-in changed. Reload this tab to check the current account.";
const storageFailed = "This browser could not save your sign-in. Allow site storage and retry.";

function uncertain(message: string): RedeemResult {
  return { kind: "unconfirmed", message };
}

function promote(deps: SigninDeps, token: string, previous: string, principal: string | null): RedeemResult {
  const { store } = deps;
  if (deps.canReplace?.() === false) return uncertain(MESSAGES.unconfirmed);
  if (store.read(PENDING_KEY) !== token) return uncertain(changed);
  if (store.read(TOKEN_KEY) !== previous) {
    dropPending(store, token);
    return uncertain(changed);
  }
  store.write(TOKEN_KEY, token);
  if (store.read(TOKEN_KEY) !== token) return uncertain(storageFailed);
  dropPending(store, token);
  return { kind: "signed_in", principal };
}

function refusal(status: number, code: string): { reason: RefusalReason; message: string } {
  if (status === 400 || code === "signin_refused") return { reason: "refused", message: MESSAGES.refused };
  if (status === 403 && code === "forbidden_origin") return { reason: "forbidden_origin", message: MESSAGES.forbiddenOrigin };
  if (status === 429) return { reason: "rate_limited", message: MESSAGES.rateLimited };
  return {
    reason: "http",
    message: `The daemon refused the sign-in (HTTP ${status}${code ? `, ${code}` : ""}). Reload the Console and try again.`,
  };
}

type Refuse = (status: number, code: string, body: unknown) => { reason: RefusalReason; message: string };

function errorOf(body: unknown): string {
  const e = (body as { error?: unknown } | null)?.error;
  return typeof e === "string" ? e : "";
}

/**
 * POST /api/console/session for the pending token (already stored) and read
 * the answer, for the code and the passkey alike:
 * - 200 with the session's principal: the pending token becomes "pl_token";
 * - a definite refusal (any 4xx): the pending token is dropped and
 *   "pl_token" is untouched, and `refuse` words it;
 * - an ambiguous answer (no response, any 5xx, a 200 without a body): the
 *   pending token is tested on a bearer-gated read and promoted only if it
 *   works; if the daemon cannot be asked either, it stays pending. The
 *   daemon's 503 signin_unavailable is ambiguous too: it answers that when
 *   redeeming raised, so the session may exist.
 */
async function postSession(
  token: string,
  previous: string,
  body: Record<string, unknown>,
  deps: SigninDeps,
  refuse: Refuse,
  notCompleted: string,
): Promise<RedeemResult> {
  return changeSignin(() => submitSession(token, previous, body, deps, refuse, notCompleted), uncertain(changed));
}

async function submitSession(
  token: string,
  previous: string,
  body: Record<string, unknown>,
  deps: SigninDeps,
  refuse: Refuse,
  notCompleted: string,
): Promise<RedeemResult> {
  const { store } = deps;
  if (!canMint(deps.crypto)) return uncertain(storageFailed);
  const metadata = String(nowOf(deps)) + ":" + await sha256Hex(deps.crypto, token + ":" + previous);
  if (deps.cancelled?.() || deps.canReplace?.() === false) return { kind: "cancelled", message: MESSAGES.cancelled };
  if (store.read(TOKEN_KEY) !== previous || store.read(PENDING_KEY)) return uncertain(changed);
  store.write(PENDING_AT_KEY, metadata);
  if (store.read(PENDING_AT_KEY) !== metadata) return uncertain(storageFailed);
  store.write(PENDING_KEY, token);
  if (store.read(PENDING_KEY) !== token) return uncertain(storageFailed);
  let res: Response | null = null;
  try {
    deps.submitting?.();
    // Pre-auth: no Authorization header, even when this browser holds a token.
    res = await deps.fetch(SESSION_PATH, {
      method: "POST",
      headers: { Accept: "application/json", "Content-Type": "application/json" },
      body: JSON.stringify(body),
      cache: "no-store",
      credentials: "same-origin",
    });
  } catch {
    res = null;
  }

  const ifRefused = { reason: "not_completed" as RefusalReason, message: notCompleted };
  if (res) {
    const answer = await readJson(res);
    const errCode = errorOf(answer);
    if (res.ok) {
      const principal = (answer as { principal?: unknown } | null)?.principal;
      if (typeof principal === "string" && principal) {
        return promote(deps, token, previous, principal);
      }
      // A 200 without the session's body is an answer we cannot read: test it.
    } else if (res.status >= 400 && res.status < 500) {
      dropPending(deps.store, token);
      return { kind: "refused", ...refuse(res.status, errCode, answer) };
    } else if (errCode === "signin_unavailable") {
      return settleToken(token, deps, previous, { reason: "unavailable", message: MESSAGES.unavailable });
    }
  }
  return settleToken(token, deps, previous, ifRefused);
}

/** Redeem a typed or linked code (see postSession for the outcomes). */
export async function redeem(rawCode: string, deps: SigninDeps): Promise<RedeemResult> {
  const code = normalizeCode(rawCode);
  if (!code) return { kind: "refused", reason: "bad_code", message: MESSAGES.badCode };
  if (!canMint(deps.crypto)) return { kind: "unsupported", message: MESSAGES.unsupported };

  const previous = deps.store.read(TOKEN_KEY);
  const token = mintToken(deps.crypto);
  const tokenSha = await sha256Hex(deps.crypto, token);
  return postSession(
    token,
    previous,
    { code, token_sha256: tokenSha, label: browserLabel(deps.userAgent) },
    deps,
    (status, errCode) => refusal(status, errCode),
    MESSAGES.notCompleted,
  );
}

// ---- the passkey -------------------------------------------------------------

/** The passkey's step: sign the daemon's request options (webauthn.ts getAssertion). */
export type SignAssertion = (publicKey: unknown) => Promise<AssertionJSON>;

interface PasskeyChallenge {
  payload: string;
  mac: string;
  publicKey: Record<string, unknown>;
}

function passkeyRefusal(status: number, code: string, _body: unknown, step: "challenge" | "session") {
  if (code === "passkey_signin_unavailable" || (status === 409 && step === "session")) {
    return { reason: "passkey_unavailable" as const, message: MESSAGES.passkeyUnavailable };
  }
  if (status === 403 && code === "forbidden_origin") {
    return { reason: "forbidden_origin" as const, message: MESSAGES.passkeyForbiddenOrigin };
  }
  if (status === 429) return { reason: "rate_limited" as const, message: MESSAGES.rateLimited };
  if (step === "session" && (status === 400 || code === "signin_refused")) {
    return { reason: "refused" as const, message: MESSAGES.passkeyRefused };
  }
  if (step === "challenge" && code === "signin_unavailable") {
    return { reason: "unavailable" as const, message: MESSAGES.unavailable };
  }
  return {
    reason: "http" as const,
    message: `The daemon refused the passkey sign-in (HTTP ${status}${code ? `, ${code}` : ""}). Reload the Console and try again.`,
  };
}

/**
 * Sign in with a passkey (spec section 5). The token is minted first and
 * only its SHA-256 goes into the challenge, so the signature names exactly
 * the token the session will accept. Nothing is stored until the passkey has
 * signed: a refused challenge or a closed prompt leaves this browser as it
 * was. From just before the signed POST the token is the pending one, and
 * the answer is read exactly as a code's (postSession).
 */
export async function redeemPasskey(
  deps: SigninDeps & { sign: SignAssertion },
): Promise<RedeemResult> {
  // The dialog closed meanwhile: stop before the passkey prompt opens and
  // before anything is posted, with nothing changed.
  const stopped = (): boolean => !!deps.cancelled?.();
  if (!canMint(deps.crypto)) return { kind: "unsupported", message: MESSAGES.unsupported };
  const previous = deps.store.read(TOKEN_KEY);
  const token = mintToken(deps.crypto);
  const tokenSha = await sha256Hex(deps.crypto, token);

  // Step 1: the challenge. No session can exist yet, so every failure here
  // is definite, a lost answer included.
  let res: Response;
  try {
    res = await deps.fetch(PASSKEY_CHALLENGE_PATH, {
      method: "POST",
      headers: { Accept: "application/json", "Content-Type": "application/json" },
      body: JSON.stringify({ token_sha256: tokenSha, label: browserLabel(deps.userAgent) }),
      cache: "no-store",
      credentials: "same-origin",
    });
  } catch {
    return { kind: "refused", reason: "no_answer", message: MESSAGES.passkeyNoAnswer };
  }
  const answer = await readJson(res);
  if (!res.ok) return { kind: "refused", ...passkeyRefusal(res.status, errorOf(answer), answer, "challenge") };
  const ch = answer as Partial<PasskeyChallenge> | null;
  if (!ch || typeof ch.payload !== "string" || typeof ch.mac !== "string" || !ch.publicKey || typeof ch.publicKey !== "object") {
    const code = errorOf(answer);
    return { kind: "refused", ...passkeyRefusal(res.status, code || "invalid_response", answer, "challenge") };
  }

  if (stopped()) return { kind: "cancelled", message: MESSAGES.cancelled };

  // Step 2: the passkey signs. A closed prompt is the person's choice, said quietly.
  let assertion: AssertionJSON;
  try {
    assertion = await deps.sign(ch.publicKey);
  } catch (e) {
    if (e instanceof CeremonyError && e.code === "cancelled") return { kind: "cancelled", message: MESSAGES.cancelled };
    const message =
      e instanceof CeremonyError ? e.message : "The passkey prompt failed before anything was sent. Try again.";
    return { kind: "refused", reason: "ceremony", message };
  }

  if (stopped()) return { kind: "cancelled", message: MESSAGES.cancelled };

  // Step 3: the signed session request, for the token now kept as pending.
  return postSession(
    token,
    previous,
    { payload: ch.payload, mac: ch.mac, assertion },
    deps,
    (status, errCode, body) => passkeyRefusal(status, errCode, body, "session"),
    MESSAGES.passkeyNotCompleted,
  );
}

async function settleToken(
  token: string,
  deps: SigninDeps,
  previous: string,
  ifRefused: { reason: RefusalReason; message: string } = { reason: "not_completed", message: MESSAGES.notCompleted },
): Promise<RedeemResult> {
  // A refusal soon after the token was minted may be a redemption still
  // committing on the daemon: ask again, backing off, until the grace has
  // passed, and only then drop the token (its code is spent or expired).
  const minted = Number(deps.store.read(PENDING_AT_KEY).split(":")[0]);
  let wait = 1_000;
  for (;;) {
    if (deps.store.read(TOKEN_KEY) !== previous) {
      dropPending(deps.store, token);
      return uncertain(changed);
    }
    const probe = await probeToken(token, deps);
    if (probe.state === "works") {
      if (!probe.principal) return uncertain(MESSAGES.unconfirmed);
      return promote(deps, token, previous, probe.principal);
    }
    if (probe.state === "unknown") return { kind: "unconfirmed", message: MESSAGES.unconfirmed };
    const left = Number.isFinite(minted) && minted > 0 && minted <= nowOf(deps) ? minted + SETTLE_GRACE_MS - nowOf(deps) : 0;
    if (left <= 0) {
      dropPending(deps.store, token);
      return { kind: "refused", ...ifRefused };
    }
    await sleepOf(deps, Math.min(wait, left));
    wait *= 2;
  }
}

export type PendingSettle = "none" | "promoted" | "dropped" | "kept";

/**
 * On start: a pending token left by an interrupted sign-in is tested and
 * promoted if it works, dropped if the daemon refuses it, and kept for the
 * next start if the daemon cannot be asked.
 */
export async function settlePending(deps: SigninDeps): Promise<PendingSettle> {
  const token = deps.store.read(PENDING_KEY);
  if (!token) return "none";
  const previous = deps.store.read(TOKEN_KEY);
  return changeSignin<PendingSettle>(async () => {
    if (deps.store.read(PENDING_KEY) !== token) return "none";
    // Older tabs may have changed or removed access while this page was gone.
    // A legacy timestamp alone cannot establish consent to replace it.
    const [, digest] = deps.store.read(PENDING_AT_KEY).split(":");
    if (!canMint(deps.crypto)) return "kept";
    if (!digest || digest !== await sha256Hex(deps.crypto, token + ":" + previous)) {
      dropPending(deps.store, token);
      return "dropped";
    }
    const r = await settleToken(token, deps, previous);
    return r.kind === "signed_in" ? "promoted" : r.kind === "refused" ? "dropped" : "kept";
  }, "kept");
}

/** Whether this browser's current token works, and as whom, before a link replaces it. */
export async function currentSignin(deps: Pick<SigninDeps, "fetch" | "store">): Promise<Probe | null> {
  const token = deps.store.read(TOKEN_KEY);
  if (!token) return null;
  return probeToken(token, deps);
}

/**
 * The question asked before a link signs a browser in that holds no working
 * sign-in: a link someone else sent could otherwise sign this browser in as
 * them without a click.
 */
export const LINK_QUESTION =
  "Sign in to this Console with the link you opened? Continue only if you asked for it yourself.";

/** The question asked before a link replaces a working sign-in. */
export function replaceQuestion(principal: string | null): string {
  return `This browser is already signed in as ${principal ?? "another account"}. Replace that sign-in?`;
}

// ---- "Use this passkey to sign in" (Settings, Your passkeys) ------------------

/** What the bind action is for, under its button. */
export const BIND_EXPLAINER =
  "Choose an active signing key to use for future sign-ins to this account. Only the bank owner can do this.";

export interface BindResult {
  credential_id: string;
  signs_in_as: string;
}

export function bindSuccess(r: BindResult): string {
  return `This passkey now signs the Console in as ${r.signs_in_as}.`;
}

const BIND_FAILURE = "The passkey was not set to sign in";

/**
 * Why binding failed, as a toast line. The maintainer routes' codes keep
 * their maintainer.ts wording, except two that mean something specific here.
 */
export function bindFailureLine(e: unknown): string {
  if (e instanceof ApiError) {
    const reason = (e.body as { reason?: unknown } | null)?.reason;
    if (e.code === "principal_not_allowed" && reason === "not_owner") {
      return BIND_FAILURE + ". Only the bank owner's sign-in can do this. Switch accounts and try again.";
    }
    if (e.code === "unauthorized" || e.status === 401) {
      return `${BIND_FAILURE}: this Console's sign-in was not accepted. Sign in again, then try again.`;
    }
  }
  return failureLine(BIND_FAILURE, e);
}

// ---- Settings' list ---------------------------------------------------------

export interface ConsoleSession {
  session_id: string;
  principal: string;
  method: "link" | "passkey" | string;
  label: string;
  created_at: number;
  last_used_at: number | null;
  expires_at: number;
  current: boolean;
}

export interface ConsoleSessions {
  sessions: ConsoleSession[];
  /** False: this Console was signed in from a paired machine's token, so
   *  it cannot change the daemon's settings. */
  operator: boolean;
  /** False when this daemon cannot hold sessions (no token, no Postgres bank). */
  available?: boolean;
}

export function methodText(method: string): string {
  if (method === "link") return "sign-in code";
  if (method === "passkey") return "passkey";
  return method;
}

/** This browser first, then the most recently used. */
export function sortSessions(list: ConsoleSession[]): ConsoleSession[] {
  return [...list].sort(
    (a, b) =>
      Number(b.current) - Number(a.current) ||
      (b.last_used_at ?? b.created_at) - (a.last_used_at ?? a.created_at),
  );
}
