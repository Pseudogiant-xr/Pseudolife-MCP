// The six key journeys in the real app, in a real browser: a virtual
// authenticator answers the prompts, scripts/fake-daemon.mjs answers the
// requests, and the test does by hand what a person does on the daemon's
// computer. Run just this file with `npm test -- passkey-journeys`.
//
// Needs Google Chrome; PSEUDOLIFE_TEST_BROWSER names another Chromium.
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterAll, beforeAll, expect, test } from "vitest";
import { chromium } from "playwright-core";
import { build, preview } from "vite";
import { svelte } from "@sveltejs/vite-plugin-svelte";
import { FakeDaemon } from "./fake-daemon.mjs";

const WINDOWS = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/143.0.0.0 Safari/537.36";
const COMMAND = "pseudolife-mcp maintainer setup";

let server, browser, origin, outDir;

beforeAll(async () => {
  // This source, built aside: never the committed dist/, never the
  // development config's daemon proxies.
  outDir = await mkdtemp(join(tmpdir(), "pseudolife-console-"));
  const config = { configFile: false, logLevel: "error", base: "/ui/", plugins: [svelte()] };
  await build({ ...config, build: { outDir, emptyOutDir: true, minify: false, reportCompressedSize: false } });
  server = await preview({ ...config, build: { outDir }, preview: { host: "localhost", port: 0 } });
  origin = new URL(server.resolvedUrls.local[0]).origin;
  const executablePath = process.env.PSEUDOLIFE_TEST_BROWSER;
  browser = await chromium.launch({ ...(executablePath ? { executablePath } : { channel: "chrome" }), timeout: 15000 });
}, 90000);

afterAll(async () => {
  await browser?.close();
  await server?.close();
  if (outDir) await rm(outDir, { recursive: true, force: true });
});

/** One journey: its own browser profile and its own daemon, beside the others. */
function journey(name, run) {
  test.concurrent(name, async () => {
    const errors = [];
    const daemon = new FakeDaemon(origin);
    const context = await browser.newContext({ serviceWorkers: "block", userAgent: WINDOWS });
    try {
      await context.route("**/*", (route) => {
        const url = new URL(route.request().url());
        if (url.origin !== origin) return route.abort();
        return url.pathname.startsWith("/api/") || url.pathname === "/health" ? daemon.handle(route) : route.continue();
      });
      const newPage = () => openPage(context, errors);
      const page = await newPage();
      await run({ daemon, context, newPage, page }).catch(async (error) => {
        const shown = await page.locator("#settings-passkeys, dialog[open]").allInnerTexts().catch(() => []);
        error.message += `\nThe page showed:\n${shown.join("\n---\n")}`;
        throw error;
      });
    } finally {
      await context.close();
    }
    expect(errors).toEqual([]);
  }, 60000);
}

async function openPage(context, errors) {
  const p = await context.newPage();
  p.setDefaultTimeout(25000);
  p.on("pageerror", (error) => errors.push(error.message));
  const cdp = await context.newCDPSession(p);
  await cdp.send("WebAuthn.enable", { enableUI: false });
  p.authenticator = async (transport = "internal", verified = true) => {
    const { authenticatorId } = await cdp.send("WebAuthn.addVirtualAuthenticator", {
      options: {
        protocol: "ctap2", transport, hasResidentKey: true, hasUserVerification: true,
        isUserVerified: verified, automaticPresenceSimulation: true,
      },
    });
    return {
      verify: (ok) => cdp.send("WebAuthn.setUserVerified", { authenticatorId, isUserVerified: ok }),
      remove: () => cdp.send("WebAuthn.removeVirtualAuthenticator", { authenticatorId }),
    };
  };
  return p;
}

// ---- what a person sees ----------------------------------------------------------

const panel = (p) => p.locator("#settings-passkeys");
const heading = (p, text) => panel(p).locator("h3", { hasText: text });
const button = (p, name) => panel(p).getByRole("button", { name, exact: true });
const dialog = (p) => p.locator("dialog[open]");
const settings = (p) => p.goto(`${origin}/ui/#/settings?section=passkeys`);

