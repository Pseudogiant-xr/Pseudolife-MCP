import { afterEach, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import { api, ApiError } from "./api/client";
import type { BoardAgent } from "./api/types";

vi.stubGlobal("location", { hash: "#/overview", origin: "http://fixture.invalid" });
const { loadBoard, loadOverview, store } = await import("./state.svelte");
const { default: Observatory } = await import("../views/Observatory.svelte");

afterEach(() => {
  vi.restoreAllMocks();
  store.overview.data = null;
  store.overview.error = null;
  store.board.data = null;
  store.board.error = null;
});

it("replaces old counts with an error when the daemon cannot open the bank", async () => {
  store.overview.data = { counts: { entries: 7 } };
  vi.spyOn(api, "overview").mockRejectedValue(new ApiError(503, "bank_unavailable", null));
  await loadOverview();
  expect(store.overview.data).toBeNull();
  const html = render(Observatory).body;
  expect(html).toContain("The daemon could not open the bank");
  expect(html).toMatch(/refresh/i);
  expect(html).not.toContain('aria-label="Counts"');
  expect(html).not.toContain("Awake");
});

it.each(["board", "overview"])("keeps the independent board visible when the %s answers first", async (first) => {
  const agent = { agent_id: "a", label: "Atlas", last_activity: 1000 } as BoardAgent;
  vi.spyOn(api, "board").mockResolvedValue({ enabled: true, available: true, agents: [agent] });
  vi.spyOn(api, "overview")
    .mockRejectedValueOnce(new ApiError(503, "bank_unavailable", null))
    .mockResolvedValue({ counts: { entries: 7 } });
  if (first === "board") await loadBoard();
  await loadOverview();
  if (first === "overview") {
    expect(render(Observatory).body).toContain("Reading the board");
    await loadBoard();
  }
  const html = render(Observatory).body;
  expect(html).toContain("The daemon could not open the bank");
  expect(html).toContain("Atlas");
  expect(html).not.toContain('aria-label="Counts"');

  await loadOverview();
  const recovered = render(Observatory).body;
  expect(recovered).toContain('aria-label="Counts"');
  expect(recovered).toContain("Atlas");
  expect(recovered).not.toContain("The daemon could not open the bank");
});

it("shows the board's own error alongside a bank failure, but hides the panel on sign-in refusal", () => {
  store.overview.error = new ApiError(503, "bank_unavailable", null);
  store.board.error = new ApiError(503, "coordination_unavailable", null);
  expect(render(Observatory).body).toContain("The board's storage is unavailable");
  store.overview.error = new ApiError(401, "unauthorized", null);
  expect(render(Observatory).body).not.toContain("On the board");
});

it("names the failing judge even while a queue is waiting", () => {
  const reasons = ["Link proposals are waiting", "The merge judge failed three times"];
  store.overview.data = { dream: { review_queue: { attention: { needed: true, reasons } } } };
  const html = render(Observatory).body;
  for (const reason of reasons) expect(html).toContain(reason);
});
