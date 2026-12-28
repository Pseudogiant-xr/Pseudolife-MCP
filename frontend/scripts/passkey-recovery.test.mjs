import { mkdtemp, rm } from "node:fs/promises";
import { test, expect, onTestFinished } from "vitest";
import { chromium } from "playwright-core";
import { createServer } from "vite";
import { svelte } from "@sveltejs/vite-plugin-svelte";

test("rendered passkey recovery", async () => {
  // Optimizing in the dev server's cache can invalidate its live imports.
  const cacheDir = await mkdtemp("node_modules/.vite-passkey-");
  onTestFinished(() => rm(cacheDir, { recursive: true, force: true }));
  // Never load the development config's daemon proxies.
  const server = await createServer({
    cacheDir,
    configFile: false,
    plugins: [svelte()],
    base: "/ui/",
    server: { host: "localhost", port: 0, hmr: false },
  });
  try {
    await server.listen();
    const origin = new URL(server.resolvedUrls.local[0]).origin;
    // Chrome's start is the machine's speed, not what this test is about: a
    // hosted runner once needed more than 15 seconds for it (issue #2570).
    const browser = await chromium.launch({ channel: "chrome", timeout: 90000 });
    try {
      const page = await browser.newPage({ serviceWorkers: "block" });
      page.setDefaultTimeout(15000);
      const errors = [];
      page.on("pageerror", (error) => errors.push(error.message));
      await page.route("**/*", (route) =>
        new URL(route.request().url()).origin === origin ? route.continue() : route.abort(),
      );
      await page.goto(origin + "/ui/src/passkey-recovery.test.html");
      await page.waitForFunction(() => /^(Passed|Failed:)/.test(document.querySelector("output")?.textContent));
      expect(await page.locator("output").textContent()).toBe("Passed");
      expect(errors).toEqual([]);
    } finally {
      await browser.close();
    }
  } finally {
    await server.close();
  }
}, 180000);