/** Sign this browser in before the app loads, as an earlier visit did. */
async function signedIn({ daemon, context }, key = "") {
  const token = "fixture-browser-token-" + Math.random();
  daemon.signIn(token, key);
  await context.addInitScript((value) => {
    if (!localStorage.getItem("visited")) localStorage.setItem("pl_token", value);
    localStorage.setItem("visited", "yes");
  }, token);
}

/** Every state: one heading, few words, at most one main button, nothing cut off. */
async function oneStep(p) {
  const seen = await panel(p).evaluate((el) => {
    const step = el.querySelector(".step");
    const visible = (n) => n.getClientRects().length > 0;
    const texts = [...step.querySelectorAll("h3, p")].filter((n) => visible(n) && !n.closest("details:not([open])"));
    return {
      headings: [...step.querySelectorAll("h3")].filter(visible).length,
      words: texts.map((n) => n.textContent.trim()).join(" ").split(/\s+/).length,
      main: [...step.querySelectorAll(".btn-primary")].filter(visible).length,
      wide: el.scrollWidth > el.clientWidth || document.documentElement.scrollWidth > innerWidth,
      forbidden: /\bPORT\b|\bNAME\b|\bPREFIX\b|Refresh|Installation/.test(step.textContent),
    };
  });
  expect(seen.headings).toBe(1);
  expect(seen.words).toBeLessThanOrEqual(60);
  expect(seen.main).toBeLessThanOrEqual(1);
  expect(seen.wide).toBe(false);
  expect(seen.forbidden).toBe(false);
  await commandsFit(p, "#settings-passkeys");
}

/** On a phone, too, a command to copy can be read to its end. */
async function commandsFit(p, box) {
  const size = p.viewportSize();
  await p.setViewportSize({ width: 390, height: 844 });
  const cut = await p.locator(box).evaluate((el) =>
    [...el.querySelectorAll('[aria-label="Command"]')]
      .filter((n) => n.getClientRects().length > 0 && !n.closest("details:not([open])"))
      .filter((n) => n.scrollWidth > n.clientWidth || n.getBoundingClientRect().right > el.getBoundingClientRect().right)
      .map((n) => n.textContent),
  );
  await p.setViewportSize(size);
  expect(cut).toEqual([]);
}

/** The code is nowhere a script, a screen or a later visitor could read it. */
async function hidden(p, link) {
  const found = await p.evaluate((codes) => {
    const places = [location.href, document.documentElement.outerHTML, JSON.stringify({ ...localStorage }), JSON.stringify({ ...sessionStorage }),
      [...document.querySelectorAll("input")].map((i) => i.value).join()];
    return places.map((text) => codes.some((c) => c && text.includes(c)));
  }, [link.code, link.signin, link.signin.replaceAll("-", "")]);
  expect(found).toEqual([false, false, false, false, false]);
}

async function throughTheLink(p, link) {
  await p.goto(link.url);
  await dialog(p).getByRole("button", { name: "Sign in", exact: true }).waitFor();
  await hidden(p, link);
  await dialog(p).getByRole("button", { name: "Sign in", exact: true }).click();
  await heading(p, "Create your key").waitFor();
  await hidden(p, link);
}

// ---- the journeys ----------------------------------------------------------------

journey("first key: one link signs in, one button makes the key, the yes arrives by itself", async ({ page, daemon }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await page.authenticator();
  const link = daemon.link();
  await throughTheLink(page, link);
  await oneStep(page);
  expect(await panel(page).getByLabel("Name").inputValue()).toBe("Chrome on Windows");
  await button(page, "Use Windows Hello").click();

  await heading(page, "Last step: answer y in the terminal").waitFor();
  await oneStep(page);
  const id = daemon.keys[0].credential_id;
  expect(await panel(page).locator(".facts").textContent()).toContain(id.slice(0, 12));
  expect(daemon.enrolments[0].authenticatorAttachment).toBe("platform");

  // Nobody touches the page: the person is at the terminal now.
  daemon.sayYes();
  await heading(page, "Done. Your key works.").waitFor();
  await oneStep(page);
  expect(await panel(page).getByRole("status").first().textContent()).toContain("Done. Your key works.");
  // A key this browser made and saw accepted is no stranger's.
  expect(await panel(page).getByRole("alert").count()).toBe(0);
});

