// The sidebar's routes. Each id is a hash route (#/cortex). ALIASES maps the
// classic console's hash ids onto these, so an old bookmark still lands.

import type { Counts } from "./api/types";

export type IconName =
  | "observatory"
  | "cortex"
  | "world"
  | "lessons"
  | "stream"
  | "recall"
  | "graph"
  | "review"
  | "insight"
  | "board"
  | "episodes"
  | "settings";

export type NavGroup = "Overview" | "Memory" | "Structure" | "Operations";

export interface NavItem {
  id: string;
  label: string;
  group: NavGroup;
  icon: IconName;
  countKey?: keyof Counts;
  /** One line under the title in the topbar. */
  subtitle: string;
}

export const NAV: NavItem[] = [
  { id: "observatory", label: "Observatory", group: "Overview", icon: "observatory", subtitle: "How the bank is doing right now" },
  { id: "cortex", label: "Cortex", group: "Memory", icon: "cortex", countKey: "facts", subtitle: "Canonical facts, one current value per slot" },
  { id: "world", label: "World", group: "Memory", icon: "world", countKey: "world", subtitle: "Cited facts about the outside world" },
  { id: "lessons", label: "Lessons", group: "Memory", icon: "lessons", countKey: "lessons", subtitle: "What worked and what to avoid" },
  { id: "stream", label: "Stream", group: "Memory", icon: "stream", countKey: "entries", subtitle: "Search and browse the associative store" },
  { id: "recall", label: "Recall", group: "Memory", icon: "recall", subtitle: "Walk the graph from a question" },
  { id: "graph", label: "Graph", group: "Structure", icon: "graph", subtitle: "Entities and how they relate" },
  { id: "review", label: "Review", group: "Structure", icon: "review", subtitle: "Graph proposals waiting for a decision" },
  { id: "insight", label: "Insight", group: "Structure", icon: "insight", subtitle: "Hubs, communities and open questions" },
  { id: "board", label: "Board", group: "Operations", icon: "board", subtitle: "Who is working on what, and what they hold" },
  { id: "episodes", label: "Episodes", group: "Operations", icon: "episodes", countKey: "episodes", subtitle: "Working sessions, newest first" },
  { id: "settings", label: "Settings", group: "Operations", icon: "settings", subtitle: "Sign-in, passkeys and daemon settings" },
];

/** Classic console hash ids that map onto a route here. */
export const ALIASES: Record<string, string> = {
  atlas: "graph",
  coordination: "board",
  console: "settings",
};

export const GROUPS: readonly NavGroup[] = ["Overview", "Memory", "Structure", "Operations"];

export const DEFAULT_ROUTE = "observatory";

export function resolveRoute(id: string): string {
  return ALIASES[id] ?? id;
}

export function hrefFor(item: NavItem): string {
  return `#/${item.id}`;
}

export function findNav(id: string): NavItem | undefined {
  return NAV.find((n) => n.id === id);
}

/** Digit shortcuts: 1-9, then 0 for the tenth item. */
export function navForDigit(key: string): NavItem | undefined {
  if (!/^[0-9]$/.test(key)) return undefined;
  const n = key === "0" ? 10 : Number.parseInt(key, 10);
  return n <= NAV.length ? NAV[n - 1] : undefined;
}

const tasks: Record<string, string> = {
  settings: "windows hello|passkeys|tokens|sign in|sign out|browsers|authentication|security|access|configuration",
  episodes: "sessions", board: "roles|agents|messages", stream: "search|entries",
  cortex: "facts", observatory: "home|overview|health|dream", review: "queue",
};

/** Keep label matches first, then offer the words people use for the task. */
export function navMatches(query: string): NavItem[] {
  const q = query.trim().toLowerCase();
  const rank = (n: NavItem) => {
    const label = n.label.toLowerCase();
    if (label === q || n.id === q) return 0;
    if (label.startsWith(q)) return 1;
    if (label.includes(q)) return 2;
    return tasks[n.id]?.split("|").some((word) => word.startsWith(q)) ? 3 : 4;
  };
  return NAV.filter((n) => rank(n) < 4).sort((a, b) => rank(a) - rank(b));
}


export function matchNav(query: string): NavItem | undefined {
  const q = query.trim().toLowerCase();
  if (!q) return undefined;
  return navMatches(q)[0];
}
