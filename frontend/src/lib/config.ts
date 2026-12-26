// The knob editor's pure logic: turning a control's raw input into the value
// POST /api/config receives, deciding what counts as an edit against the live
// value, and building the patch and the review diff. Settings writes the
// daemon's config file, so every rule here is exact about what is sent.
//
// A draft is a control's raw state: a boolean for a switch, otherwise the
// string in the field. A knob with no draft is untouched.

import type { ConfigWriteResult, Knob, KnobGroup } from "./api/config";
import type { Health } from "./api/types";
import { nameSome, pendingRestart, restartStep } from "./restart";

/**
 * What an edit is measured against: the value saved in config.yaml for a
 * restart knob that was changed but not yet applied (the server sends it as
 * `saved`), else the running value. Measuring a restart knob against its
 * running value made a mistaken save impossible to undo: typing the old
 * value back looked like no change.
 */
export function baseValue(knob: Knob): unknown {
  return Object.hasOwn(knob, "saved") ? knob.saved : knob.value;
}

export type Draft = string | boolean;
export type Drafts = Record<string, Draft>;

export type Coerced =
  /** Send this value. */
  | { kind: "value"; value: unknown }
  /** Not an edit: an emptied number field. */
  | { kind: "none" }
  /** Cannot be sent as typed. */
  | { kind: "invalid"; message: string };

/**
 * A control's raw input as the value to send, mirroring the server's
 * `_coerce` (web/config_io.py) so a refusal is caught before the save:
 * - bool: the switch state;
 * - enum: one of `options`;
 * - string: trimmed, and an empty field is null (it clears the value);
 * - int / float: an emptied field is no edit, not a value; an int must be a
 *   whole number; both must sit inside min and max.
 */
export function coerce(knob: Knob, raw: Draft): Coerced {
  switch (knob.type) {
    case "bool":
      return { kind: "value", value: typeof raw === "boolean" ? raw : raw === "true" };
    case "enum": {
      const v = String(raw);
      if (knob.options && !knob.options.includes(v)) return { kind: "invalid", message: "Pick one of the listed options" };
      return { kind: "value", value: v };
    }
    case "int":
    case "float": {
      const s = String(raw).trim();
      if (s === "") return { kind: "none" };
      const n = Number(s);
      if (!Number.isFinite(n)) return { kind: "invalid", message: "Enter a number" };
      if (knob.type === "int" && !Number.isInteger(n)) return { kind: "invalid", message: "Enter a whole number" };
      if (knob.min !== undefined && knob.min !== null && n < knob.min) {
        return { kind: "invalid", message: `The lowest allowed value is ${knob.min}` };
      }
      if (knob.max !== undefined && knob.max !== null && n > knob.max) {
        return { kind: "invalid", message: `The highest allowed value is ${knob.max}` };
      }
      return { kind: "value", value: n };
    }
    default: {
      const s = String(raw).trim();
      if (s === "") return { kind: "value", value: null };
      if (knob.format === "url" && !/^https?:\/\//i.test(s)) {
        return { kind: "invalid", message: "Enter an http:// or https:// URL" };
      }
      return { kind: "value", value: s };
    }
  }
}

function unsetString(v: unknown): boolean {
  return v === null || v === undefined || (typeof v === "string" && v.trim() === "");
}

/**
 * Whether two values of a knob are the same setting. For a string knob an
 * empty string and null are both "not set", so clearing an already empty
 * field is no edit (several judge knobs serve "" live).
 */
export function sameValue(knob: Knob, a: unknown, b: unknown): boolean {
  switch (knob.type) {
    case "bool":
      return Boolean(a) === Boolean(b);
    case "int":
    case "float":
      if (a === null || a === undefined || b === null || b === undefined) return a == b;
      return Number(a) === Number(b);
    case "enum":
      return String(a ?? "") === String(b ?? "");
    default:
      if (unsetString(a) || unsetString(b)) return unsetString(a) && unsetString(b);
      return String(a).trim() === String(b).trim();
  }
}

/** The raw control state that shows `value`. */
export function draftFromValue(knob: Knob, value: unknown): Draft {
  if (knob.type === "bool") return Boolean(value);
  return value === null || value === undefined ? "" : String(value);
}