journey("a browser that is signed in goes straight to the key, and Enter in the name makes it", async ({ page, daemon, context }) => {
  await signedIn({ daemon, context });
  await page.authenticator();
  const link = daemon.link();
  await page.goto(link.url);
  await heading(page, "Create your key").waitFor();
  expect(await dialog(page).count()).toBe(0);
  expect(daemon.signinCodes.size).toBe(1);
  await panel(page).getByLabel("Name").fill("Work laptop");
  await panel(page).getByLabel("Name").press("Enter");
  await heading(page, "Last step: answer y in the terminal").waitFor();
  expect(daemon.keys[0].label).toBe("Work laptop");
});

journey("from the page: the command, the typed code, and a wrong one", async ({ page, daemon, context }) => {
  await signedIn({ daemon, context });
  await page.authenticator();
  await settings(page);
  await heading(page, "Make a key for this Console").waitFor();
  await oneStep(page);
  expect(await panel(page).locator("code").first().textContent()).toBe(COMMAND);
  const link = daemon.link();
  await panel(page).getByText("Type the code instead").click();
  await panel(page).getByLabel("Key code from the terminal").fill("WRONGCODE2");
  // The page reads on by itself meanwhile, and leaves the person their place.
  const reads = daemon.reads;
  while (daemon.reads === reads) await page.waitForTimeout(100);
  await button(page, "Continue").click();
  await button(page, "Use Windows Hello").click();
  await heading(page, "That code did not work").waitFor();
  await oneStep(page);
  await panel(page).getByLabel("Key code from the terminal").fill(link.code.toLowerCase().replace(/(.{5})/, "$1-"));
  await button(page, "Continue").click();
  await button(page, "Use Windows Hello").click();
  await heading(page, "Last step: answer y in the terminal").waitFor();
});

journey("a link that ran out says so and names the way on; a closed prompt keeps the step", async ({ page, daemon, context }) => {
  await signedIn({ daemon, context });
  const hello = await page.authenticator("internal", false);
  const link = daemon.link();
  await page.goto(link.url);
  await button(page, "Use Windows Hello").click();
  await panel(page).getByText("No key was made. Try again.").waitFor();
  await oneStep(page);
  expect(daemon.keys).toEqual([]);

  await hello.verify(true);
  daemon.codes.get(link.code).expires = 0;
  await button(page, "Use Windows Hello").click();
  await heading(page, "This link no longer works").waitFor();
  await oneStep(page);
  expect(await panel(page).locator("code").first().textContent()).toBe(COMMAND);
  // The next link of the same terminal goes on in the same tab.
  await page.goto(daemon.link().url);
  await button(page, "Use Windows Hello").click();
  await heading(page, "Last step: answer y in the terminal").waitFor();
});

journey("a second tab and a restarted daemon: every page follows the bank", async ({ page, daemon, context, newPage }) => {
  await signedIn({ daemon, context });
  await page.authenticator();
  await page.goto(daemon.link().url);
  await heading(page, "Create your key").waitFor();

  const other = await newPage();
  await other.authenticator();
  await settings(other);
  await heading(other, "Make a key for this Console").waitFor();

  // Chrome makes no key in a tab behind another one.
  await page.bringToFront();
  await button(page, "Use Windows Hello").click();
  await heading(page, "Last step: answer y in the terminal").waitFor();
  // The other tab of this browser: its own key, no alarm, and the command.
  await other.bringToFront();
  await heading(other, "A key is waiting for your answer").waitFor();
  await oneStep(other);
  expect(await panel(other).textContent()).toContain("This browser made it.");
  expect(await panel(other).getByRole("alert").count()).toBe(0);

  daemon.down = true;
  await panel(other).getByText("The daemon is not answering.").waitFor();
  expect(await heading(other, "A key is waiting for your answer").count()).toBe(1);
  daemon.sayYes();
  daemon.down = false;
  await heading(other, "Your key works").waitFor();
  expect(await panel(other).getByText("The daemon is not answering.").count()).toBe(0);
});

