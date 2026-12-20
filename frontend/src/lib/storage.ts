// localStorage wrappers. Preserve the existing token and theme keys on upgrade.
// Storage can be unavailable in a private window or with site data blocked.

export const TOKEN_KEY = "pl_token";
// Non-secret revision only. A confirmed sign-out invalidates earlier decisions
// even while the old bearer is still needed to revoke or retry in another tab.
export const SIGNOUT_KEY = "pl_signout_revision";
export const THEME_KEY = "pl_theme";

export function readKey(key: string): string {
  try {
    return localStorage.getItem(key) ?? "";
  } catch {
    return "";
  }
}

export function writeKey(key: string, value: string): void {
  try {
    if (value) localStorage.setItem(key, value);
    else localStorage.removeItem(key);
  } catch {
    // Not persisted; the in-memory value still applies for this tab.
  }
}

/** Coordinate the read/check/write sequence across tabs. Never queue an old
 * decision behind another tab's sign-in. Storage is still checked at commit. */
export async function changeSignin<T>(work: () => Promise<T>, conflict: T): Promise<T> {
  if (typeof navigator === "undefined" || !navigator.locks) return work();
  return navigator.locks.request("console-signin", { ifAvailable: true }, (lock) =>
    lock ? work() : conflict,
  ).catch(() => conflict);
}
