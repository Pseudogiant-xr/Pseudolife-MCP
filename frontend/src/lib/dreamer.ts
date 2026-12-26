// The Dreamer card's model and effort pickers. These two lists are the only
// knob values the console hard-codes. DREAMER_MODELS's entries are written
// from ops/extractor_catalogue.toml by ops/gen_extractor_catalogue.py, which
// keeps them in step with the installers, the shims and the dreaming guide:
// edit the catalogue, not them.

import type { ConfigWriteResult, DreamerStatus, Knob, KnobGroup } from "./api/config";
import type { Health } from "./api/types";
import { endpointNote, endpointNoteFor, type SaveNote } from "./config";
import { pendingRestart, restartStep } from "./restart";

// GPT-5.6 and GPT-6 families: served per request by the Codex CLI shim
// (evals/codex_shim.py) or any OpenAI-compatible endpoint that knows these
// ids. Extraction quality is unmeasured: the ladder has only measured the
// Claude models and the local sidecars.
export const DREAMER_MODELS = [
  // >>> extractor catalogue: dreamer models >>>
  { id: "claude-opus-5-6", label: "Opus 5.6", note: "the default since 23 December 2026, run at high effort — not yet measured on the extraction ladder" },
  { id: "claude-opus-5-5", label: "Opus 5.5", note: "the previous default — clears the extraction-ladder gate with no regression against Opus 5" },
  { id: "claude-opus-5", label: "Opus 5", note: "an earlier default — chosen over Sonnet on 2026-08-02 (best measured)" },
  { id: "claude-sonnet-5-5", label: "Sonnet 5.5", note: "the previous Sonnet" },
  { id: "claude-sonnet-5", label: "Sonnet 5", note: "an earlier Sonnet" },
  { id: "claude-haiku-5-5", label: "Haiku 5.5", note: "fastest / lightest on plan usage" },
  { id: "claude-haiku-4-5", label: "Haiku 4.5", note: "the earlier Haiku" },
  { id: "claude-fable-5-1", label: "Fable 5.1", note: "the previous Fable" },
  { id: "claude-fable-5", label: "Fable 5", note: "an earlier Fable" },
  { id: "claude-sonnet-5-6", label: "Sonnet 5.6", note: "balanced — extraction unmeasured here" },
  { id: "claude-fable-5-2", label: "Fable 5.2", note: "most capable tier — extraction unmeasured here" },
  { id: "gpt-6.1-terra", label: "GPT-6.1 Terra", note: "OpenAI GPT-6.1 fast and efficient, the default since 23 December 2026 — unmeasured here" },
  { id: "gpt-5.6-luna", label: "Luna", note: "OpenAI GPT-5.6 fastest — unmeasured here" },
  { id: "gpt-6-sol", label: "GPT-6 Sol", note: "OpenAI GPT-6 for everyday work — unmeasured here" },
  { id: "gpt-6-luna", label: "GPT-6 Luna", note: "OpenAI GPT-6 fastest — unmeasured here" },
  { id: "gpt-6.1-sol", label: "GPT-6.1 Sol", note: "OpenAI GPT-6.1 for everyday work — unmeasured here" },
  { id: "gpt-6.2-sol", label: "GPT-6.2 Sol", note: "OpenAI GPT-6.2 for everyday work — unmeasured here" },
  { id: "gpt-6.3-astra", label: "GPT-6.3 Astra", note: "OpenAI GPT-6.3 most capable tier — unmeasured here" },
  // <<< extractor catalogue: dreamer models <<<
];

// Common levels every provider understands; the Extractor group's knob takes
// the provider-specific extras (codex "minimal", claude "max") as free text.
export const DREAMER_EFFORTS = ["low", "medium", "high", "xhigh"];

export const OVERRIDE_PATH = "memory.dream.extractor_model_override";
export const EFFORT_PATH = "memory.dream.extractor_reasoning_effort";

/** A picker value: null clears the knob so the endpoint's default serves. */
export type Pick = string | null;

