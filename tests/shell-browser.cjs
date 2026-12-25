// Serve the frontend locally with Vite and run node tests/shell-browser.cjs.
// HANDY_PLAYWRIGHT and HANDY_CHROME may point to a local installation.
const assert = require("node:assert/strict");
const { mkdir } = require("node:fs/promises");
const { join } = require("node:path");
const { chromium } = require(process.env.HANDY_PLAYWRIGHT ?? "playwright");
const { version } = require("../package.json");

const url = process.env.HANDY_UI_URL ?? "http://127.0.0.1:4181/";
const screenshots = process.env.HANDY_BROWSER_SCREENSHOTS;

function installFixture() {
  const serviceId = "api";
  const sessionId = "fixture-shell";
  const actor = { kind: "ui", sessionId };
  const target = { kind: "command", id: serviceId };
  const stored = JSON.parse(sessionStorage.getItem("handyFixtureAutomation") ?? "{}");
  let automation = stored.automation ?? false;
  let edits = stored.edits ?? false;
  let fullControl = stored.fullControl ?? false;
  const automationStatus = () => ({
    enabled: automation,
    connectionFile: "/tmp/fixture/connection.json",
    definitionEditsEnabled: edits || fullControl,
    fullAgentControlEnabled: fullControl,
  });
  const saveAutomation = () => {
    sessionStorage.setItem("handyFixtureAutomation", JSON.stringify({ automation, edits, fullControl }));
    return automationStatus();
  };
  window.shellFixtureRequests = [];
  window.__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener() {} };
  window.__TAURI_INTERNALS__ = {
    transformCallback() { return 1; },
    async invoke(command, args) {
      window.shellFixtureRequests.push({ command, labId: args?.labId });
      switch (command) {
        case "plugin:event|listen": return 1;
        case "plugin:event|unlisten": return null;
        case "get_snapshot": {
          const labId = args.labId;
          const instanceId = `${labId.length}:${labId}${serviceId}`;
          return {
            sessionId, revision: 1, configRevision: 7,
            config: {
              schemaVersion: 1,
              projects: { stack: { id: "stack", name: "Fixture stack", baseDir: "/tmp/handy-fixture", commandIds: [serviceId] } },
              commands: { api: { id: serviceId, projectId: "stack", name: "Fixture API", cwd: ".", command: "synthetic" } },
              groups: { recipe: { id: "recipe", name: "Fixture launch recipe", targets: [target] } },
            },
            runtime: [{ commandId: serviceId, instanceId, labId, generationId: "fixture-generation", status: "running", managed: true, health: "healthy" }],
            activations: [1, 2, 3].map((id) => ({ id: `fixture-${id}`, target, actor, state: "active", serviceIds: [serviceId], labId })),
            reuseFacts: {api:{action:"inspectExisting",ownershipCount:3}},
            operations: [],
              mcp: automationStatus(),
            labs: [
              { labId: "default", name: "Default lab", namespace: "fixture-default", createdAt: 0 },
              { labId: "fixture", name: "Synthetic lab with a longer descriptive label", namespace: "fixture-other", createdAt: 1 },
            ],
          };
        }
        case "plugin:dialog|open": return "/tmp/synthetic-snapshot.json";
        case "preview_lab_restore_file":
          return {previewId:"synthetic",labId:args.labId,blockers:[],preservedResourceSlots:["database-volume"],changes:[
            {serviceId, current:{image:"preview"}, selected:{image:"baseline"}}
          ]};
        case "read_log_history":
          return {
            entries: [{ sequence: 1, timestamp: 1, commandId: serviceId, labId: args.labId, instanceId: `${args.labId.length}:${args.labId}${serviceId}`, stream: "stdout", text: "Synthetic service output" }],
            watermark: { sessionId, labId: args.labId, sequence: 1 },
            epoch: 0, earliestSequence: 1, hasOlder: false, reset: false, gap: false,
          };
        case "read_logs":
          return {
            entries: [], cursor: args.request.cursor, earliestSequence: 1, hasMore: false, reset: false, gap: false,
          };
        case "set_mcp_access":
          automation = args.enabled;
          if (!automation) {
            edits = false;
            fullControl = false;
          }
          return saveAutomation();
        case "set_definition_edits":
          edits = args.enabled;
          return saveAutomation();
        case "set_full_agent_control":
          fullControl = args.enabled;
          return saveAutomation();
        default:
          throw Error(`Unhandled fixture command: ${command}`);
      }
    },
  };
}

