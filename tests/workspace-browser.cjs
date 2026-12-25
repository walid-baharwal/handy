// Same local Playwright/Vite environment as shell-browser.cjs.
// HANDY_BASELINE_DIST points to an archived dist/ for comparative measurements.
const { chromium } = require(process.env.HANDY_PLAYWRIGHT ?? "playwright");
const assert = require("node:assert/strict");
const { mkdir } = require("node:fs/promises");
const { join } = require("node:path");
const fixture = require("./shell-browser.cjs");
const baseline = process.env.HANDY_BASELINE_DIST;
const dist = baseline ?? process.env.HANDY_AFTER_DIST;
const screenshots = process.env.HANDY_BROWSER_SCREENSHOTS;
function scale(count) {
  const invoke = window.__TAURI_INTERNALS__.invoke;
  window.__TAURI_INTERNALS__.invoke = async (action, args) => {
    if (action === "resource_policy") return { services: [] };
    if (action === "preview_launch_plan") return { nodes: {}, edges: [], acquisitions: [] };
    const data = await invoke(action, args);
    if (action !== "get_snapshot") return data;
    const { config, runtime } = data;
    for (let i = 1; i < count; i++) {
      const id = "api" + i;
      config.commands[id] = {
        ...config.commands.api,
        id,
        name: i === 2 ? "A".repeat(150) : "Payments " + i,
        command: "/example/" + "long-path/".repeat(30),
      };
      config.projects.stack.commandIds.push(id);
      if (i === 3)
        runtime.push({
          ...runtime[0],
          commandId: id,
          instanceId: runtime[0].instanceId + i,
          health: "unhealthy",
          managed: false,
        });
    }
    runtime[0].worktree = { bindingId: "source", revision: "bf8172ad8686244fe24f", dirty: false };
    config.groups.recipe.targets = [{ kind: "project", id: "stack" }];
    data.reuseFacts.api.ownershipCount = 12;
    data.activations = Array.from({ length: 12 }, (_, i) => ({
      ...data.activations[0],
      id: "id-" + i,
    }));
    return data;
  };
}
async function check() {
  if (screenshots) await mkdir(screenshots, { recursive: true });
  const browser = await chromium.launch({
    headless: true,
    executablePath: process.env.HANDY_CHROME,
  });
  try {
    for (const [width, height, count] of [
      [880, 600, 32],
      [1180, 760, 100],
      [1440, 900, 32],
      [880, 600, 100],
    ]) {
      const p = await browser.newPage({ viewport: { width, height }, reducedMotion: "reduce" });
      p.setDefaultTimeout(7500);
      const errors = [];
      p.on("pageerror", (e) => errors.push(e.message));
      await p.addInitScript(`(${fixture.toString()})();(${scale.toString()})(${count})`);
      if (dist)
        await p.route("**/*", (r) => {
          const u = new URL(r.request().url());
          return r.fulfill({ path: join(dist, u.pathname === "/" ? "index.html" : u.pathname) });
        });
      const url = dist
        ? "http://fixture.invalid/"
        : (process.env.HANDY_UI_URL ?? "http://127.0.0.1:4181/");
      const shot = async (name) => {
        if (screenshots)
          await p.screenshot({
            path: join(
              screenshots,
              (baseline ? "before-" : "") + name + "-" + width + "-" + count + ".png",
            ),
          });
      };
      const paint = () =>
        p.evaluate(
          () =>
            new Promise((resolve) =>
              requestAnimationFrame(() =>
                requestAnimationFrame(() => resolve(Math.round(performance.now()))),
              ),
            ),
        );
      const tab = (name) => p.locator("nav").getByRole("button", { name });
      const button = (name) => p.getByRole("button", { name, exact: true });
      const start = async () => {
        await p.goto(url);
        await p.locator("table").getByText("Fixture stack", { exact: true }).first().waitFor();
        return paint();
      };
      const cold = await start(),
        warm = await start();
      const stats = await p.evaluate(() => ({
        buttons: document.querySelectorAll("main button").length,
        rows: Array.from(document.querySelectorAll("tr")).filter(
          (row) =>
            row.innerText.includes("Logs") && row.getBoundingClientRect().bottom <= innerHeight,
        ).length,
        overflow:
          document.querySelector("main").scrollWidth - document.querySelector("main").clientWidth,
      }));
      await shot("stacks");
      const search = p.getByRole("searchbox", { name: "Search stacks and services" });
      let searchMs = null;
      if (!baseline) {
        const before = await p.evaluate(() => performance.now());
        await search.fill("Payments " + (count - 1));
        await p.waitForFunction(() => document.querySelectorAll(".table-child-row").length === 1);
        searchMs = Math.round((await paint()) - before);
        await button("Run all " + count).waitFor();
        await button("Reset").click();
      }
      const scrolled = await p.evaluate(() => {
        let el = document.querySelector("main");
        el.scrollTop = 950;
        return el.scrollTop;
      });
      const before = await p.evaluate(() => performance.now());
      await tab(/Recipes/).click();
      await p.getByText("Fixture launch recipe", { exact: true }).first().waitFor();
      const navMs = Math.round((await paint()) - before);
      if (!baseline) {
        assert.equal(
          await p.locator(".table-child-row").count(),
          0,
          "Large recipes initially show the total without mounting every service",
        );
        await button("Run all " + count).waitFor();
        const recipeSearch = p.getByRole("searchbox", { name: "Search recipes and services" });
        await recipeSearch.fill("payments 3");
        await p.getByText("Payments 3", { exact: true }).waitFor();
        await recipeSearch.fill("");
        await button("Expand Fixture launch recipe").press("Enter");
        assert.equal(await p.locator(".table-child-row").count(), count);
        await tab(/Stacks/).click();
        await tab(/Recipes/).click();
        assert.equal(
          await p.locator(".table-child-row").count(),
          count,
          "User expansion survives navigation",
        );
      }
      await tab(/Stacks/).click();
      await paint();
      const returned = await p.locator("main").evaluate((el) => el.scrollTop);
      await tab(/Console/).click();
      await p.locator(".console").waitFor();
      const logY = async () => Math.round((await p.locator(".console").boundingBox()).y);
      const closed = await logY();
      await (baseline ? p.getByText(/Runtime activity.*12 activations/) : p.getByLabel(/Runtime activity.*12 activations/)).click();
      if (!baseline) await p.locator(".shell-drawer").waitFor();
      const open = await logY();
      console.log({
        width,
        height,
        count,
        cold,
        warm,
        searchMs,
        navMs,
        ...stats,
        scrolled,
        returned,
        closed,
        open,
      });
      if (!baseline) {
        assert.equal(open, closed);
        assert.equal(scrolled, returned);
        assert.ok(stats.rows >= 3);
        assert.equal(stats.overflow, 0);
        assert.ok(stats.buttons < count * 4 + 25);
        await p.keyboard.press("Escape");
        await tab(/Stacks/).click();
        await search.fill("Payments 3");
        await p.getByRole("combobox", { name: "Health" }).selectOption("unhealthy");
        await p.getByRole("combobox", { name: "Ownership" }).selectOption("external");
        await p.getByText("Payments 3", { exact: true }).waitFor();
        assert.equal(await p.locator(".table-child-row").count(), 1);
        await button("Logs").press("Enter");
        await button("Back to service").press("Enter");
        await p.waitForFunction(() => document.activeElement?.textContent === "Logs");
        assert.equal(await search.inputValue(), "Payments 3");
        const env = p.getByRole("combobox", { name: "Run environment" });
        await env.selectOption("fixture");
        await p.waitForFunction(() => document.querySelector("input[type=search]")?.value === "");
        await env.selectOption("default");
        await p.waitForFunction(
          () => document.querySelector("input[type=search]")?.value === "Payments 3",
        );
        await button("Reset").click();
        await p.getByText(/shared · 12/i).filter({visible:true}).waitFor();
        await button("Release").click();
        await p.getByRole("dialog", { name: "Release my run?" }).waitFor();
        await p.getByText(/Other active owners keep their services/).waitFor();
        await p.keyboard.press("Escape");
        assert.equal(
          await p.evaluate(() =>
            window.shellFixtureRequests.some((r) => r.command.startsWith("stop_")),
          ),
          false,
        );
        await button("More for Fixture API").click();
        await p.getByRole("dialog").waitFor();
        await shot("detail");
        await p.keyboard.press("Escape");
        await button("Collapse Fixture stack").click();
        assert.equal(await button("Logs").count(), 0);
        await button("Expand Fixture stack").click();
        if (width === 1180 && count === 100) {
          await button("Enable local automation").click();
          const settings = p.getByText("Automation settings", { exact: true });
          await settings.press("Enter");
          const full = p.getByRole("switch", { name: "Full agent control", exact: true });
          await full.press("Space");
          await p.getByText("Full agent control active", { exact: true }).waitFor();
          await p.locator("main").evaluate((el) => {
            el.scrollTop = 2300;
          });
          await p.setViewportSize({ width: 880, height: 600 });
          await paint();
          const drawer = p.locator(".shell-drawer");
          assert.ok(
            await drawer.evaluate((el) => {
              const bounds = el.getBoundingClientRect();
              const focused = document.activeElement.getBoundingClientRect();
              return (
                bounds.top >= 0 &&
                bounds.bottom <= innerHeight &&
                el.contains(document.activeElement) &&
                focused.top >= bounds.top &&
                focused.bottom <= bounds.bottom
              );
            }),
            "Automation and keyboard focus remain in view after scrolling and resizing",
          );
          await p.keyboard.press("Escape");
          assert.ok(await settings.evaluate((el) => el === document.activeElement));
          await settings.press("Enter");
          await drawer.waitFor();
          await tab(/Recipes/).click();
          await drawer.waitFor({ state: "hidden" });
          await tab(/Stacks/).click();
        }
        await p.addStyleTag({
          content:
            "body, input, button, select, strong, small, code, th, td {font-size: 18px !important}",
        });
        assert.ok(
          await p.evaluate(
            () =>
              document.documentElement.scrollWidth <= innerWidth &&
              document.querySelector("main").scrollWidth <= innerWidth,
          ),
        );
        assert.deepEqual(errors, []);
      }
      await p.close();
    }
  } finally {
    await browser.close();
  }
}
module.exports = scale;
if (require.main === module)
  check().catch((e) => {
    console.error(e);
    process.exitCode = 1;
  });
