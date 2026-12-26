import { describe, expect, it } from "vitest";
import type { DreamerStatus, Knob, KnobGroup } from "./api/config";
import type { Health } from "./api/types";
import {
  chosen,
  clearedModelNote,
  clearWarning,
  customEffort,
  customModel,
  DREAMER_EFFORTS,
  DREAMER_MODELS,
  EFFORT_PATH,
  OVERRIDE_PATH,
  pickMessage,
  pickPatch,
  pickTiming,
  primaryHealth,
  primaryModel,
  waitingPick,
} from "./dreamer";

const status = (s: Partial<DreamerStatus> = {}): DreamerStatus => ({
  primary_url: "http://host.docker.internal:8082/v1",
  primary_model: "extractor",
  primary_model_served: "claude-opus-5",
  model_override: null,
  reasoning_effort: null,
  ...s,
});

const container: Health = { status: "ok", build: { git_sha: "abc1234", source: "release" } };

describe("dreamer lists", () => {
  // Which models, and their order, come from ops/extractor_catalogue.toml:
  // tests/test_extractor_model_lists.py compares DREAMER_MODELS with it.
  it("offer each Claude model before the GPT ones, each once, with a label and a note", () => {
    const ids = DREAMER_MODELS.map((m) => m.id);
    expect(new Set(ids).size).toBe(ids.length);
    const family = ids.map((id) => (id.startsWith("claude-") ? "claude" : id.startsWith("gpt-") ? "gpt" : id));
    expect(family).toEqual([...family].sort());
    expect(new Set(family)).toEqual(new Set(["claude", "gpt"]));
    for (const m of DREAMER_MODELS) {
      expect(m.label.trim()).not.toBe("");
      expect(m.note.trim()).not.toBe("");
    }
    expect(DREAMER_EFFORTS).toEqual(["low", "medium", "high", "xhigh"]);
  });
});

describe("pickPatch: the one-knob patch a pick sends", () => {
  it("sets the model override, or clears it with null", () => {
    expect(pickPatch("model", "claude-sonnet-5", status())).toEqual({ [OVERRIDE_PATH]: "claude-sonnet-5" });
    expect(pickPatch("model", null, status({ model_override: "claude-opus-5" }))).toEqual({ [OVERRIDE_PATH]: null });
  });

  it("sets or clears the effort", () => {
    expect(pickPatch("effort", "high", status())).toEqual({ [EFFORT_PATH]: "high" });
    expect(pickPatch("effort", null, status({ reasoning_effort: "low" }))).toEqual({ [EFFORT_PATH]: null });
  });

  it("is a no-op when the pick equals the current value", () => {
    expect(pickPatch("model", null, status())).toBeNull();
    expect(pickPatch("model", "claude-opus-5", status({ model_override: "claude-opus-5" }))).toBeNull();
    expect(pickPatch("effort", "high", status({ reasoning_effort: "high" }))).toBeNull();
    expect(pickPatch("effort", "", status())).toBeNull();
  });

  it("trims a hand-typed model id", () => {
    expect(pickPatch("model", "  my-model  ", status())).toEqual({ [OVERRIDE_PATH]: "my-model" });
  });
});

