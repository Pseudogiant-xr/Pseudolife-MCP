// Plain-language explanations for refused or failed API calls. Each names
// the fix; `token` marks the ones the sign-in dialog can resolve.

import type { ApiError } from "./api/client";
import type { BoardSnapshot } from "./api/types";

export interface Explained {
  title: string;
  body: string;
  /** Offer "Sign in" (the sign-in dialog) next to the message. */
  token: boolean;
}

export function explainError(e: ApiError, what = "This view"): Explained {
  switch (e.code) {
    case "network":
      return {
        title: "The daemon did not answer",
        body: "Check that the daemon is running and reachable from this browser, then refresh.",
        token: false,
      };
    case "token_not_latin1":
      return {
        title: "The stored token has a character a browser cannot send",
        body: "Bearer tokens must be plain ASCII. Paste the token again, without quotes, spaces or smart punctuation.",
        token: true,
      };
    case "unauthorized":
      return {
        title: "This Console is not signed in",
        body: "Use a passkey or a sign-in code from your other Console. Each address needs its own sign-in.",
        token: true,
      };
    case "authentication_required":
      return {
        title: "The board needs a bearer token on the daemon",
        body: "The bank owner must enable authentication before anyone can use the Board.",
        token: true,
      };
    case "principal_not_allowed":
      return {
        title: "This Console's principal may not read the board",
        body: "Switch to an account allowed to use the Board.",
        token: true,
      };
    case "operator_principal_required":
      return {
        title: "Only an operator can change this",
        body: "You signed in from an invited machine. Switch to an operator account in Console Settings.",
        token: true,
      };
    case "principals_unavailable":
      return {
        title: "The daemon cannot check tokens right now",
        body: "Its database is not answering, so it cannot confirm invited machines' tokens, and nothing ran. Refresh to check again.",
        token: false,
      };
    case "bank_unavailable":
      return {
        title: "The daemon could not open the bank",
        body: "The counts are unavailable. Check the daemon logs for the cause, then refresh to try again.",
        token: false,
      };
    case "coordination_unavailable":
      return {
        title: "The board's storage is unavailable",
        body: "The daemon could not read the coordination tables. Refresh to try again.",
        token: false,
      };
    default:
      if (e.status === 403) {
        return {
          title: `${what} was refused`,
          body: e.body?.hint ?? "The daemon refused this browser. A tokenless daemon serves loopback browsers only.",
          token: true,
        };
      }
      return {
        title: `${what} could not load`,
        body: `The daemon answered with ${e.status ? `HTTP ${e.status}, ` : ""}${e.code}.`,
        token: false,
      };
  }
}

/**
 * One line for a toast after a failed action: the daemon's own detail when it
 * gave one (a 400's ValueError text), else the explained title.
 */
export function actionError(e: unknown, action: string): string {
  if (e instanceof Error && e.name === "ApiError") {
    const err = e as ApiError;
    const detail = err.body?.detail ?? (err.status === 400 ? err.code : "");
    return detail ? `${action} failed: ${detail}` : `${action} failed: ${explainError(err).title.toLowerCase()}`;
  }
  return `${action} failed.`;
}

/** A board answer that is well formed but has nothing to show. */
export function explainBoardUnavailable(s: BoardSnapshot): Explained | null {
  if (!s.enabled || s.reason === "disabled") {
    return {
      title: "The coordination board is turned off",
      body: "The bank owner must enable coordination. Refresh to check again.",
      token: false,
    };
  }
  if (!s.available) {
    return {
      title: "The board is not ready yet",
      body:
        s.reason === "not_initialized"
          ? "The daemon's storage has not initialized. It usually is within a few seconds of start; refresh to check again."
          : `The daemon reports the board as unavailable (${s.reason ?? "no reason given"}).`,
      token: false,
    };
  }
  return null;
}
