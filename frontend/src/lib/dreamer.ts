// The Dreamer card's model and effort pickers. These two lists are the only
// knob values the console hard-codes. DREAMER_MODELS's entries are written
// from ops/extractor_catalogue.toml by ops/gen_extractor_catalogue.py, which
// keeps them in step with the installers, the shims and the dreaming guide:
// edit the catalogue, not them.

import type { DreamerStatus } from "./api/config";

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

/** An override that is not one of the listed models (typed by hand, or set in the Extractor group). */
export function customModel(s: DreamerStatus | null): string {
  const m = currentModel(s);
  return m && !DREAMER_MODELS.some((x) => x.id === m) ? m : "";
}

/** An effort outside DREAMER_EFFORTS ("minimal", "max"), shown as a disabled active choice. */
export function customEffort(s: DreamerStatus | null): string {
  const e = currentEffort(s);
  return e && !DREAMER_EFFORTS.includes(e) ? e : "";
}

/**
 * The one-knob patch a pick sends, or null when the pick changes nothing
 * (the classic console made a repeat click a no-op).
 */
export function pickPatch(kind: "model" | "effort", value: string | null, s: DreamerStatus | null): Record<string, Pick> | null {
  const v = norm(value);
  const current = kind === "model" ? currentModel(s) : currentEffort(s);
  if (v === current) return null;
  return { [kind === "model" ? OVERRIDE_PATH : EFFORT_PATH]: v };
}

/** The toast after a pick is saved. */
export function pickMessage(kind: "model" | "effort", value: string | null): string {
  const v = norm(value);
  if (kind === "model") {
    return v ? `Dreamer model saved: the next dream extracts with ${v}.` : "Model override cleared: the endpoint's default model serves the next dream.";
  }
  return v ? `Dreamer effort saved: the next dream extracts at ${v} effort.` : "Effort cleared: the endpoint's default effort serves the next dream.";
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