/** What a knob's control shows: its draft, else the live value. */
export function controlDraft(knob: Knob, drafts: Drafts): Draft {
  return Object.hasOwn(drafts, knob.path) ? drafts[knob.path] : draftFromValue(knob, baseValue(knob));
}

export type RowState = { state: "clean" } | { state: "edited"; value: unknown } | { state: "invalid"; message: string };

/** One knob's edit state: untouched or back to live, a real edit, or input that cannot be sent. */
export function rowState(knob: Knob, drafts: Drafts): RowState {
  if (!Object.hasOwn(drafts, knob.path)) return { state: "clean" };
  const c = coerce(knob, drafts[knob.path]);
  if (c.kind === "invalid") return { state: "invalid", message: c.message };
  if (c.kind === "none" || sameValue(knob, c.value, baseValue(knob))) return { state: "clean" };
  return { state: "edited", value: c.value };
}

export interface Edit {
  knob: Knob;
  /** The coerced value that will be sent. */
  value: unknown;
}

export interface Pending {
  edits: Edit[];
  invalid: { knob: Knob; message: string }[];
}

/** Every edit and every unsendable field, in the server's group and knob order. */
export function pendingEdits(groups: KnobGroup[], drafts: Drafts): Pending {
  const out: Pending = { edits: [], invalid: [] };
  for (const g of groups) {
    for (const k of g.knobs) {
      const s = rowState(k, drafts);
      if (s.state === "edited") out.edits.push({ knob: k, value: s.value });
      else if (s.state === "invalid") out.invalid.push({ knob: k, message: s.message });
    }
  }
  return out;
}

/** The body's `patch`: dotted path to coerced value, edits only. */
export function buildPatch(edits: Edit[]): Record<string, unknown> {
  const patch: Record<string, unknown> = {};
  for (const e of edits) patch[e.knob.path] = e.value;
  return patch;
}

/** Saved back to the value the daemon runs with, a restart knob waits for nothing. */
export function waits(e: Edit): boolean {
  const marked = e.knob.restart === true || (e.knob.clear_waits === true && unsetString(e.value));
  return marked && !sameValue(e.knob, e.value, e.knob.value);
}

/** Every setting that waits for a restart once `patch` is saved, those of earlier saves among them. */
export function waitingAfter(groups: KnobGroup[], patch: Record<string, unknown>): Knob[] {
  return groups
    .flatMap((g) => g.knobs)
    .filter((knob) => (Object.hasOwn(patch, knob.path) ? waits({ knob, value: patch[knob.path] }) : pendingRestart(knob)));
}

export function needsRestart(edits: Edit[]): boolean {
  return edits.some(waits);
}

/** A value as the review shows it. */
export function fmtKnobValue(knob: Knob, v: unknown): string {
  if (knob.type === "bool") return v ? "on" : "off";
  if (v === null || v === undefined || (typeof v === "string" && v.trim() === "")) return "not set";
  return String(v);
}

export interface DiffRow {
  path: string;
  label: string;
  old: string;
  new: string;
  restart: boolean;
}

/** The review modal's rows: path, live value, value to send, restart flag. */
export function diffRows(edits: Edit[]): DiffRow[] {
  return edits.map((e) => ({
    path: e.knob.path,
    label: e.knob.label || e.knob.path,
    old: fmtKnobValue(e.knob, baseValue(e.knob)),
    new: fmtKnobValue(e.knob, e.value),
    restart: waits(e),
  }));
}

export function hasDefault(knob: Knob): boolean {
  return knob.default !== undefined && knob.default !== null;
}

/** Whether the control already shows the knob's default. */
export function atDefault(knob: Knob, drafts: Drafts): boolean {
  if (!hasDefault(knob)) return true;
  const c = coerce(knob, controlDraft(knob, drafts));
  return c.kind === "value" && sameValue(knob, c.value, knob.default);
}

/** Drafts with one knob's control set to `draft`; a draft equal to the live value is dropped. */
export function withDraft(drafts: Drafts, knob: Knob, draft: Draft): Drafts {
  const next = { ...drafts };
  const c = coerce(knob, draft);
  if (c.kind === "value" && sameValue(knob, c.value, baseValue(knob)) && draft === draftFromValue(knob, baseValue(knob))) {
    delete next[knob.path];
  } else {
    next[knob.path] = draft;
  }
  return next;
}

