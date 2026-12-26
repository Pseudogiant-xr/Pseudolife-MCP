// The Settings components as the page renders them (server-side, no browser):
// what a reader sees and a screen reader is given before and after a pick.
import { afterEach, describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import type { DreamerStatus, Knob } from "./api/config";
import { OVERRIDE_PATH } from "./dreamer";

// The app state reads the address when it is imported.
vi.stubGlobal("location", { hash: "#/settings", origin: "http://fixture.invalid" });
const { store } = await import("./state.svelte");
const { default: DreamerCard } = await import("../components/settings/DreamerCard.svelte");
const { default: KnobRow } = await import("../components/settings/KnobRow.svelte");

const status: DreamerStatus = {
  primary_url: "http://host.docker.internal:8082/v1",
  primary_model: "claude-opus-5",
  model_override: "claude-opus-5",
  reasoning_effort: null,
  extractor_mode: "auto",
};
const override = (extra: Partial<Knob> = {}): Knob => ({
  path: OVERRIDE_PATH,
  label: "Model override",
  type: "string",
  restart: false,
  value: "claude-opus-5",
  ...extra,
});

function card(modelKnob: Knob | undefined, clearNote = "", keySet = false): string {
  return render(DreamerCard, { props: { status, modelKnob, clearNote, keySet, blocked: false, onsaved: () => {} } }).body;
}

/** The opening tag that holds `needle`. */
function tag(html: string, needle: string): string {
  const at = html.indexOf(needle);
  expect(at, needle).toBeGreaterThan(-1);
  return html.slice(html.lastIndexOf("<", at), html.indexOf(">", at) + 1);
}

/** The text of the element with this id, markup removed. */
function textOf(html: string, id: string): string {
  const at = html.indexOf(`id="${id}"`);
  expect(at, id).toBeGreaterThan(-1);
  const from = html.indexOf(">", at) + 1;
  let text = "";
  let inTag = false;
  for (const c of html.slice(from, html.indexOf("</p>", from))) {
    if (c === "<") inTag = true;
    else if (inTag) inTag = c !== ">";
    else text += c;
  }
  return text;
}

const pressed = (html: string) =>
  [...html.matchAll(/<button[^>]*aria-pressed="true"[^>]*>([^<]*)/g)].map((m) => m[1].trim());

afterEach(() => {
  store.health.data = null;
});

describe("the Dreamer card", () => {
  it("shows the saved pick as chosen and waiting, with this daemon's restart command", () => {
    store.health.data = { status: "ok", build: { git_sha: "abc1234", source: "release" } };
    const html = card(override({ restart: true, saved: "claude-opus-5-6" }));
    expect(pressed(html)).toContain("Opus 5.6");
    expect(pressed(html)).not.toContain("Opus 5");
    const line = textOf(html, "dreamer-model-waits");
    expect(line).toMatch(/waits for a daemon restart; until then the daemon runs with claude-opus-5\./);
    expect(line).toMatch(/docker restart pseudolife-mcp-daemon/);
    expect(tag(html, 'aria-labelledby="dreamer-model-label"')).toContain('aria-describedby="dreamer-timing dreamer-model-waits"');
    expect(html).not.toMatch(/next dream/);
  });

  it("says before the click that a live pick counts from the next dream, and shows nothing as waiting", () => {
    const html = card(override());
    expect(pressed(html)).toContain("Opus 5");
    expect(textOf(html, "dreamer-timing")).toMatch(/counts from the next dream, without a restart/);
    expect(html).not.toContain("dreamer-model-waits");
    expect(tag(html, 'aria-labelledby="dreamer-model-label"')).toContain('aria-describedby="dreamer-timing"');
  });

  it("says before the click that Default would leave dreams without an extractor", () => {
    const html = card(override(), "no extractor");
    expect(textOf(html, "dreamer-model-clear")).toMatch(/"Default" leaves dreams without an extractor/);
    expect(tag(html, 'title="Clear the override')).toContain('aria-describedby="dreamer-model-clear"');
    expect(card(override())).not.toContain("dreamer-model-clear");
    expect(card(override({ restart: true, saved: null }), "no extractor")).not.toContain("dreamer-model-clear");
  });

  it("says before the click that a pick waits because a key is set, and names the one step while it does", () => {
    store.health.data = { status: "ok", version: "0.33.0", build: { source: "release" } };
    const before = card(override({ restart: true }), "", true);
    expect(textOf(before, "dreamer-timing")).toMatch(/^A provider key is set, so a pick .* waits for a daemon restart/);
    const after = card(override({ restart: true, saved: null }), "", true);
    expect(pressed(after)).toEqual(expect.arrayContaining(["Default"]));
    expect(textOf(after, "dreamer-model-waits")).toMatch(/until then the daemon runs with claude-opus-5\. .*--reinstall --daemon-only --tag 0\.33\.0/);
    expect(after).not.toMatch(/docker restart/);
  });

  it("gives the field for another model the same descriptions, and keeps its button focusable", () => {
    store.health.data = null;
    const html = card(override({ restart: true, saved: "my-model" }));
    const described = 'aria-describedby="dreamer-timing dreamer-model-waits"';
    expect(tag(html, 'aria-label="Another dreamer model id"')).toContain(described);
    const button = tag(html, 'type="submit"');
    expect(button).toContain(described);
    expect(button).toContain('aria-disabled="false"');
  });

  it("keeps its pickers focusable while a save runs, and promises nothing without the settings", () => {
    const html = card(undefined);
    expect(tag(html, 'title="Clear the override')).toContain('aria-disabled="false"');
    expect(html).not.toContain("dreamer-timing");
  });
});

describe("a setting's row", () => {
  const row = (knob: Knob) => render(KnobRow, { props: { knob, drafts: {}, row: { state: "clean" }, onchange: () => {} } }).body;

  it("tells a screen reader that the setting needs a restart, and what waits", () => {
    const knob: Knob = { path: "memory.top_k", label: "Top k", type: "int", restart: true, value: 8, saved: 12 };
    const html = row(knob);
    expect(tag(html, "<input")).toContain('aria-describedby="knob-memory-top-k-when knob-memory-top-k-waits"');
    expect(html).toMatch(/id="knob-memory-top-k-when"[^>]*>restart required</);
    expect(textOf(html, "knob-memory-top-k-waits").replace(/\s+/g, " ")).toMatch(/Saved as 12 for the next restart; .* 8\./);
  });

  it("tells it that a live setting is live", () => {
    const html = row({ path: "memory.dream.min_batch", label: "Batch", type: "int", restart: false, value: 8 });
    expect(tag(html, "<input")).toContain('aria-describedby="knob-memory-dream-min-batch-when"');
    expect(html).toMatch(/id="knob-memory-dream-min-batch-when"[^>]*>live</);
  });
});