journey("a key found waiting that this browser did not make asks for care", async ({ page, daemon, context }) => {
  // A slow computer: every look at the clock finds it moved on. The page must
  // still come to rest between two reads.
  await context.addInitScript(() => {
    const real = Date.now.bind(Date);
    let ahead = 0;
    Date.now = () => real() + ++ahead;
  });
  await signedIn({ daemon, context });
  daemon.addKey({ state: "pending", active_from: null, created_at: Date.now() / 1000 - 8 * 86400, last_used_at: null });
  daemon.changes.push({ at: Date.now() / 1000 - 60, change: "enrol", credential_id: daemon.keys[0].credential_id, label: "Chrome on Windows", by: "bootstrap", path: "console", principal: "default", revoked: null });
  await settings(page);
  await heading(page, "A key is waiting for your answer").waitFor();
  await oneStep(page);
  expect(await panel(page).textContent()).toContain("type y only if you made it yourself");
  expect(await panel(page).getByRole("alert").textContent()).toContain("This browser did not make this change");
  // Nothing on the page can say yes.
  const names = await panel(page).getByRole("button").allTextContents();
  expect(names.map((n) => n.trim())).toEqual(["I made it", "That was not me", "Copy the command"]);
});

journey("lost key: the same command, and the link leads back although the old sign-in still looks valid", async ({ page, daemon, context }) => {
  const old = daemon.addKey();
  await signedIn({ daemon, context }, old.credential_id);
  await page.authenticator();
  await settings(page);
  await heading(page, "Your key works").waitFor();
  await oneStep(page);
  await button(page, "I lost my key").click();
  await heading(page, "Replace your key").waitFor();
  await oneStep(page);
  expect(await panel(page).locator("code").first().textContent()).toBe(COMMAND + " --replace");
  expect(await panel(page).textContent()).toContain("is signed out within seconds");
  // The person asked for this step, so the focus is on it.
  expect(await page.evaluate(() => document.activeElement.textContent)).toBe("Replace your key");

  // Yes in the terminal. For some seconds the daemon still takes the old sign-in.
  daemon.remove(old, { lag: true });
  const link = daemon.link();
  await heading(page, "Make a new key").waitFor();
  await page.goto(link.url);
  await heading(page, "Create your key").waitFor();
  daemon.catchUpAtChallenge = true;
  await button(page, "Use Windows Hello").click();
  // The sign-in ended under the page: the link's own sign-in code takes over.
  await dialog(page).getByRole("button", { name: "Sign in", exact: true }).click();
  await heading(page, "Create your key").waitFor();
  await button(page, "Use Windows Hello").click();
  await heading(page, "Last step: answer y in the terminal").waitFor();
  daemon.sayYes();
  await heading(page, "Your key works").waitFor();
});

journey("a link opened before the page saw the old key go is kept, and used at once", async ({ page, daemon, context }) => {
  const old = daemon.addKey();
  await signedIn({ daemon, context }, old.credential_id);
  await page.authenticator();
  await settings(page);
  // A page at rest reads every half minute: it still shows the old key.
  await heading(page, "Your key works").waitFor();
  daemon.remove(old, { lag: true });
  const link = daemon.link();
  await page.goto(link.url);
  await heading(page, "Create your key").waitFor({ timeout: 5000 });
  // The old sign-in ends under the page, and the link's own takes over.
  daemon.catchUp();
  await dialog(page).getByRole("button", { name: "Sign in", exact: true }).click();
  await heading(page, "Create your key").waitFor();
  await hidden(page, link);
  await button(page, "Use Windows Hello").click();
  await heading(page, "Last step: answer y in the terminal").waitFor();
});

journey("a replacement that signs this browser out says where to go, and opens no dialog by itself", async ({ page, daemon, context }) => {
  const old = daemon.addKey();
  await signedIn({ daemon, context }, old.credential_id);
  await settings(page);
  await button(page, "I lost my key").click();
  daemon.remove(old);
  await heading(page, "Open the link from the terminal").waitFor();
  await oneStep(page);
  expect(await dialog(page).count()).toBe(0);
  const reads = daemon.reads;
  await page.waitForTimeout(4000);
  expect(daemon.reads).toBe(reads);
});