export function numberStep(knob: Knob): number {
  return knob.step ?? (knob.type === "int" ? 1 : 0.01);
}

/** "0 to 1", "at least 30", or "" when the server gives no range. */
export function rangeText(knob: Knob): string {
  const lo = knob.min ?? null;
  const hi = knob.max ?? null;
  if (lo !== null && hi !== null) return `${lo} to ${hi}`;
  if (lo !== null) return `at least ${lo}`;
  if (hi !== null) return `at most ${hi}`;
  return "";
}

/** "memory.dream.min_batch" -> "dream.min_batch". */
export function pathTail(path: string): string {
  return path.split(".").slice(-2).join(".");
}

/** A stable element id for a group's panel. */
export function groupAnchor(name: string): string {
  return `settings-${name.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-+|-+$/g, "")}`;
}

const dream = (name: string) => `memory.dream.${name}`;

export const SOURCE_PATH = dream("extractor_source");

// While the settings source is `env`, a PSEUDOLIFE_DREAM_* variable that is
// set wins over these (`resolve_endpoints` in the daemon); one that is not
// set leaves them. The compose files set most of them. The model override and
// the effort count under both sources.
const ENDPOINT_SETTINGS = new Set(
  [
    "extractor_base_url",
    "extractor_model",
    "extractor_timeout_seconds",
    "extractor_max_tokens",
    "extractor_mode",
    "fallback_base_url",
    "fallback_model",
  ].map(dream),
);

type Patch = Record<string, unknown>;

/** A setting once `patch` is saved; undefined when the daemon has none by that name. */
function after(groups: KnobGroup[], patch: Patch, path: string): unknown {
  if (Object.hasOwn(patch, path)) return patch[path];
  const knob = groups.flatMap((g) => g.knobs).find((k) => k.path === path);
  return knob && baseValue(knob);
}

/** Who names the endpoint once `patch` is saved: the daemon reads every word but `config` as `env`. */
function sourceAfter(groups: KnobGroup[], patch: Patch): "env" | "config" | "" {
  const source = after(groups, patch, SOURCE_PATH);
  if (source === undefined) return "";
  return source === "config" ? "config" : "env";
}

/**
 * What the settings here lack for a dream that goes by them alone (source
 * `config`), as `build_extractor_with_fallback` decides. Without a "primary"
 * the daemon has no extractor, and a dream acknowledges its memories with no
 * facts. In mode auto a fallback serves instead, also for an endpoint without
 * a model. Without the "fallback" that its mode asks for every dream fails.
 */
function lacks(groups: KnobGroup[], patch: Patch): "" | "primary" | "fallback" {
  const set = (name: string) => Boolean(after(groups, patch, dream(name)));
  const mode = after(groups, patch, dream("extractor_mode"));
  const fallback = set("fallback_base_url") && set("fallback_model");
  if (mode === "fallback") return fallback ? "" : "fallback";
  const primary = set("extractor_base_url") && (set("extractor_model") || set("extractor_model_override"));
  return primary || (fallback && mode !== "primary") ? "" : "primary";
}

/** How the settings here come to count while the source is `env`; never a step that leaves dreams without an extractor. */
function configStep(groups: KnobGroup[], patch: Patch): string {
  const missing = lacks(groups, patch);
  if (!missing) return 'Set the settings source to "config", which ignores the variables, to use the ones here.';
  const fields = missing === "fallback" ? "the fallback URL and its model" : "the endpoint URL and the model";
  return `The source "config" ignores the variables, so fill in ${fields} here before you switch to it, or in the same save.`;
}

/** " after the restart" when a setting that decides about the endpoint waits for one: until then the daemon has what it had. */
function fromWhen(groups: KnobGroup[], patch: Patch): string {
  const decides = (path: string) => ENDPOINT_SETTINGS.has(path) || path === SOURCE_PATH || path === dream("extractor_model_override");
  return waitingAfter(groups, patch).some((k) => decides(k.path)) ? " after the restart" : "";
}

