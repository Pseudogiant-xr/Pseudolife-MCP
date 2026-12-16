import { afterEach, expect, it, vi } from "vitest";
import { maintainerApi } from "./api/maintainer";
import { addKey, settleSigning, signing } from "./maintainerFlow.svelte";
import * as webauthn from "./webauthn";

vi.mock("./state.svelte", () => ({ store: { health: { data: { fixtures: true } } } }));

afterEach(() => {
  settleSigning();
  vi.restoreAllMocks();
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
  });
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