function norm(v: string | null | undefined): Pick {
  const s = (v ?? "").trim();
  return s === "" ? null : s;
}

export function currentModel(s: DreamerStatus | null): Pick {
  return norm(s?.model_override);
}

export function currentEffort(s: DreamerStatus | null): Pick {
  return norm(s?.reasoning_effort);
}

/** A model that is not one of the listed ones (typed by hand, or set in the Extractor group). */
export function customModel(m: Pick): string {
  return m && !DREAMER_MODELS.some((x) => x.id === m) ? m : "";
}

/** An effort outside DREAMER_EFFORTS ("minimal", "max"), shown as a disabled active choice. */
export function customEffort(e: Pick): string {
  return e && !DREAMER_EFFORTS.includes(e) ? e : "";
}

type Kind = "model" | "effort";

function running(kind: Kind, s: DreamerStatus | null): Pick {
  return kind === "model" ? currentModel(s) : currentEffort(s);
}

/**
 * The pick the card shows as chosen: the saved one while it waits for a
 * restart, else the one that runs. `knob` is the setting as GET /api/config
 * serves it; without it (an older daemon) only the running one is known.
 */
export function chosen(kind: Kind, s: DreamerStatus | null, knob?: Knob): Pick {
  return knob && pendingRestart(knob) ? norm(knob.saved as string | null) : running(kind, s);
}

/**
 * The one-knob patch a pick sends, or null when the pick changes nothing
 * (the classic console made a repeat click a no-op). Measured against the
 * chosen value, so a pick that waits for a restart can be taken back.
 */
export function pickPatch(kind: Kind, value: string | null, s: DreamerStatus | null, knob?: Knob): Record<string, Pick> | null {
  const v = norm(value);
  if (v === chosen(kind, s, knob)) return null;
  return { [kind === "model" ? OVERRIDE_PATH : EFFORT_PATH]: v };
}

function named(kind: Kind, v: Pick): string {
  if (kind === "model") return v ?? "no override (the model of the endpoint settings)";
  return v ? `${v} effort` : "the endpoint's default effort";
}

/**
 * The toast after a pick, from the daemon's answer: a dream is promised only
 * when the daemon says it took the setting over, and then only what the pick
 * decides: what a request to the primary endpoint names. Which endpoint a
 * dream uses (the primary may be down) and which model answers is not up to
 * it; in `fallback` mode the primary is not asked at all. `clearNote` is what
 * a cleared model leaves behind when the endpoint settings name none
 * (`clearedModelNote`); while the environment may name one, the page cannot
 * know, and says what follows if it does not. `waiting` is what waits for a
 * restart already (`waitingForRestart`), and `knob` the setting picked.
 */
export function pickMessage(
  kind: Kind,
  value: string | null,
  r: ConfigWriteResult,
  s: DreamerStatus | null,
  health: Health | null | undefined,
  waiting: Knob[],
  knob?: Knob,
  clearNote = "",
): SaveNote {
  const v = norm(value);
  const clearsModel = kind === "model" && !v;
  const path = kind === "model" ? OVERRIDE_PATH : EFFORT_PATH;
  const what = kind === "model" ? "Dreamer model" : "Dreamer effort";
  if (r.restart_required?.includes(path)) {
    const said = [`${what} saved: ${named(kind, v)}. It waits for a daemon restart, and the daemon keeps the current one until then.`];
    if (clearsModel && clearNote) said.push(FILL_IN);
    else if (clearsModel && s?.extractor_source !== "config") said.push("If those name no model, dreams extract no facts after the restart until one is set.");
    said.push(restartStep(health, knob ? [...waiting, knob] : waiting));
    return { text: said.join(" "), tone: "warn" };
  }
  if (!r.applied?.includes(path)) return { text: `${what} saved to config.yaml.`, tone: "ok" };
  if (s?.extractor_mode === "fallback") {
    return {
      text: `${what} saved for the primary endpoint. The extractor mode is "fallback", so dreams run on the fallback until that changes.`,
      tone: "ok",
    };
  }
  if (clearsModel && clearNote) return { text: `${what} cleared. ${clearNote}`, tone: "warn" };
  const names =
    kind === "model"
      ? `name ${v ?? "the model of the endpoint settings"}`
      : v
        ? `ask for ${v} effort`
        : "name no effort, so the endpoint's own default counts";
  return {
    text: `${what} ${v ? "saved" : "cleared"}: from the next dream on, requests to the primary endpoint ${names}.${
      clearsModel && s?.extractor_source !== "config" ? " If those name no model, dreams extract no facts until one is set." : ""
    }`,
    tone: "ok",
  };
}