journey("another device: approved by a key that works, made elsewhere, works a day later", async ({ page, daemon, context }) => {
  await signedIn({ daemon, context });
  const hello = await page.authenticator();
  await page.goto(daemon.link().url);
  await button(page, "Use Windows Hello").click();
  await heading(page, "Last step: answer y in the terminal").waitFor();
  daemon.sayYes();
  await heading(page, "Done. Your key works.").waitFor();
  await button(page, "Add another device").click();
  await heading(page, "Add another device").waitFor();
  await oneStep(page);
  // This computer has its key, so the new one goes to a phone or security key.
  await panel(page).getByLabel("Name").fill("Phone");
  await button(page, "Add a phone or a security key").click();
  await dialog(page).getByRole("button", { name: "Approve with your key" }).click();
  // The phone is taken out once the browser asks for the new key.
  while (!daemon.approvals) await page.waitForTimeout(50);
  const phone = await page.authenticator("usb");
  await panel(page).getByText(/Works from/).waitFor();
  expect(daemon.keys.length).toBe(2);
  expect(daemon.enrolments[1].authenticatorAttachment).toBe("cross-platform");
  expect(await panel(page).locator(".list li").count()).toBe(2);
  await button(page, "Cancel it").waitFor();
  await hello.remove();
  await phone.remove();
});

journey("a late answer to an older code does not end a newer link", async ({ page, daemon, context }) => {
  await signedIn({ daemon, context });
  await page.authenticator();
  const first = daemon.link();
  await page.goto(first.url);
  await heading(page, "Create your key").waitFor();
  for (const code of daemon.codes.values()) code.expires = 0;
  const release = daemon.hold("/api/maintainer/enrol");
  await button(page, "Use Windows Hello").click();
  await expect.poll(() => daemon.enrolments.length).toBe(1);
  // Meanwhile a new link: the first code had run out, and its answer comes last.
  const second = daemon.link();
  await page.goto(second.url);
  release();
  await expect.poll(() => page.evaluate(() => document.querySelector("#settings-passkeys .step").getAttribute("aria-busy"))).toBe("false");
  await heading(page, "Create your key").waitFor();
  await button(page, "Use Windows Hello").click();
  await heading(page, "Last step: answer y in the terminal").waitFor();
  expect(await panel(page).textContent()).not.toContain("no longer works");
});

journey("the page stops reading the keys once it is left", async ({ page, daemon, context }) => {
  await signedIn({ daemon, context });
  await settings(page);
  await heading(page, "Make a key for this Console").waitFor();
  // Left while a read is under way.
  const reads = daemon.reads;
  const release = daemon.hold("/api/maintainer");
  await expect.poll(() => daemon.reads, { timeout: 8000 }).toBeGreaterThan(reads);
  await page.goto(`${origin}/ui/#/graph`);
  await panel(page).waitFor({ state: "detached" });
  release();
  const after = daemon.reads;
  await page.waitForTimeout(7000);
  expect(daemon.reads).toBe(after);
});

journey("each key's own button uses that key and no other", async ({ page, daemon, context }) => {
  await signedIn({ daemon, context });
  daemon.addKey({ label: "Phone" });
  const laptop = daemon.addKey({ label: "Laptop", signs_in_as: null });
  await page.addInitScript(() => {
    window.offered = [];
    navigator.credentials.get = async (o) => {
      window.offered.push(o.publicKey.allowCredentials.map((c) => btoa(String.fromCharCode(...new Uint8Array(c.id))).replaceAll("+", "-").replaceAll("/", "_").replaceAll("=", "")));
      throw new DOMException("closed", "NotAllowedError");
    };
  });
  await settings(page);
  await heading(page, "Your key").waitFor();
  await button(page, "Use it to sign in").click();
  await expect.poll(() => page.evaluate(() => window.offered)).toEqual([[laptop.credential_id]]);
});

