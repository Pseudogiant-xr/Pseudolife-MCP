import { describe, expect, it } from "vitest";
import type { Knob, KnobGroup } from "./api/config";
import type { Health } from "./api/types";
import {
  atDefault,
  backupName,
  buildPatch,
  coerce,
  controlDraft,
  diffRows,
  endpointNote,
  endpointNoteFor,
  fmtKnobValue,
  groupAnchor,
  needsRestart,
  numberStep,
  pathTail,
  pendingEdits,
  rangeText,
  rowState,
  sameValue,
  saveMessage,
  waitingAfter,
  withDraft,
} from "./config";

// Shapes as GET /api/config serves them (web/config_io.py read_config):
// keys whose registry value is None are omitted, `value` is always present.
const floatK: Knob = {
  path: "memory.surprise_threshold",
  label: "Surprise / novelty gate",
  type: "float",
  default: 0,
  min: 0,
  max: 1,
  step: 0.01,
  restart: false,
  value: 0,
};
const intK: Knob = { path: "memory.top_k", label: "Top k", type: "int", default: 8, min: 1, max: 50, restart: false, value: 8 };
const restartK: Knob = { path: "memory.reranker.top_n", label: "Rerank top n", type: "int", default: 20, min: 1, max: 100, restart: true, value: 20 };
const boolK: Knob = { path: "memory.hide_superseded", label: "Hide superseded", type: "bool", default: false, restart: false, value: false };
const enumK: Knob = {
  path: "memory.dream.literal_gate",
  label: "Literal-faithfulness gate",
  type: "enum",
  default: "enforce",
  options: ["off", "log", "enforce"],
  restart: false,
  value: "enforce",
};
const strNull: Knob = {
  path: "memory.dream.extractor_model",
  label: "Model name",
  type: "string",
  restart: false,
  suggestions: ["extractor"],
  value: null,
};
const strEmpty: Knob = { path: "memory.deep_dream.judge_model", label: "Judge model", type: "string", restart: false, value: "" };
const urlK: Knob = {
  path: "memory.dream.extractor_base_url",
  label: "Endpoint base URL",
  type: "string",
  format: "url",
  restart: false,
  value: "http://host.docker.internal:8082/v1",
};

const groups: KnobGroup[] = [
  { name: "Retrieval", knobs: [floatK, intK, boolK] },
  { name: "Reranker", knobs: [restartK] },
  { name: "Dream", knobs: [enumK] },
  { name: "Extractor", knobs: [strNull, strEmpty, urlK] },
];

describe("coerce: the value each knob type sends", () => {
  it("a string field trims, and an empty field is null (clears the value)", () => {
    expect(coerce(strNull, "  claude-opus-5  ")).toEqual({ kind: "value", value: "claude-opus-5" });
    expect(coerce(strNull, "")).toEqual({ kind: "value", value: null });
    expect(coerce(strNull, "   ")).toEqual({ kind: "value", value: null });
  });

  it("a url-format string must be http(s), as the server enforces", () => {
    expect(coerce(urlK, "https://example.com/v1")).toEqual({ kind: "value", value: "https://example.com/v1" });
    expect(coerce(urlK, "ftp://example.com").kind).toBe("invalid");
    expect(coerce(urlK, "")).toEqual({ kind: "value", value: null });
  });

  it("an emptied number field is no edit, never a value", () => {
    expect(coerce(intK, "")).toEqual({ kind: "none" });
    expect(coerce(floatK, "  ")).toEqual({ kind: "none" });
  });

  it("int and float parse to JSON numbers; an int must be whole", () => {
    expect(coerce(intK, "12")).toEqual({ kind: "value", value: 12 });
    expect(coerce(floatK, "0.35")).toEqual({ kind: "value", value: 0.35 });
    expect(coerce(floatK, "1")).toEqual({ kind: "value", value: 1 });
    expect(coerce(intK, "3.5")).toEqual({ kind: "invalid", message: "Enter a whole number" });
    expect(coerce(floatK, "abc").kind).toBe("invalid");
  });

  it("numbers outside min and max are refused before the save", () => {
    expect(coerce(intK, "0")).toEqual({ kind: "invalid", message: "The lowest allowed value is 1" });
    expect(coerce(intK, "51")).toEqual({ kind: "invalid", message: "The highest allowed value is 50" });
    expect(coerce(floatK, "1")).toEqual({ kind: "value", value: 1 });
    expect(coerce({ ...intK, min: undefined, max: undefined }, "9999")).toEqual({ kind: "value", value: 9999 });
  });

  it("bool sends the switch state; enum sends one of its options", () => {
    expect(coerce(boolK, true)).toEqual({ kind: "value", value: true });
    expect(coerce(boolK, false)).toEqual({ kind: "value", value: false });
    expect(coerce(enumK, "log")).toEqual({ kind: "value", value: "log" });
    expect(coerce(enumK, "nope").kind).toBe("invalid");
  });
});

