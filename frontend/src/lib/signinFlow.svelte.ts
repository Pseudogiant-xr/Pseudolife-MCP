// The browser side of Console sign-in: the #/signin route a sign-in link
// opens, the sign-in dialog's code form and passkey choice, and the start-up
// check of a pending token an interrupted sign-in left behind. The decisions live in signin.ts;
// this module wires them to fetch, localStorage, the address bar and the UI.

import { accountChanged, api } from "./api/client";
import { holdKeyLink, keyCode, keyLink } from "./keyLink.svelte";
import { DEFAULT_ROUTE } from "./nav";
import { toast } from "./overlay.svelte";
import {
  canMint,
  PENDING_KEY,
  verifyToken,
  currentSignin,
  landingHash,
  LINK_QUESTION,
  MESSAGES,
  redeem,
  redeemPasskey,
  replaceQuestion,
  settlePending,
  signinCapability,
  signinTarget,
  type RedeemResult,
  type SigninDeps,
} from "./signin";
import { sign } from "./maintainerFlow.svelte";
import { readKey, SIGNOUT_KEY, writeKey } from "./storage";
import { reloadAccount, saveToken, ui } from "./state.svelte";
import type { Where } from "./webauthn";

export type Tone = "info" | "warn" | "danger";

export const signinFlow = $state({
  busy: false,
  /** The last outcome worth showing in the dialog, in plain words. */
  message: "",
  tone: "info" as Tone,
  /** Set while a sign-in link waits for the person's go-ahead. */
  question: null as string | null,
  /** Whether that question replaces a working sign-in (else it signs in afresh). */
  replacing: false,
});

function deps(): SigninDeps {
  return {
    fetch: (url, init) => fetch(url, { ...init, redirect: "error", signal: AbortSignal.timeout(15_000) }),
    canReplace: () => !ui.settingsDirty,
    submitting: () => say("Sign-in sent. Closing now won’t stop it. This page will reload if it succeeds."),
    store: { read: readKey, write: writeKey },
    crypto: globalThis.crypto,
    userAgent: typeof navigator === "undefined" ? "" : navigator.userAgent,
  };
}

function say(message: string, tone: Tone = "info"): void {
  signinFlow.message = message;
  signinFlow.tone = tone;
}

let attempt = new AbortController();

export function cancelSignin() {
  attempt.abort();
  attempt = new AbortController();
  answerReplace(false);
}

// Snapshot before the first await, including startup recovery. The submission
// and paste paths recheck this decision inside the cross-tab write lock.
function beginSignin() {
  const signal = attempt.signal;
  const revision = readKey(SIGNOUT_KEY);
  const cancelled = () => signal.aborted || !ui.tokenOpen || accountChanged() || readKey(SIGNOUT_KEY) !== revision;
  return { signal, cancelled };
}

async function ready(cancelled: () => boolean): Promise<boolean> {
  await settleOnStart();
  if (cancelled()) {
    say(MESSAGES.cancelled, "info");
    return false;
  }
  if (readKey(PENDING_KEY)) {
    say(MESSAGES.unconfirmed, "warn");
    return false;
  }
  return true;
}

export async function pasteToken(raw: string) {
  if (signinFlow.busy) return;
  const { cancelled } = beginSignin();
  const token = raw.trim();
  signinFlow.busy = true;
  say("Checking the token…");
  try {
    if (!await ready(cancelled)) return;
    const health = await api.health().catch(() => null);
    if (cancelled()) return say(MESSAGES.cancelled, "info");
    const result = await verifyToken(token, health?.auth, deps().fetch);
    if (cancelled()) return say(MESSAGES.cancelled, "info");
    if (result !== "accepted") {
      say({
        invalid: "Paste just the token without control characters or smart quotes.",
        open: "This Console does not require sign-in. No token was saved.",
        refused: "This Console rejected that token. Check the address and try another sign-in method.",
        unknown: "Could not verify this token. Nothing was saved. Check the connection and retry.",
      }[result], "warn");
      return;
    }
    if (!await saveToken(token, cancelled)) say("Could not change the saved sign-in. Reload and check site storage.", "warn");
  } finally {
    signinFlow.busy = false;
  }
}

let answer: ((ok: boolean) => void) | null = null;

function ask(question: string, replacing: boolean): Promise<boolean> {
  answer?.(false);
  signinFlow.question = question;
  signinFlow.replacing = replacing;
  return new Promise((resolve) => {
    answer = resolve;
  });
}

/** The dialog's Replace / Keep buttons, and closing the dialog (keep). */
export function answerReplace(ok: boolean): void {
  const a = answer;
  answer = null;
  signinFlow.question = null;
  a?.(ok);
}

/** Clear the last outcome when the dialog opens afresh. */
export function resetSigninMessage(): void {
  if (!signinFlow.busy) say("");
}

function finish(r: RedeemResult): void {
  if (r.kind === "signed_in") {
    say(r.principal ? `Signed in as ${r.principal}. Reloading.` : "Signed in. Reloading.");
    ui.accountStale = true;
    reloadAccount();
    return;
  }
  say(r.message, r.kind === "cancelled" ? "info" : r.kind === "unconfirmed" ? "warn" : "danger");
}

/** The dialog's "Sign in with a code". The person typed it here, so nothing is asked first. */
export async function signInWithCode(raw: string): Promise<void> {
  if (signinFlow.busy) return;
  signinFlow.busy = true;
  say("Signing in.");
  try {
    const { cancelled } = beginSignin();
    if (!await ready(cancelled)) return;
    finish(await redeem(raw, { ...deps(), cancelled }));
  } finally {
    signinFlow.busy = false;
  }
}

