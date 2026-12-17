import { afterEach, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import PasskeysPanel from "../components/settings/PasskeysPanel.svelte";
import { ApiError } from "./api/client";
import { maintainerApi } from "./api/maintainer";
import { addKey, enrolBootstrap, loadMaintainer, maintainer, sendMessage, settleSigning, signing, signingChallenge } from "./maintainerFlow.svelte";
import * as webauthn from "./webauthn";

vi.mock("./state.svelte", () => ({ store: { health: { data: { fixtures: true } } }, ui: {} }));

afterEach(() => {
  settleSigning();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

const empty = { available: false, reason: "maintainer_not_enrolled", passkeys: [] };
const active = {
  available: true,
  passkeys: [{
    credential_id: "fixture",
    label: "Laptop",
    state: "active",
    created_at: 1,
    enrolled_by: "bootstrap",
    active_from: null,
    revoked_at: null,
    last_used_at: null,
  }],
};

it("replaces a stalled status read without accepting its late result", async () => {
  let release!: () => void;
  const status = vi.spyOn(maintainerApi, "status")
    .mockImplementationOnce(() => new Promise((resolve) => { release = () => resolve(active); }))
    .mockResolvedValueOnce(empty);
  const first = loadMaintainer();
  await loadMaintainer({ replace: true });
  release();
  await first;
  expect(status.mock.calls[0][0]?.aborted).toBe(true);
  expect(maintainer.status).toEqual(empty);
  expect(maintainer.loading).toBe(false);
});

it("refreshes the rendered Add form after a refused approval without replaying it", async () => {
  vi.stubGlobal("location", { origin: "https://example.com" });
  const panel = () => render(PasskeysPanel).body;
  maintainer.status = active;
  expect(panel()).toContain("Add another passkey");
  const status = vi.spyOn(maintainerApi, "status").mockResolvedValue(empty);
  const challenge = vi.spyOn(maintainerApi, "challenge").mockRejectedValue(new ApiError(409, empty.reason, null));
  await expect(signingChallenge({ purpose: "enrol-approve", label: "Laptop" })).rejects.toThrow(ApiError);
  expect(challenge).toHaveBeenCalledOnce();
  expect(status).toHaveBeenCalledOnce();
  expect(panel()).toContain("Enrol your first passkey");
  expect(panel()).not.toContain("Add another passkey");
});

it.each([true, false])("reconciles a lost enrolment reply only with the created credential (match %s)", async (match) => {
  const attestation = await webauthn.createCredential({}, { fixtures: true });
  vi.spyOn(webauthn, "createCredential").mockResolvedValue(attestation);
  vi.spyOn(maintainerApi, "challenge").mockResolvedValue({ payload: {}, publicKey: {}, mac: "fixture" });
  const enrol = vi.spyOn(maintainerApi, "enrol").mockRejectedValue(new ApiError(0, "network", null));
  const pending = { ...active.passkeys[0], state: "pending", credential_id: match ? attestation.id : "other" };
  vi.spyOn(maintainerApi, "status").mockResolvedValue({ ...empty, passkeys: [pending] });
  const result = await enrolBootstrap("example", "Laptop");
  expect(result).toEqual(match ? pending : null);
  expect(enrol).toHaveBeenCalledOnce();
});

it.each(["approval", "creation", "neither"])("stops adding a key when cancelled during %s", async (step) => {
  const answer = { payload: { purpose: "enrol" }, publicKey: {}, mac: "fixture" };
  vi.spyOn(maintainerApi, "approveEnrol").mockResolvedValue(answer);
  const attestation = await webauthn.createCredential({}, { fixtures: true });
  const create = vi.spyOn(webauthn, "createCredential").mockImplementation(async () => {
    if (step === "creation") settleSigning();
    return attestation;
  });
  const enrol = vi.spyOn(maintainerApi, "enrol").mockResolvedValue({
    credential_id: "fixture", label: "Laptop", state: "active",
  });
  const result = addKey("Laptop");
  const request = signing.current!;
  const assertion = await webauthn.getAssertion({}, { fixtures: true });
  const completion = request.complete({ payload: {}, mac: "fixture", assertion }, () => {
    if (signing.current !== request) throw new Error("closed");
  }, new AbortController().signal);
  if (step === "approval") settleSigning();
  if (step !== "neither") {
    await expect(completion).rejects.toThrow("closed");
    await expect(result).resolves.toBeNull();
    expect(enrol).not.toHaveBeenCalled();
  } else {
    vi.spyOn(maintainerApi, "status").mockResolvedValue({ available: true });
    settleSigning(await completion);
    await expect(result).resolves.toMatchObject({ state: "active" });
    expect(enrol).toHaveBeenCalledOnce();
  }
  expect(create).toHaveBeenCalledTimes(step === "approval" ? 0 : 1);
});

it("warns before a possible duplicate signed instruction", async () => {
  const done = sendMessage({ agent_id: "fixture", name: "Agent", roleName: "coordinator" }, "Test");
  expect(signing.current?.note).toContain("deliver the same instruction twice");
  settleSigning();
  expect(await done).toBeNull();
});
