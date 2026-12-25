const assert = require("node:assert/strict");
const { mkdir } = require("node:fs/promises");
const { join } = require("node:path");
const { chromium } = require(process.env.HANDY_PLAYWRIGHT ?? "playwright");
const fixture = require("./shell-browser.cjs");

const dist = process.env.HANDY_BASELINE_DIST ?? process.env.HANDY_AFTER_DIST;
const screenshots = process.env.HANDY_BROWSER_SCREENSHOTS;

function reviewFixture() {
  const invoke = window.__TAURI_INTERNALS__.invoke;
  window.reviewStarts = [];
  window.__TAURI_INTERNALS__.invoke = async (command, args) => {
    const context = { sessionId: "fixture-shell", configRevision: 7 };
    const omissions = [{ kind: "machine", id: "local", message: "Absolute paths are omitted." }];
    const missingBindings = [{ id: "source", name: "Local source checkout", kind: "worktree" }];
    switch (command) {
      case "preview_launch_plan":
        return {
          nodes: { api: { kind: "process", instanceId: "7:defaultapi" } }, edges: [],
          acquisitions: [{ serviceId: "api", action: "checkExisting" }],
          startOrder: ["api"], releaseOrder: ["api"],
        };
      case "resource_plan":
        return {
          ...context, runtimeRevision: 1, labId: args.labId, policyRevision: 2, status: "insufficient",
          dimensions: [
            { dimension: "cpu", additional: 600, usable: 2400, remaining: 1800 },
            { dimension: "memory", additional: 2 ** 30, usable: 2 ** 29, shortfall: 2 ** 29 },
          ], contributors: [], unresolvedServiceIds: [], optionalUnknowns: ["additionalDisk"],
        };
      case "plugin:dialog|open": return "/fixture/portable.json";
      case "preview_portable_export":
        return { ...context, omissions, missingBindings, bundle: { version: 1, definitions: ["api"] } };
      case "preview_portable_import_file":
        return {
          ...context, omissions, missingBindings, previewId: "fixture-preview", reused: [],
          additions: [{ bundleId: "api", name: "Portable Payments API", kind: "service", localId: "api" }],
        };
      case "apply_portable_import":
        return { ...context, mapping: { api: "portable-payments" } };
      case "start_target":
        window.reviewStarts.push(args);
        return { id: "fixture-start" };
      case "get_snapshot": {
        const snapshot = await invoke(command, args);
        if (sessionStorage.getItem("handyFixtureEmpty")) {
          snapshot.config.projects = {};
          snapshot.config.commands = {};
          snapshot.config.groups = {};
          snapshot.runtime = [];
          snapshot.activations = [];
        }
        return snapshot;
      }
      default: return invoke(command, args);
    }
  };
}