describe("dirty detection against the live value", () => {
  it("an untouched knob is clean", () => {
    expect(rowState(intK, {})).toEqual({ state: "clean" });
  });

  it("a number equal to the live value is clean, however it is spelled", () => {
    expect(rowState(floatK, { [floatK.path]: "0.0" })).toEqual({ state: "clean" });
    expect(rowState(intK, { [intK.path]: "8" })).toEqual({ state: "clean" });
    expect(rowState(intK, { [intK.path]: "9" })).toEqual({ state: "edited", value: 9 });
  });

  it("an emptied number field is clean (no edit)", () => {
    expect(rowState(intK, { [intK.path]: "" })).toEqual({ state: "clean" });
  });

  it("clearing an already unset string is no edit, whether live is null or empty", () => {
    expect(rowState(strNull, { [strNull.path]: "" })).toEqual({ state: "clean" });
    expect(rowState(strEmpty, { [strEmpty.path]: "" })).toEqual({ state: "clean" });
    expect(sameValue(strEmpty, null, "")).toBe(true);
  });

  it("clearing a set string is an edit to null", () => {
    expect(rowState(urlK, { [urlK.path]: "" })).toEqual({ state: "edited", value: null });
  });

  it("a restart knob saved but not applied is measured against the saved value", () => {
    // Saved 30 by mistake; the daemon still runs 20 until it restarts.
    const pending: Knob = { ...restartK, value: 20, saved: 30 };
    expect(controlDraft(pending, {})).toBe("30");
    // Typing 20 back is the undo: a real edit, sent as 20.
    expect(rowState(pending, { [pending.path]: "20" })).toEqual({ state: "edited", value: 20 });
    expect(rowState(pending, { [pending.path]: "30" })).toEqual({ state: "clean" });
    // The review shows the file's value as the one being replaced.
    const rows = diffRows([{ knob: pending, value: 20 }]);
    expect(rows[0]).toMatchObject({ old: "30", new: "20" });
    // Without a saved value nothing changes.
    expect(rowState(restartK, { [restartK.path]: "20" })).toEqual({ state: "clean" });
  });

  it("a bool or enum flip is an edit; flipping back is clean", () => {
    expect(rowState(boolK, { [boolK.path]: true })).toEqual({ state: "edited", value: true });
    expect(rowState(boolK, { [boolK.path]: false })).toEqual({ state: "clean" });
    expect(rowState(enumK, { [enumK.path]: "off" })).toEqual({ state: "edited", value: "off" });
  });

  it("unsendable input is reported, not sent", () => {
    expect(rowState(intK, { [intK.path]: "2.5" })).toEqual({ state: "invalid", message: "Enter a whole number" });
  });

  it("withDraft drops a draft that puts the control back on the live value", () => {
    const d1 = withDraft({}, intK, "9");
    expect(d1).toEqual({ [intK.path]: "9" });
    expect(withDraft(d1, intK, "8")).toEqual({});
    expect(withDraft({}, boolK, false)).toEqual({});
  });

  it("the control shows its draft, else the live value", () => {
    expect(controlDraft(intK, {})).toBe("8");
    expect(controlDraft(strNull, {})).toBe("");
    expect(controlDraft(boolK, {})).toBe(false);
    expect(controlDraft(intK, { [intK.path]: "" })).toBe("");
  });
});