describe("dreamer card facts", () => {
  it("shows the served model behind a launch-default alias", () => {
    expect(primaryModel(status())).toEqual({ model: "claude-opus-5", alias: "extractor" });
    expect(primaryModel(status({ primary_model: "claude-opus-5-5", primary_model_served: null }))).toEqual({
      model: "claude-opus-5-5",
      alias: "",
    });
  });

  it("reports health as answering, down, or not probed", () => {
    expect(primaryHealth(status({ primary_healthy: true })).tone).toBe("ok");
    expect(primaryHealth(status({ primary_healthy: false })).tone).toBe("danger");
    expect(primaryHealth(status({ primary_healthy: null, fallback_url: null })).text).toMatch(/no fallback configured/);
    const unknown = primaryHealth(status({ primary_healthy: null, fallback_url: "http://sidecar:8081/v1" }));
    expect(unknown).toEqual({ text: "Not known yet (the next dream finds out)", tone: "" });
    expect(primaryHealth(status()).tone).toBe("");
  });

  it("surfaces a model or effort outside the lists", () => {
    expect(customModel("qwen3-30b")).toBe("qwen3-30b");
    expect(customModel("claude-opus-5")).toBe("");
    expect(customEffort("max")).toBe("max");
    expect(customEffort("high")).toBe("");
  });

  // `config` with a URL and no model there: the override is the only model.
  it("does not call a cleared model safe when no other one is named", () => {
    const at = (name: string, value: unknown): Knob => ({ path: `memory.dream.${name}`, type: "string", restart: false, value });
    const groups = (source: string, model: string | null, override: string | null = "m"): KnobGroup[] => [
      {
        name: "Extractor",
        knobs: [
          at("extractor_source", source),
          at("extractor_base_url", "http://x/v1"),
          at("extractor_model", model),
          at("extractor_model_override", override),
        ],
      },
    ];
    const note = clearedModelNote(groups("config", null));
    expect(note).toMatch(/dreams have no extractor/);
    // Another model is named, the environment may name one, or nothing changes.
    for (const g of [groups("config", "small"), groups("env", null), groups("config", null, null)]) expect(clearedModelNote(g)).toBe("");

    const cleared = { applied: [OVERRIDE_PATH], restart_required: [] };
    const said = pickMessage("model", null, cleared, status({ extractor_source: "config" }), null, [], undefined, note);
    expect(said).toEqual({ text: `Dreamer model cleared. ${note}`, tone: "warn" });
    expect(pickMessage("model", "m2", cleared, status({ extractor_source: "config" }), null, [], undefined, note).text).toMatch(/name m2\.$/);
    expect(pickMessage("model", null, cleared, status({ extractor_source: "config" }), null, []).text).toMatch(/the model of the endpoint settings\.$/);
    expect(pickMessage("model", null, cleared, status({ extractor_source: "env" }), null, []).text).toMatch(/If those name no model, dreams extract no facts/);
  });

  it("says from when a pick counts only when the daemon took it over", () => {
    const applied = (path: string) => ({ applied: [path], restart_required: [] });
    const model = pickMessage("model", "claude-opus-5", applied(OVERRIDE_PATH), status(), null, []);
    expect(model).toEqual({
      text: "Dreamer model saved: from the next dream on, requests to the primary endpoint name claude-opus-5.",
      tone: "ok",
    });
    expect(pickMessage("model", null, applied(OVERRIDE_PATH), status(), null, []).text).toMatch(
      /next dream on, requests to the primary endpoint name the model of the endpoint settings/,
    );
    expect(pickMessage("effort", "low", applied(EFFORT_PATH), status(), null, []).text).toMatch(/next dream on, requests to the primary endpoint ask for low effort/);
    expect(pickMessage("effort", null, applied(EFFORT_PATH), status(), null, []).text).toMatch(/next dream on, requests to the primary endpoint name no effort/);
  });

  it("names the restart and its command, and promises no dream, when the answer has the path in restart_required", () => {
    const waits = (path: string) => ({ applied: [], restart_required: [path] });
    const cases = [
      pickMessage("model", "claude-opus-5-6", waits(OVERRIDE_PATH), status(), container, []),
      pickMessage("model", null, waits(OVERRIDE_PATH), status(), container, []),
      pickMessage("effort", "high", waits(EFFORT_PATH), status(), container, []),
      pickMessage("effort", null, waits(EFFORT_PATH), status(), container, []),
    ];
    for (const m of cases) {
      expect(m.tone).toBe("warn");
      expect(m.text).toMatch(/waits for a daemon restart/);
      expect(m.text).toMatch(/docker restart pseudolife-mcp-daemon/);
      expect(m.text).not.toMatch(/next dream/);
    }
    expect(cases[0].text).toMatch(/claude-opus-5-6/);
  });

  it("promises nothing when the answer names the path in neither list", () => {
    expect(pickMessage("model", "claude-opus-5", {}, status(), container, [])).toEqual({
      text: "Dreamer model saved to config.yaml.",
      tone: "ok",
    });
  });

  it("never says which endpoint or model will serve: the primary may be down, or answer with another model", () => {
    for (const value of ["claude-opus-5", null]) {
      const { text } = pickMessage("model", value, { applied: [OVERRIDE_PATH] }, status({ primary_healthy: false }), null, []);
      expect(text).not.toMatch(/extracts with|serves|is asked/);
    }
  });

  it("says that the fallback runs the dreams while the mode is fallback", () => {
    const m = pickMessage("model", "claude-opus-5", { applied: [OVERRIDE_PATH] }, status({ extractor_mode: "fallback" }), null, []);
    expect(m.text).toMatch(/dreams run on the fallback/);
    expect(m.text).not.toMatch(/from the next dream on/);
  });
});