async function check() {
  if (screenshots) await mkdir(screenshots, { recursive: true });
  const browser = await chromium.launch({ headless: true, executablePath: process.env.HANDY_CHROME });
  try {
    for (const [width, height] of [[1440, 900], [880, 600], [1180, 760]]) {
      const page = await browser.newPage({ viewport: { width, height }, reducedMotion: "reduce" });
      page.setDefaultTimeout(7500);
      await page.addInitScript(`(${fixture})();(${reviewFixture})();`);
      if (dist)
        await page.route("**/*", (route) => {
          const { pathname } = new URL(route.request().url());
          return route.fulfill({ path: join(dist, pathname === "/" ? "index.html" : pathname) });
        });
      await page.goto(dist ? "https://fixture.invalid/" : (process.env.HANDY_UI_URL ?? "http://127.0.0.1:4181/"));
      const search = page.getByRole("searchbox", { name: "Search stacks and services" });
      const ownership = page.getByRole("combobox", { name: "Ownership" });
      const table = page.getByRole("table");
      await table.getByText("Fixture stack", { exact: true }).first().waitFor();
      const searchBounds = await search.boundingBox();
      const filterBounds = await ownership.boundingBox();
      if (!process.env.HANDY_REVIEW_ONLY) {
      assert.ok(searchBounds.width >= 210, "Search remains usable at narrow widths");
      if (width >= 1000)
        assert.ok(searchBounds.width <= 460, "Search should not stretch through unused workspace");
      assert.ok(filterBounds.x >= searchBounds.x + searchBounds.width, "Filters stay beside search at supported widths");
      const main = page.locator("main");
      assert.ok(await main.evaluate((el) => el.scrollWidth === el.clientWidth));
      for (const [name, caption] of [["Stack", "All stacks"], ["Health", "Any health"], ["Ownership", "All owners"]]) {
        const label = await page.getByRole("combobox", { name }).evaluate((select) => {
          const css = getComputedStyle(select);
          const measure = document.createElement("canvas").getContext("2d");
          measure.font = `${css.fontWeight} ${css.fontSize} ${css.fontFamily}`;
          const text = select.selectedOptions[0].text;
          const available = select.clientWidth - parseFloat(css.paddingLeft) - parseFloat(css.paddingRight);
          return { text, available, required: Math.ceil(measure.measureText(text).width) };
        });
        assert.equal(label.text, caption);
        assert.ok(label.available >= label.required + 4,
          `${width}px ${caption}: ${label.available}px for ${label.required}px of text beside the chevron`);
      }
      }
      if (screenshots) await page.screenshot({ path: join(screenshots, `workspace-layout-${width}.png`) });
      await search.fill("xyz has no matching service");
      await page.getByText(/No matches/).waitFor();
      assert.equal(await table.count(), 0);
      await page.getByRole("button", { name: "Reset", exact: true }).click();
      await table.waitFor();
      await page.getByRole("button", { name: "More for Fixture API", exact: true }).click();
      const dialog = page.getByRole("dialog", { name: "Fixture API" });
      await dialog.waitFor();
      await dialog.getByRole("button", { name: "Estimate", exact: true }).waitFor();
      assert.ok(await dialog.evaluate((el) => el.scrollWidth === el.clientWidth));
      if (screenshots) await page.screenshot({ path: join(screenshots, `service-details-${width}.png`) });
      if (width >= 880) {
        const capture = async (label) => {
          if (screenshots) await page.screenshot({ path: join(screenshots, `${label}-${width}.png`) });
        };
        await dialog.getByRole("button", { name: "Estimate", exact: true }).click();
        await page.getByText("Short by 512 MiB", { exact: true }).waitFor();
        await capture("launch-estimate");
        await page.keyboard.press("Escape");
        await page.getByRole("button", { name: "Release", exact: true }).click();
        const release = page.getByRole("dialog", { name: "Release my run?" });
        await release.waitFor();
        assert.equal(await release.getByText(/Shared with Desktop .*\(2 runs\)/).count(), 1);
        await capture("release-review");
        await page.keyboard.press("Escape");
        await page.getByRole("navigation", { name: "Main navigation" }).getByRole("button", { name: /Recipes/ }).click();
        const more = page.getByRole("button", { name: "More for Fixture launch recipe", exact: true });
        await more.click();
        await page.getByRole("button", { name: "Preview launch", exact: true }).click();
        const plan = page.getByRole("dialog", { name: "Recipe launch plan" });
        await plan.getByRole("heading", { name: "Acquisition order" }).waitFor();
        await plan.getByRole("heading", { name: "Release order" }).waitFor();
        await capture("recipe-plan");
        await page.keyboard.press("Escape");
        await more.click();
        await page.getByRole("button", { name: "Export recipe", exact: true }).click();
        const exported = page.getByRole("dialog", { name: "Export portable recipe" });
        await exported.getByRole("heading", { name: "Omitted from the bundle" }).waitFor();
        await exported.getByText("Portable JSON", { exact: true }).click();
        await exported.getByRole("region", { name: "Portable JSON" }).waitFor();
        await capture("portable-export");
        await page.keyboard.press("Escape");
        await page.getByRole("button", { name: "Import recipe", exact: true }).click();
        const imported = page.getByRole("dialog", { name: "Import portable recipe" });
        await imported.getByRole("button", { name: /Choose JSON bundle/ }).click();
        await imported.getByRole("heading", { name: "Local definitions" }).waitFor();
        await capture("portable-import");
        await imported.getByRole("button", { name: "Apply import", exact: true }).click();
        const finished = page.getByRole("dialog", { name: "Recipe imported" });
        await finished.getByText("Local ID portable-payments", { exact: true }).waitFor();
        await capture("portable-verification");
        await finished.getByRole("button", { name: "Done", exact: true }).click();
        await page.getByRole("button", { name: "Run", exact: true }).click();
        const override = page.getByRole("dialog", { name: "Launch may exceed available resources" });
        await override.getByText("Short by 512 MiB", { exact: true }).waitFor();
        await override.getByRole("button", { name: "Start anyway", exact: true }).waitFor();
        await capture("capacity-override");
        await override.locator("form").evaluate((form) => form.requestSubmit());
        assert.ok(await override.isVisible(), "Implicit form submission must not bypass the capacity warning");
        assert.equal(await page.evaluate(() => window.reviewStarts.length), 0);
        await override.getByRole("button", { name: "Start anyway", exact: true }).press("Enter");
        await page.waitForFunction(() => window.reviewStarts.length === 1);
        const applied = await page.evaluate(() => window.reviewStarts[0]);
        assert.deepEqual(applied.target, { kind: "group", id: "recipe" });
        assert.equal(applied.labId ?? "default", "default");
        if (width === 880 && !process.env.HANDY_REVIEW_ONLY) {
          await page.evaluate(() => sessionStorage.setItem("handyFixtureEmpty", "true"));
          await page.reload();
          await page.getByText("Make your first stack", { exact: true }).waitFor();
          assert.equal(await page.getByRole("button", { name: "Add a stack", exact: true }).count(), 1);
          assert.equal(await page.getByRole("button", { name: "Get started", exact: true }).count(), 0);
          await capture("empty-stacks");
          await page.getByRole("navigation", { name: "Main navigation" }).getByRole("button", { name: /Recipes/ }).click();
          await page.getByText("Build a launch recipe", { exact: true }).waitFor();
          assert.equal(await page.getByRole("button", { name: "New recipe", exact: true }).count(), 1);
          await page.getByRole("button", { name: "Import recipe", exact: true }).waitFor();
          await capture("empty-recipes");
        }
      }
      await page.close();
    }
  } finally {
    await browser.close();
  }
}

check().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