describe("the patch built from edits", () => {
  const drafts = {
    [floatK.path]: "0.25",
    [intK.path]: "", // emptied: no edit
    [boolK.path]: false, // same as live: no edit
    [restartK.path]: "30",
    [enumK.path]: "log",
    [strNull.path]: " claude-sonnet-5 ",
    [strEmpty.path]: "", // already unset: no edit
    [urlK.path]: "",
    "memory.not_a_knob": "x", // not served: ignored
  };
  const p = pendingEdits(groups, drafts);

  it("holds exactly the real edits, in server order, with coerced values", () => {
    expect(buildPatch(p.edits)).toEqual({
      "memory.surprise_threshold": 0.25,
      "memory.reranker.top_n": 30,
      "memory.dream.literal_gate": "log",
      "memory.dream.extractor_model": "claude-sonnet-5",
      "memory.dream.extractor_base_url": null,
    });
    expect(Object.keys(buildPatch(p.edits))).toEqual([
      "memory.surprise_threshold",
      "memory.reranker.top_n",
      "memory.dream.literal_gate",
      "memory.dream.extractor_model",
      "memory.dream.extractor_base_url",
    ]);
    expect(p.invalid).toEqual([]);
  });

  it("separates unsendable fields from edits", () => {
    const q = pendingEdits(groups, { [intK.path]: "0", [floatK.path]: "0.5" });
    expect(buildPatch(q.edits)).toEqual({ "memory.surprise_threshold": 0.5 });
    expect(q.invalid.map((i) => i.knob.path)).toEqual(["memory.top_k"]);
  });

  it("is empty when nothing changed", () => {
    expect(pendingEdits(groups, {})).toEqual({ edits: [], invalid: [] });
  });
});

describe("restart-required detection", () => {
  it("is true only when an edited knob is flagged restart", () => {
    expect(needsRestart(pendingEdits(groups, { [intK.path]: "9" }).edits)).toBe(false);
    expect(needsRestart(pendingEdits(groups, { [intK.path]: "9", [restartK.path]: "30" }).edits)).toBe(true);
    expect(needsRestart([])).toBe(false);
  });

  it("is false for a waiting setting put back to the value the daemon runs with", () => {
    const waiting: Knob = { ...restartK, value: 20, saved: 30 };
    const back = pendingEdits([{ name: "Reranker", knobs: [waiting] }], { [waiting.path]: "20" }).edits;
    expect(back).toHaveLength(1);
    expect(needsRestart(back)).toBe(false);
    expect(diffRows(back)[0]).toMatchObject({ old: "30", new: "20", restart: false });
  });
});

describe("the review diff rows", () => {
  it("list path, label, live value, new value and the restart flag", () => {
    const edits = pendingEdits(groups, {
      [restartK.path]: "30",
      [boolK.path]: true,
      [urlK.path]: "",
      [strNull.path]: "extractor",
    }).edits;
    expect(diffRows(edits)).toEqual([
      { path: "memory.hide_superseded", label: "Hide superseded", old: "off", new: "on", restart: false },
      { path: "memory.reranker.top_n", label: "Rerank top n", old: "20", new: "30", restart: true },
      { path: "memory.dream.extractor_model", label: "Model name", old: "not set", new: "extractor", restart: false },
      {
        path: "memory.dream.extractor_base_url",
        label: "Endpoint base URL",
        old: "http://host.docker.internal:8082/v1",
        new: "not set",
        restart: false,
      },
    ]);
  });

  it("fall back to the path when a knob has no label", () => {
    const k: Knob = { path: "time.relative_age", type: "bool", value: true };
    expect(diffRows([{ knob: k, value: false }])[0].label).toBe("time.relative_age");
  });
});