/** Said beside the endpoint settings, before a save; "" when they count as they are and name an endpoint. */
export function endpointNote(groups: KnobGroup[], patch: Patch): string {
  const source = sourceAfter(groups, patch);
  if (source === "env") {
    return `The settings source is "env": a \`PSEUDOLIFE_DREAM_*\` variable that is set wins over the endpoint, model, timeout, token and mode settings here. ${configStep(groups, patch)}`;
  }
  const missing = source && lacks(groups, patch);
  if (missing === "primary") {
    return 'The settings source is "config" and no endpoint URL with a model is filled in here, so dreams have no extractor' + fromWhen(groups, patch) + ": they go through new memories without extracting facts from them, and do not come back to them. Fill in the endpoint URL and the model.";
  }
  if (missing === "fallback") {
    return 'The settings source is "config" and the extractor mode is "fallback", but no fallback URL with a model is filled in here, so every dream fails' + fromWhen(groups, patch) + ". Fill them in, or choose another mode.";
  }
  return "";
}

/** `endpointNote` for the review of `patch`, "" when the save is about something else. */
export function endpointNoteFor(groups: KnobGroup[], patch: Patch): string {
  const config = sourceAfter(groups, patch) === "config";
  const touches = (path: string) =>
    ENDPOINT_SETTINGS.has(path) || path === SOURCE_PATH || (config && path === dream("extractor_model_override"));
  return Object.keys(patch).some(touches) ? endpointNote(groups, patch) : "";
}

/** The outcome of a save as the page says it. */
export interface SaveNote {
  text: string;
  tone: "ok" | "warn";
}

/**
 * The toast after a save, from the daemon's answer and not from the page's
 * own idea of the settings: what is in use from now on, what a variable of
 * the daemon's environment may still override, and what waits for a restart,
 * by name and with the step that ends the wait. A save that leaves dreams
 * without an extractor says so. `patch` is what was saved.
 */
export function saveMessage(
  r: ConfigWriteResult,
  groups: KnobGroup[],
  health: Health | null | undefined,
  patch: Patch,
): SaveNote {
  const knobs = groups.flatMap((g) => g.knobs);
  const named = (paths: string[]) => nameSome(paths.map((path) => knobs.find((k) => k.path === path)?.label || path));
  const underEnvironment = sourceAfter(groups, patch) === "env";
  const applied = r.applied ?? [];
  const overridable = applied.filter((path) => underEnvironment && ENDPOINT_SETTINGS.has(path));
  const live = applied.length - overridable.length;
  const waits = r.restart_required ?? [];
  // One that waits for a restart meets the same variable after it.
  const overridden = underEnvironment && [...applied, ...waits].some((path) => ENDPOINT_SETTINGS.has(path));
  const parts: string[] = [];
  if (live) parts.push(`${live} in use from now on`);
  if (overridable.length) parts.push(`${overridable.length} that the daemon's environment may override (${named(overridable)})`);
  if (waits.length) {
    parts.push(`${waits.length} ${waits.length === 1 ? "waits" : "wait"} for a daemon restart (${named(waits)})`);
  }
  const said = [parts.length ? `Settings saved: ${parts.join(", ")}.` : "Settings saved."];
  if (overridden) {
    said.push(
      `A \`PSEUDOLIFE_DREAM_*\` variable that is set still wins over ${overridable.length ? "it" : "a saved endpoint setting"}, because the settings source is "env". ${configStep(groups, patch)}`,
    );
  }
  const unserved = underEnvironment ? "" : endpointNoteFor(groups, patch);
  if (unserved) said.push(unserved);
  if (waits.length) {
    // One step for everything that waits, also from earlier saves.
    const earlier = (k: Knob) => pendingRestart(k) && !applied.includes(k.path);
    said.push(restartStep(health, knobs.filter((k) => waits.includes(k.path) || earlier(k))));
  }
  return { text: said.join(" "), tone: said.length > 1 ? "warn" : "ok" };
}

/** The backup's file name, without the host's directory. */
export function backupName(path: string | null | undefined): string {
  if (!path) return "";
  return path.split(/[\\/]/).pop() ?? "";
}