/**
 * The dialog's key buttons: this device first, or a phone or security key.
 * The person clicked it here, so nothing is asked first, even over a working
 * sign-in.
 */
export async function signInWithPasskey(where: Where = "any", unlock = "your key"): Promise<void> {
  if (signinFlow.busy) return;
  signinFlow.busy = true;
  say(where === "device" ? `Waiting for ${unlock}.` : "Waiting for your key.");
  try {
    const { signal, cancelled } = beginSignin();
    if (!await ready(cancelled)) return;
    const r = await redeemPasskey({ ...deps(), sign: (key) => sign(key, signal, where), cancelled });
    if (r.kind === "cancelled" && !ui.tokenOpen) return;
    finish(r);
  } finally {
    signinFlow.busy = false;
  }
}

/**
 * A sign-in link (#/signin?code=…&to=…): the code leaves the address bar at
 * once, the Console lands on the target (an allowed route) or the default,
 * and the sign-in runs in the dialog. A browser already signed in is asked
 * before the link replaces that sign-in.
 */
export function takeSigninRoute(): void {
  const { code, to } = ui.query;
  // The link `pseudolife-mcp maintainer setup` prints also carries a one-time
  // key code: it lands on the keys, whatever it says of the target.
  const key = keyCode(ui.query.key);
  if (key) {
    holdKeyLink(key, code ?? "");
    ui.query = { section: "passkeys" };
    history.replaceState(history.state, "", "#/settings?section=passkeys");
    ui.route = "settings";
    void openKeyLink();
    return;
  }
  const target = signinTarget(to);
  history.replaceState(history.state, "", landingHash(target));
  ui.route = target ?? DEFAULT_ROUTE;
  ui.query = {};
  ui.tokenOpen = true;
  if (code) void signInWithLink(code);
}

/**
 * A key link in a browser that is signed in needs no sign-in, and keeps the
 * one it has. Otherwise its sign-in code is used first.
 */
async function openKeyLink(): Promise<void> {
  await settleOnStart();
  const current = await currentSignin(deps());
  // An unreachable daemon: the page keeps asking, and a 401 comes back here.
  if (current && current.state !== "refused") return;
  useKeyLinkSignin();
}

/**
 * This browser is not signed in and a key link is in hand: sign in with its
 * code, once. The daemon can go on accepting a sign-in for some seconds after
 * the key behind it was removed, so this also runs when that sign-in ends.
 */
export function useKeyLinkSignin(): boolean {
  const code = keyLink.signin;
  if (!keyLink.code || signinFlow.busy) return false;
  keyLink.signin = "";
  ui.tokenOpen = true;
  if (code) void signInWithLink(code, true);
  return true;
}

async function signInWithLink(code: string, forKey = false): Promise<void> {
  if (signinFlow.busy) return;
  signinFlow.busy = true;
  say("Signing in.");
  // Closing the dialog cancels the link: checked after every wait, so a
  // closed dialog never gets a question or a redemption later.
  const { cancelled } = beginSignin();
  try {
    if (!await ready(cancelled)) return;
    let health: unknown = null;
    try {
      health = await api.health();
      if (cancelled()) return say(MESSAGES.cancelled, "info");
    } catch {
      say("The daemon did not answer, so this link could not sign in. Check that it is running, then open the link again.", "danger");
      return;
    }
    const cap = signinCapability(health);
    if (!cap?.link) {
      say(
        cap
          ? "This daemon does not offer sign-in with a link. Use Advanced below."
          : "This daemon cannot sign in with a link yet: it needs an update. Use Advanced below meanwhile.",
        "warn",
      );
      return;
    }
    if (!canMint(globalThis.crypto)) {
      say(MESSAGES.unsupported, "warn");
      return;
    }
    const current = await currentSignin(deps());
    if (cancelled()) return say(MESSAGES.cancelled, "info");
    // Always a click before a link signs in: a link someone else sent must
    // not sign this browser in as them (login CSRF), and must not replace a
    // working sign-in.
    const replacing = !!current && current.state !== "refused";
    say("");
    const go = await ask(
      replacing ? replaceQuestion(current.state === "works" ? current.principal : null) : LINK_QUESTION,
      replacing,
    );
    if (cancelled()) return say(MESSAGES.cancelled, "info");
    if (!go) {
      ui.tokenOpen = false;
      if (replacing) toast("Kept this browser's sign-in. The link was not used.", "info");
      return;
    }
    say("Signing in.");
    const r = await redeem(code, { ...deps(), cancelled });
    if (forKey && r.kind === "refused" && r.reason === "refused") return say(MESSAGES.keyLinkRefused, "warn");
    finish(r);
  } finally {
    signinFlow.busy = false;
  }
}

let settling: Promise<void> | null = null;

/**
 * On start: settle a pending token an interrupted sign-in left behind. Runs
 * once per page load; a sign-in started meanwhile waits for it, so the two
 * never race over the pending key.
 */
export function settleOnStart(): Promise<void> {
  settling ??= (async () => {
    const r = await settlePending(deps());
    if (r === "promoted") {
      ui.accountStale = true;
      reloadAccount();
    } else if (r === "dropped") {
      toast("An earlier sign-in was not restored. Check Signed-in browsers for any session it created.", "warn", 6000);
    }
  })().catch(() => undefined);
  return settling;
}