journey("the phone that signed in here does not count as a key on this computer", async ({ page, daemon, context }) => {
  // The phone makes the first key, then signs in on another computer.
  const phone = await page.authenticator("usb");
  await throughTheLink(page, daemon.link());
  await button(page, "Use a phone or a security key").click();
  await heading(page, "Last step").waitFor();
  daemon.sayYes();
  await heading(page, "Your key works").waitFor();
  await page.evaluate(() => localStorage.clear());
  daemon.sessions.clear();
  await page.reload();
  await dialog(page).getByRole("button", { name: "Use a phone or a security key" }).click();
  await heading(page, "Your key works").waitFor();
  const hello = await page.authenticator();
  await page.reload();
  await button(page, "Add another device").click();
  await heading(page, "Add another device").waitFor();
  await oneStep(page);
  expect(await panel(page).locator(".btn-primary").first().textContent()).toContain("Use Windows Hello");
  expect(await button(page, "Use a phone or a security key").count()).toBe(1);
  await hello.remove();
  await phone.remove();
});

journey("the rare states, too, are one step each", async ({ newPage, daemon, context }) => {
  await signedIn({ daemon, context });
  const look = async (text, before) => {
    const p = await newPage();
    await before?.(p);
    await settings(p);
    await (typeof text === "string" ? heading(p, text) : panel(p).getByText(text)).first().waitFor();
    if (typeof text === "string") await oneStep(p);
    await p.close();
  };
  const release = daemon.hold("/api/maintainer");
  await look(/Reading your keys\./);
  release();
  daemon.status = [404, { error: "not_found" }];
  await look("Update the daemon to use keys");
  daemon.status = [401, { error: "authentication_required" }];
  await look("This daemon cannot use keys");
  daemon.status = [403, { error: "principal_not_admitted" }];
  await look("This sign-in cannot use keys");
  daemon.status = null;
  await look("This browser cannot use keys", (p) => p.addInitScript(() => delete window.PublicKeyCredential));
  daemon.addKey({ active_from: Date.now() / 1000 + 80000 });
  await look("Your new key works from");
  // A device without its own unlock, and one that is not signed in.
  daemon.keys.length = 0;
  const p = await newPage();
  await p.addInitScript(() => { PublicKeyCredential.isUserVerifyingPlatformAuthenticatorAvailable = async () => false; });
  await p.goto(daemon.link().url);
  await heading(p, "Create your key").waitFor();
  await panel(p).getByText("no fingerprint, face or PIN sign-in").waitFor();
  await oneStep(p);
  await p.close();
  daemon.sessions.clear();
  await look("Sign in to see your keys");
});

journey("sign in with this device's key; a device without one is told what else works", async ({ page, daemon, context }) => {
  await signedIn({ daemon, context });
  const hello = await page.authenticator();
  await page.goto(daemon.link().url);
  await button(page, "Use Windows Hello").click();
  await heading(page, "Last step: answer y in the terminal").waitFor();
  daemon.sayYes();
  await heading(page, "Done. Your key works.").waitFor();

  daemon.sessions.clear();
  await page.evaluate(() => localStorage.removeItem("pl_token"));
  await page.reload();
  await dialog(page).getByRole("button", { name: "Sign in with Windows Hello" }).waitFor();
  await hello.verify(false);
  await dialog(page).getByRole("button", { name: "Sign in with Windows Hello" }).click();
  await dialog(page).getByText("If this device has no key yet, use your phone, a security key or a code.").waitFor();
  expect(await dialog(page).textContent()).toContain(COMMAND + " --replace");
  await dialog(page).getByText("Lost your key, or never made one?").click();
  await commandsFit(page, "dialog[open]");
  await hello.verify(true);
  await dialog(page).getByRole("button", { name: "Sign in with Windows Hello" }).click();
  await heading(page, "Your key works").waitFor();
  expect([...daemon.sessions.values()].map((s) => s.key)).toEqual([daemon.keys[0].credential_id]);
});

journey("a wrong address gets one sentence and the right link", async ({ page, daemon, context }) => {
  await signedIn({ daemon, context });
  daemon.address = "https://console.example.com:8443";
  daemon.addKey();
  await settings(page);
  await heading(page, "Open the Console at its key address").waitFor();
  await oneStep(page);
  expect(await panel(page).getByRole("link", { name: "Open it there" }).getAttribute("href")).toBe(
    "https://console.example.com:8443/ui/#/settings?section=passkeys",
  );
});