describe("defaults, ranges and labels", () => {
  it("knows when the control already shows the default", () => {
    expect(atDefault(intK, {})).toBe(true);
    expect(atDefault(intK, { [intK.path]: "9" })).toBe(false);
    expect(atDefault(strNull, {})).toBe(true); // no default served: nothing to reset to
  });

  it("int steps by 1 and float by 0.01 unless the server says otherwise", () => {
    expect(numberStep({ ...intK, step: undefined })).toBe(1);
    expect(numberStep({ ...floatK, step: undefined })).toBe(0.01);
    expect(numberStep(floatK)).toBe(0.01);
    expect(numberStep({ ...floatK, step: 0.05 })).toBe(0.05);
  });

  it("phrases ranges and values", () => {
    expect(rangeText(floatK)).toBe("0 to 1");
    expect(rangeText({ ...intK, max: undefined })).toBe("at least 1");
    expect(rangeText(strNull)).toBe("");
    expect(fmtKnobValue(strEmpty, "")).toBe("not set");
    expect(fmtKnobValue(floatK, 0)).toBe("0");
    expect(pathTail("memory.dream.min_batch")).toBe("dream.min_batch");
    expect(groupAnchor("Retrieval log")).toBe("settings-retrieval-log");
  });
});

describe("save outcome", () => {
  const container: Health = { status: "ok", build: { git_sha: "abc1234", source: "release" } };

  it("names what counts now, what waits for a restart, and how to restart", () => {
    expect(saveMessage({ applied: ["a", "b"], restart_required: [restartK.path] }, groups, container, {})).toEqual({
      text:
        "Settings saved: 2 in use from now on, 1 waits for a daemon restart (Rerank top n). " +
        "On the daemon's host, run `docker restart pseudolife-mcp-daemon`.",
      tone: "warn",
    });
    expect(saveMessage({ applied: [], restart_required: ["c", "d"] }, groups, null, {}).text).toMatch(
      /^Settings saved: 2 wait for a daemon restart \(c, d\)\. /,
    );
  });

  describe("while the environment owns the endpoint settings", () => {
    const at = (path: string, value: unknown): Knob => ({ path, type: "string", restart: false, value });
    // The endpoint is filled in here too, unless a case empties it.
    const extractor = (source: string, here: Record<string, unknown> = {}): KnobGroup[] => {
      const values = {
        extractor_source: source,
        extractor_base_url: "http://x/v1",
        extractor_model: "small",
        extractor_model_override: null,
        extractor_timeout_seconds: 240,
        extractor_mode: "auto",
        fallback_base_url: null,
        fallback_model: null,
        ...here,
      };
      return [{ name: "Extractor", knobs: Object.entries(values).map(([name, value]) => at(`memory.dream.${name}`, value)) }];
    };
    const empty = { extractor_base_url: null, extractor_model: null };
    const save = (source: string, patch: Record<string, unknown>, here: Record<string, unknown> = {}) =>
      saveMessage({ applied: Object.keys(patch), restart_required: [] }, extractor(source, here), container, patch).text;

    it("says that a set variable wins, and how to use the saved value", () => {
      const said = save("env", { "memory.dream.extractor_timeout_seconds": 30 });
      expect(said).toMatch(/^Settings saved: 1 that the daemon's environment may override .*`PSEUDOLIFE_DREAM_\*` variable that is set still wins/);
      expect(said).toMatch(/settings source to "config"/i);
      expect(said).not.toMatch(/in use from now on/);
    });

    it("says so too when the setting waits for a restart, with the key first", () => {
      const path = "memory.dream.extractor_base_url";
      const said = (source: string) => {
        const [g] = extractor(source);
        const keyedGroup = { ...g, knobs: g.knobs.map((k) => (k.path === path ? { ...k, restart: true, keyed: true } : k)) };
        return saveMessage({ applied: [], restart_required: [path] }, [keyedGroup], container, { [path]: "http://b/v1" }).text;
      };
      expect(said("env")).toMatch(/1 waits for a daemon restart .*still wins over a saved endpoint setting.*change the key first.*update --reinstall/);
      expect(said("env")).not.toMatch(/docker restart/);
      expect(said("config")).not.toMatch(/still wins/);
      expect(said("config")).toMatch(/change the key first/);
    });

    // The page must not name `docker restart` because the last save is a
    // harmless one: the setting with a key still waits.
    it("names one step for everything that waits, also from an earlier save", () => {
      const url: Knob = { path: "memory.dream.extractor_base_url", type: "string", restart: true, keyed: true, value: "http://a/v1", saved: "http://b/v1" };
      const page = [{ name: "Extractor", knobs: [url] }, ...groups];
      const later = { applied: [], restart_required: [restartK.path] };
      const patch = { [restartK.path]: 30 };
      expect(waitingAfter(page, patch).map((k) => k.path)).toEqual([url.path, restartK.path]);
      const said = saveMessage(later, page, container, patch).text;
      expect(said).toMatch(/1 waits for a daemon restart \(Rerank top n\)/);
      expect(said).toMatch(/update --reinstall/);
      expect(said).not.toMatch(/docker restart/);
      // Taken back in the same save, it waits no longer.
      const back = { ...patch, [url.path]: "http://a/v1" };
      expect(waitingAfter(page, back).map((k) => k.path)).toEqual([restartK.path]);
      expect(saveMessage({ applied: [url.path], restart_required: [restartK.path] }, page, container, back).text).toMatch(/docker restart/);
    });

    it("lets a cleared model wait where the daemon says so, and only the clearing", () => {
      const model: Knob = { path: "memory.dream.extractor_model_override", type: "string", restart: false, clear_waits: true, value: "m" };
      expect(needsRestart([{ knob: model, value: null }])).toBe(true);
      expect(needsRestart([{ knob: model, value: "n" }])).toBe(false);
      expect(needsRestart([{ knob: { ...model, clear_waits: undefined }, value: null }])).toBe(false);
      expect(diffRows([{ knob: model, value: null }])[0]).toMatchObject({ old: "m", new: "not set", restart: true });
    });

    it("says from when dreams lack an extractor when that waits for the restart", () => {
      const [g] = extractor("config", { extractor_model: null, extractor_model_override: "m" });
      const clear = { "memory.dream.extractor_model_override": null };
      const waiting = { ...g, knobs: g.knobs.map((k) => (k.path in clear ? { ...k, clear_waits: true } : k)) };
      expect(endpointNoteFor([waiting], clear)).toMatch(/dreams have no extractor after the restart: they go through/);
      expect(endpointNoteFor([g], clear)).toMatch(/dreams have no extractor: they go through/);
    });

    it("goes by the source the same save leaves", () => {
      const both = { "memory.dream.extractor_model": "m", "memory.dream.extractor_source": "config" };
      expect(save("env", both)).toBe("Settings saved: 2 in use from now on.");
      const back = { "memory.dream.extractor_model": "m", "memory.dream.extractor_source": "env" };
      expect(save("config", back)).toMatch(/still wins/);
    });

    it("leaves out the settings that count under both sources", () => {
      expect(save("env", { "memory.dream.extractor_model_override": "m" })).toBe("Settings saved: 1 in use from now on.");
      expect(save("config", { "memory.dream.extractor_model": "m" })).toBe("Settings saved: 1 in use from now on.");
    });

    it("says it before the save too", () => {
      expect(endpointNote(extractor("env"), {})).toMatch(/variable that is set wins/);
      expect(endpointNote(extractor("config"), {})).toBe("");
      expect(endpointNote(extractor("env"), { "memory.dream.extractor_source": "config" })).toBe("");
      expect(endpointNote([], {})).toBe("");
      // The daemon reads any other word in the file as `env`.
      expect(endpointNote(extractor("environment"), {})).toMatch(/variable that is set wins/);
    });

    // A Docker install names its endpoint in the environment alone. Under
    // `config` that is ignored, and a dream without an extractor goes
    // through its memories all the same.
    it("sends nobody to \"config\" before an endpoint is filled in here", () => {
      const before = endpointNote(extractor("env", empty), {});
      const after = save("env", { "memory.dream.extractor_timeout_seconds": 30 }, empty);
      for (const said of [before, after]) {
        expect(said).toMatch(/"config" ignores the variables, so fill in the endpoint URL and the model here before you switch/);
        expect(said).not.toMatch(/Set the settings source to "config"/);
      }
      expect(endpointNote(extractor("env"), {})).toMatch(/Set the settings source to "config", which ignores the variables/);
    });

    it("warns of a save that leaves dreams without an extractor, before and after it", () => {
      const source = (to: string) => ({ "memory.dream.extractor_source": to });
      const none = /dreams have no extractor: they go through new memories without extracting facts/;
      for (const [from, patch, here] of [
        ["env", source("config"), empty],
        ["env", { ...source("config"), "memory.dream.extractor_model": "m" }, empty],
        ["config", { "memory.dream.extractor_base_url": null }, {}],
        ["config", { "memory.dream.extractor_model": null }, {}],
        ["config", { "memory.dream.extractor_model_override": null }, { extractor_model: null, extractor_model_override: "m" }],
        // A fallback is no help in this mode.
        ["config", { "memory.dream.extractor_mode": "primary" }, { ...empty, fallback_base_url: "http://y/v1", fallback_model: "f" }],
      ] as [string, Record<string, unknown>, Record<string, unknown>][]) {
        expect(endpointNoteFor(extractor(from, here), patch), JSON.stringify(patch)).toMatch(none);
        const r = saveMessage({ applied: Object.keys(patch), restart_required: [] }, extractor(from, here), container, patch);
        expect(r.text, JSON.stringify(patch)).toMatch(none);
        expect(r.tone).toBe("warn");
      }
      expect(endpointNoteFor(extractor("config"), { "memory.dream.extractor_mode": "fallback" })).toMatch(/every dream fails/);
    });

    it("does not warn while a dream has an extractor, or of a save about something else", () => {
      const fallback = { fallback_base_url: "http://y/v1", fallback_model: "f" };
      const both = { "memory.dream.extractor_source": "config", "memory.dream.extractor_base_url": "http://x/v1", "memory.dream.extractor_model": "m" };
      expect(endpointNoteFor(extractor("env", empty), both)).toBe("");
      expect(save("env", both, empty)).toBe("Settings saved: 3 in use from now on.");
      expect(endpointNoteFor(extractor("env", { ...empty, ...fallback }), { "memory.dream.extractor_source": "config" })).toBe("");
      expect(endpointNoteFor(extractor("config", { extractor_model: null, extractor_model_override: "m" }), { "memory.dream.extractor_mode": "primary" })).toBe("");
      expect(endpointNoteFor(extractor("config", { ...fallback, extractor_mode: "fallback" }), { "memory.dream.extractor_model": null })).toBe("");
      // In mode auto the fallback serves for an endpoint without a model.
      expect(endpointNoteFor(extractor("config", fallback), { "memory.dream.extractor_model": null })).toBe("");
      // No extractor on purpose, and a save that does not touch it.
      expect(endpointNoteFor(extractor("config", empty), { "memory.top_k": 9 })).toBe("");
      expect(endpointNoteFor(extractor("env"), { "memory.dream.extractor_model_override": "m" })).toBe("");
    });
  });

  it("mentions no restart when none is needed", () => {
    expect(saveMessage({ applied: ["a"], restart_required: [] }, groups, container, {})).toEqual({
      text: "Settings saved: 1 in use from now on.",
      tone: "ok",
    });
    expect(saveMessage({}, groups, container, {})).toEqual({ text: "Settings saved.", tone: "ok" });
  });

  it("shows only the backup's file name", () => {
    expect(backupName("C:\\data\\config.yaml.20261002-101500.abc.bak")).toBe("config.yaml.20261002-101500.abc.bak");
    expect(backupName("/data/config.yaml.20261002-101500.abc.bak")).toBe("config.yaml.20261002-101500.abc.bak");
    expect(backupName(null)).toBe("");
  });
});
