// The codes of the link `pseudolife-mcp maintainer setup` prints on the
// daemon's computer: a one-time key code and, beside it, a sign-in code for a
// browser that is not signed in. They arrive in the link's fragment, leave
// the address bar before anything renders, and stay in this tab's memory:
// never in the DOM, in localStorage or in a log. Signing in reloads the page;
// the codes cross that one reload in sessionStorage, which the reloaded page
// empties before it does anything else.

/** The daemon refuses a key code after ten minutes (BOOTSTRAP_TTL). */
export const KEY_LINK_MS = 10 * 60_000;
const CARRY_KEY = "pl_key_link";

export interface KeyLink {
  /** The key code, canonical; empty when none is in hand. */
  code: string;
  /** The link's sign-in code, until it is used. */
  signin: string;
  /** When this tab got them, in ms. */
  at: number;
  /** Typed by hand rather than opened as a link. */
  typed: boolean;
}

/** The canonical 10-character key code, or empty when it cannot be one. */
export function keyCode(text: string | null | undefined): string {
  const code = (text ?? "").replace(/[\s-]/g, "").toUpperCase();
  return /^[A-Z0-9]{10}$/.test(code) ? code : "";
}

const none = (): KeyLink => ({ code: "", signin: "", at: 0, typed: false });

function session(): Storage | null {
  try {
    return typeof sessionStorage === "undefined" ? null : sessionStorage;
  } catch {
    return null;
  }
}

function takeCarried(now = Date.now()): KeyLink {
  const store = session();
  try {
    const raw = store?.getItem(CARRY_KEY);
    store?.removeItem(CARRY_KEY);
    if (!raw) return none();
    const v = JSON.parse(raw) as Partial<KeyLink>;
    const code = keyCode(v.code);
    if (!code || typeof v.at !== "number" || v.at > now || now - v.at > KEY_LINK_MS) return none();
    // The sign-in code was just used or refused; it is never carried.
    return { code, signin: "", at: v.at, typed: v.typed === true };
  } catch {
    return none();
  }
}

export const keyLink = $state<KeyLink & {
  /** Why the last code did not work: the link's, or one typed by hand. */
  dead: "" | "link" | "typed";
}>({ ...takeCarried(), dead: "" });

export function holdKeyLink(code: string, signin = "", typed = false): void {
  Object.assign(keyLink, { code, signin, at: Date.now(), typed, dead: "" });
}

/** Forget the codes; `dead` when the daemon would not take the key code. */
export function dropKeyLink(dead = false): void {
  Object.assign(keyLink, none(), { dead: dead ? (keyLink.typed ? "typed" : "link") : "" });
}

/** Just before a reload that changes who is signed in. */
export function carryKeyLink(): void {
  if (!keyLink.code) return;
  try {
    session()?.setItem(CARRY_KEY, JSON.stringify({ code: keyLink.code, at: keyLink.at, typed: keyLink.typed }));
  } catch {
    // The person can type the code: the terminal still shows it.
  }
}