/** What clearing the model override would leave dreams without; "" when the endpoint settings do without it. */
export function clearedModelNote(groups: KnobGroup[]): string {
  const note = endpointNoteFor(groups, { [OVERRIDE_PATH]: null });
  return note === endpointNote(groups, {}) ? "" : note;
}

const FILL_IN =
  "The endpoint settings name no model, so dreams have no extractor after the restart: fill in the model in the Extractor group before it.";

/**
 * Said beside "Default" before the click: that the clearing waits while no
 * other setting names a model (`clear_waits`), and that nothing names one
 * after it (`clearNote`). "" when neither holds or nothing is there to clear.
 */
export function clearWarning(s: DreamerStatus | null, knob: Knob | undefined, clearNote: string): string {
  if (!chosen("model", s, knob)) return "";
  const waits = knob?.clear_waits === true;
  if (waits && clearNote) return `"Default" waits for a daemon restart. ${FILL_IN}`;
  if (waits) return '"Default" waits for a daemon restart, because until then no other setting names a model. Another model counts from the next dream.';
  return clearNote ? 'The endpoint settings name no model, so "Default" leaves dreams without an extractor. Fill in the model in the Extractor group first.' : "";
}

/** The card's line for a pick that waits for a restart, or "" when none does. `waiting` is everything that waits. */
export function waitingPick(kind: Kind, s: DreamerStatus | null, knob: Knob | undefined, health: Health | null | undefined, waiting: Knob[]): string {
  if (!knob || !pendingRestart(knob)) return "";
  const saved = named(kind, chosen(kind, s, knob));
  return `Saved: ${saved}. It waits for a daemon restart; until then the daemon runs with ${named(kind, running(kind, s))}. ${restartStep(health, [...waiting, knob])}`;
}

/** What a pick will do, said before the click. "" when the settings could not be read. */
export function pickTiming(knobs: (Knob | undefined)[]): string {
  const known = knobs.filter((k) => k !== undefined);
  if (!known.length) return "";
  return known.some((k) => k.restart === true)
    ? "A pick is saved at once and waits for a daemon restart; the daemon keeps the current one until then."
    : "A pick is saved at once and counts from the next dream, without a restart. A dream already running finishes with the settings it started with.";
}

/**
 * The primary model as served. A launch-default alias ("extractor") hides
 * the real model; the daemon resolves it from the endpoint's /v1/models and
 * sends it as primary_model_served.
 */
export function primaryModel(s: DreamerStatus): { model: string; alias: string } {
  const served = s.primary_model_served;
  const configured = s.primary_model ?? "";
  if (served && served !== configured) return { model: served, alias: configured };
  return { model: configured, alias: "" };
}

export function primaryHealth(s: DreamerStatus): { text: string; tone: "ok" | "danger" | "" } {
  if (s.primary_healthy === true) return { text: "Primary answering", tone: "ok" };
  if (s.primary_healthy === false) return { text: "Primary down", tone: "danger" };
  if (s.fallback_url) return { text: "Not known yet (the next dream finds out)", tone: "" };
  return { text: "Not probed (no fallback configured)", tone: "" };
}

export function modelNote(id: string | null): string {
  return DREAMER_MODELS.find((m) => m.id === id)?.note ?? "";
}