async function checkShell() {
  if (screenshots) await mkdir(screenshots, { recursive: true });
  const browser = await chromium.launch({ executablePath: process.env.HANDY_CHROME, headless: true });
  try {
    const page = await browser.newPage();
    page.setDefaultTimeout(5000);
    const errors = [];
    page.on("pageerror", (error) => errors.push(error.message));
    await page.addInitScript(installFixture);
    const button = (name) => page.getByRole("button", { name, exact: true });
    const tab = (name) => page.getByRole("navigation", { name: "Main navigation" }).getByRole("button", { name });
    const capture = async (name, width) => {
      if (screenshots) await page.screenshot({ path: join(screenshots, `${name}-${width}.png`), animations: "disabled" });
    };

    for (const [width, height] of [[880, 600], [1440,900], [1180, 760]]) {
      await page.setViewportSize({ width, height });
      await page.goto(url);
      if (width >= 1200) {
        const status = page.locator(".sidebar-foot");
        await status.waitFor({ state: "visible" });
        assert.equal(await status.locator("b").textContent(), `v${version}`);
      }
      const environment = page.getByRole("group", { name: "Run environment controls" });
      const lab = environment.getByRole("combobox", { name: "Run environment", exact: true });
      await lab.selectOption("fixture");
      await page.getByRole("table").getByText("Fixture API", { exact: true }).waitFor();
      await page.waitForFunction(() => window.shellFixtureRequests.some(({ command, labId }) => command === "get_snapshot" && labId === "fixture"));
      assert.ok(await page.evaluate(() => window.shellFixtureRequests.every(({ command }) => !["start_target", "stop_target", "stop_activation"].includes(command))));
      const manage = environment.getByRole("button", { name: "Manage run environments" });
      const [picker, managerButton] = await Promise.all([lab.boundingBox(), manage.boundingBox()]);
      assert.deepEqual([picker.y,picker.height,managerButton.y,managerButton.height],[picker.y,36,picker.y,36],"Environment actions align");
      const [strip,heading] = await Promise.all([page.locator(".context-content").boundingBox(),page.locator(".page-header").boundingBox()]);
      assert.ok(Math.abs(strip.x-heading.x)<1 && Math.abs(strip.width-heading.width)<1,"Runtime and workspace edges align");
      await manage.click();
      const manager = page.getByRole("dialog", { name: "Run environments", exact: true });
      await manager.getByText("Stacks and recipes are shared across labs. Each lab has its own runs and logs. Switching labs leaves running services alone.").waitFor();
      const [inspect, backup] = await Promise.all([button("Inspect resources").boundingBox(),button("Export lab snapshot").boundingBox()]);
      assert.ok(backup.x - inspect.x - inspect.width >= 8 || backup.y - inspect.y - inspect.height >= 8, "Environment actions are spaced apart");
      await capture("environment-manager", width);
      await manager.getByLabel("New lab name").fill("Isolated test run");
      await capture("environment-create", width);
      await manager.getByRole("button", {name:"Close",exact:true}).click();
      await button("Keep editing").click();
      assert.equal(await manager.getByLabel("New lab name").inputValue(), "Isolated test run");
      await manager.getByLabel("New lab name").fill("");
      await button("Preview snapshot restore").click();
      await manager.getByText("Restore lab selections").waitFor();
      await capture("environment-restore", width);
      await button("Back to labs").click();
      await manager.getByRole("button", { name: "Close", exact: true }).click();
      assert.equal(await page.evaluate(() => document.documentElement.scrollWidth), width);
      const resources = await tab(/Resources/).boundingBox();
      assert.ok(resources.x + resources.width <= width, "Resources tab fits the viewport");
      assert.ok(await lab.evaluate((element) => {
        const rect = element.getBoundingClientRect();
        return Math.abs(rect.y + rect.height / 2 - element.closest(".shell-activity").getBoundingClientRect().top - element.closest(".shell-activity").getBoundingClientRect().height / 2) <= 10;
      }), "lab picker is vertically centered");

      await tab(/Stacks/).hover();
      assert.deepEqual(await tab(/Stacks/).evaluate((element) => {
        const style = getComputedStyle(element);
        return [style.color, style.backgroundColor];
      }), ["rgb(23, 33, 39)", "rgb(199, 242, 91)"], "selected navigation stays legible on hover");
      const addStack = page.getByRole("button", { name: /Add a stack/ });
      await addStack.hover();
      assert.equal(await addStack.evaluate((element) => getComputedStyle(element).backgroundColor), "rgb(199, 242, 91)", "primary button contrasts immediately on hover");
      const stop = button("Release");
      await stop.hover();
      assert.deepEqual(
        await stop.evaluate((element) => {
          const style = getComputedStyle(element);
          return [style.color, style.backgroundColor];
        }),
        ["rgb(246, 244, 236)", "rgb(157, 48, 38)"],
        "destructive hover keeps readable paper text on deep red",
      );
      const activity = page.getByRole("region", { name: "Shared runtime activity" });
      assert.equal(await activity.evaluate((element) => getComputedStyle(element).backgroundColor), "rgb(246, 244, 236)");
      await button("Enable local automation").waitFor();
      assert.equal(await activity.evaluate((element) => getComputedStyle(element).borderRadius), "0px");
      assert.equal(await lab.getAttribute("title"), "Synthetic lab with a longer descriptive label");
      await page.keyboard.press("Tab");
      await lab.focus();
      assert.equal(await lab.evaluate((element) => getComputedStyle(element).outlineColor), "rgb(91, 130, 255)");
      await capture("stacks", width);

      await page.getByText("Automation settings", { exact: true }).click();
      await button("Integration verification").click();
      const textarea = page.getByRole("dialog", { name: "Integration verification" }).locator("textarea");
      await textarea.waitFor();
      await capture("integration",width);
      await page.keyboard.press("Tab");
      await textarea.focus();
      assert.equal(await textarea.evaluate((element) => getComputedStyle(element).outlineColor), "rgb(91, 130, 255)");
      await page.keyboard.press("Escape");
      await page.getByText("Automation settings", { exact: true }).click();

      await tab(/Recipes/).click();
      const recipeActions = page.locator(".recipe-parent-row .manage-actions button");
      await recipeActions.first().waitFor();
      const importBox = await button("Import recipe").boundingBox();
      const newBox = await page.getByRole("button", { name: /New recipe/ }).boundingBox();
      assert.ok(newBox.x - (importBox.x + importBox.width) >= 6, "separate recipe header actions");
      assert.equal(importBox.height, newBox.height, "recipe header actions have the same height");
      assert.deepEqual(await recipeActions.evaluateAll((buttons) => buttons.flatMap((element) => {
        const text = document.createRange();
        text.selectNodeContents(element);
        return text.getBoundingClientRect().right > element.getBoundingClientRect().right - 2 ? [element.textContent.trim()] : [];
      })), [], "recipe action labels fit their hit areas");
      await capture("recipes", width);

      await tab(/Console/).click();
      const log = page.getByText("Synthetic service output", { exact: true });
      await log.waitFor();
      assert.ok((await log.boundingBox()).y < height - 20, "initial console output fits above the fold");
      assert.equal(await page.locator(".console").evaluate((element) => getComputedStyle(element).scrollbarColor), "rgb(136, 168, 151) rgb(22, 32, 29)");
      await capture("console", width);
      await page.getByLabel(/Runtime activity.*3 activations/).click();
      await button("Release activation").first().waitFor();
      assert.equal(await button("Release activation").count(), 3);
      await capture("runtime",width);

      await tab(/Resources/).waitFor();
      assert.equal(await page.evaluate(() => document.documentElement.scrollWidth), width);
    }
    const handyApp = page.getByLabel("Handy app", { exact: true });
    await handyApp.click();
    await button("Quit Handy").waitFor();
    await page.getByRole("heading",{name:`Handy · v${version}`}).waitFor();
    await capture("app",1180);
    const quit = await button("Quit Handy").boundingBox();
    const note = await page.getByText(/Closing the window keeps services/).boundingBox();
    assert.ok(quit.y>=note.y+note.height, "Read consequences before quitting");
    await page.getByText(/Closing the window keeps services and enabled automation running/).waitFor();
    await page.getByText(/Reopen Handy from the app launcher/).waitFor();
    await page.getByText(/Quit stops managed services across all labs and exits/).waitFor();
    await handyApp.click();
    await page.getByText("Automation settings", { exact: true }).click();
    const full = page.getByRole("switch", { name: "Full agent control", exact: true });
    const edits = page.getByRole("switch", { name: "Allow definition edits", exact: true });
    assert.equal(await full.count(), 0);
    await button("Enable local automation").click();
    await full.waitFor();
    assert.equal(await full.getAttribute("aria-checked"), "false");
    assert.match(await full.textContent(), /\bOFF\b/);
    const warning = await full.evaluate((element) =>
      document.getElementById(element.getAttribute("aria-describedby"))?.textContent,
    );
    assert.match(warning, /run commands/i);
    assert.match(warning, /edit or delete/i);
    assert.match(warning, /local paths/i);
    assert.match(warning, /all connected agents/i);
    assert.match(warning, /approve/i);
    assert.match(warning, /cleanup/i);
    assert.match(warning, /stays on across restarts/i);
    await full.click();
    await page.waitForFunction(() =>
      document.querySelector('[role="switch"][aria-describedby]')?.getAttribute("aria-checked") === "true",
    );
    assert.equal(await edits.getAttribute("aria-checked"), "true");
    await capture("automation",1180);
    assert.equal(await edits.isDisabled(), true);
    assert.match(await full.textContent(), /\bON\b/);
    await page.getByText("Automation settings", { exact: true }).click();
    await full.waitFor({ state: "hidden" });
    const active = page.getByText("Full agent control active", { exact: true });
    for (const colorScheme of ["light", "dark"]) {
      await page.emulateMedia({ colorScheme });
      await active.waitFor({ state: "visible" });
      const contrast = await active.evaluate((element) => {
        const style = getComputedStyle(element);
        const luminance = (color) => color.match(/\d+/g).slice(0, 3)
          .map((channel) => Number(channel) / 255)
          .map((channel) => channel <= 0.04045 ? channel / 12.92 : ((channel + 0.055) / 1.055) ** 2.4)
          .reduce((total, channel, index) => total + channel * [0.2126, 0.7152, 0.0722][index], 0);
        const colors = [luminance(style.color), luminance(style.backgroundColor)].sort((a, b) => b - a);
        return (colors[0] + 0.05) / (colors[1] + 0.05);
      });
      assert.ok(contrast >= 4.5, `full-control indicator contrast in ${colorScheme} mode: ${contrast}`);
    }
    await page.getByText("Automation settings", { exact: true }).click();
    await full.click();
    assert.equal(await full.getAttribute("aria-checked"), "false");
    assert.equal(await edits.getAttribute("aria-checked"), "false");
    await active.waitFor({ state: "hidden" });
    await edits.click();
    await full.click();
    await button("Rotate access").click();
    assert.equal(await full.getAttribute("aria-checked"), "true");
    assert.equal(await edits.getAttribute("aria-checked"), "true");

    await page.reload();
    await active.waitFor({ state: "visible" });
    for (const [width,height] of [[880,600],[1180,760],[1199,760],[1200,760],[1920,1080]]) {
      await page.setViewportSize({width,height});
      await capture("full",width);
      const sidebar=await page.locator(".sidebar").boundingBox();
      const nav=await page.getByRole("navigation").boundingBox();
      if(width>=1200) {
        assert.equal(sidebar.width,212);
        assert.ok(nav.height>160);
        const brand=await page.getByLabel("Handy app").boundingBox();
        // Exercise native metrics plus the shorter badge line box on Ubuntu.
        for (const lineHeight of ["normal", "14px", "17px"]) {
          const style = lineHeight === "normal" ? null : await page.addStyleTag({
            content: `.runtime-count { line-height: ${lineHeight} }`,
          });
          const context = await page.locator(".shell-activity").boundingBox();
          assert.ok(
            Math.abs(brand.y + brand.height - context.y - context.height) < 1,
            `Brand and context bottom edges at width ${width} (${lineHeight}): ${brand.height}px vs ${context.height}px`,
          );
          await style?.evaluate((node) => node.remove());
        }
      } else assert.ok(nav.height<=70);
      await active.waitFor();
      await button("Disable access").waitFor();
      const [strip,header]=await Promise.all([page.locator(".context-content").boundingBox(),page.locator(".page-header").boundingBox()]);
      assert.ok(Math.abs(strip.x-header.x)<1 && Math.abs(strip.width-header.width)<1);
      assert.equal(await page.evaluate(()=>document.documentElement.scrollWidth),width);
    }
    await page.setViewportSize({width:1180,height:760});
    await page.getByText("Automation settings", { exact: true }).click();
    assert.equal(await full.getAttribute("aria-checked"), "true");
    assert.equal(await edits.isDisabled(), true);
    for (const [width,height] of [[1200,380],[880,600],[1180,760]]) {
      await page.setViewportSize({width,height});
      const drawer=await page.locator(".shell-drawer").boundingBox();
      assert.ok(drawer.y>=0 && drawer.y+drawer.height<=height);
      await button("Disable access").scrollIntoViewIfNeeded();
      const disable=await button("Disable access").boundingBox();
      assert.ok(disable.y>=0 && disable.y+disable.height<=height);
    }
    await full.click();
    assert.equal(await edits.getAttribute("aria-checked"), "true");
    assert.equal(await edits.isDisabled(), false);
    await full.click();
    await button("Disable access").click();
    await full.waitFor({ state: "hidden" });
    await page.reload();
    await button("Enable local automation").waitFor();
    assert.equal(await active.count(), 0);
    await page.getByText("Automation settings", { exact: true }).click();
    await button("Enable local automation").click();
    await full.waitFor();
    assert.equal(await full.getAttribute("aria-checked"), "false");
    assert.equal(await edits.getAttribute("aria-checked"), "false");
    assert.deepEqual(errors, []);
  } finally {
    await browser.close();
  }
}

module.exports = installFixture;
if (require.main === module) checkShell().then(() => console.log("Shell browser regressions passed at 880×600 and 1180×760")).catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