describe("clearing the model while it is the only one named and a key is set", () => {
  const s = status({ model_override: "m", extractor_source: "config" });
  const knob = (extra: Partial<Knob> = {}): Knob => ({
    path: OVERRIDE_PATH, type: "string", restart: false, clear_waits: true, value: "m", ...extra,
  });
  const waits = { applied: [], restart_required: [OVERRIDE_PATH] };

  it("is said to wait before the click, and another model to count at once", () => {
    expect(clearWarning(s, knob(), "")).toMatch(/^"Default" waits for a daemon restart, .* Another model counts from the next dream\.$/);
    expect(clearWarning(s, knob(), "no extractor")).toMatch(/waits for a daemon restart\. The endpoint settings name no model, .* after the restart: fill in/);
    expect(clearWarning(s, knob({ clear_waits: undefined }), "no extractor")).toMatch(/"Default" leaves dreams without an extractor/);
    expect(clearWarning(s, knob({ clear_waits: undefined }), "")).toBe("");
    expect(clearWarning(s, knob({ saved: null }), "")).toBe("");
    expect(pickTiming([knob()])).toMatch(/counts from the next dream/);
  });

  it("names the one step for what waits, before and after a refresh", () => {
    const step = /recreate the daemon's container/;
    const said = pickMessage("model", null, waits, s, container, [], knob());
    expect(said.text).toMatch(/waits for a daemon restart, and the daemon keeps the current one/);
    expect(said.text).toMatch(step);
    expect(said.text).not.toMatch(/docker restart/);
    expect(pickMessage("model", null, waits, s, container, [], knob(), "none").text).toMatch(/fill in the model in the Extractor group before it/);
    expect(pickMessage("model", null, waits, status({ extractor_source: "env" }), container, [], knob()).text).toMatch(/If those name no model/);
    const line = waitingPick("model", s, knob({ saved: null }), container, []);
    expect(line).toMatch(step);
    expect(line).not.toMatch(/docker restart/);
  });
});

describe("a pick that waits for a daemon restart", () => {
  const knob = (extra: Partial<Knob> = {}): Knob => ({
    path: OVERRIDE_PATH,
    label: "Model override",
    type: "string",
    restart: true,
    value: "claude-opus-5",
    ...extra,
  });
  const running = status({ model_override: "claude-opus-5" });

  it("is the chosen one, beside the one that still runs", () => {
    const waiting = knob({ saved: "claude-opus-5-6" });
    expect(chosen("model", running, waiting)).toBe("claude-opus-5-6");
    expect(chosen("model", running, knob())).toBe("claude-opus-5");
    expect(chosen("model", running, undefined)).toBe("claude-opus-5");
    expect(waitingPick("model", running, waiting, container, [])).toBe(
      "Saved: claude-opus-5-6. It waits for a daemon restart; until then the daemon runs with claude-opus-5. " +
        "On the daemon's host, run `docker restart pseudolife-mcp-daemon`.",
    );
    expect(waitingPick("model", running, knob(), container, [])).toBe("");
    expect(waitingPick("model", running, undefined, container, [])).toBe("");
  });

  it("can be a cleared override", () => {
    const line = waitingPick("model", running, knob({ saved: null }), container, []);
    expect(line).toMatch(/^Saved: no override \(the model of the endpoint settings\)\. /);
    expect(chosen("model", running, knob({ saved: null }))).toBeNull();
  });

  it("can be taken back: the running model is an edit again, the waiting one is not", () => {
    const waiting = knob({ saved: "claude-opus-5-6" });
    expect(pickPatch("model", "claude-opus-5", running, waiting)).toEqual({ [OVERRIDE_PATH]: "claude-opus-5" });
    expect(pickPatch("model", "claude-opus-5-6", running, waiting)).toBeNull();
  });

  it("is announced before the click, and a live one says what a running dream does", () => {
    expect(pickTiming([knob()])).toMatch(/waits for a daemon restart/);
    expect(pickTiming([knob({ restart: false })])).toMatch(/next dream/);
    expect(pickTiming([knob({ restart: false })])).toMatch(/already running finishes/);
    expect(pickTiming([])).toBe("");
  });
});
