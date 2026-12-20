// Run against the local Vite server with a Playwright installation.
// HANDY_PLAYWRIGHT can point to a local module when it is not installed here.
const { chromium } = require(process.env.HANDY_PLAYWRIGHT ?? "playwright");
const assert = require("node:assert/strict");

async function checkEditors() {
  const browser = await chromium.launch({
    executablePath: process.env.HANDY_CHROME,
    headless: true,
  });
  try {
    const page = await browser.newPage({
      viewport: { width: 880, height: 600 },
      reducedMotion: "reduce",
    });
    page.setDefaultTimeout(5000);
    const calls = [];
    const errors = [];
    page.on("pageerror", (error) => errors.push(error.message));
    await page.exposeFunction("recordEditorCall", (cmd, args) => calls.push({ cmd, args }));
    await page.addInitScript(() => {
      const sessionId = "fixture-editor-session";
      const configRevision = 7;
      const longCommand = "synthetic-" + "x".repeat(1600);
      const snapshot = {
        sessionId,
        revision: 1,
        configRevision,
        config: {
          schemaVersion: 1,
          projects: {
            stack: {
              id: "stack", name: "Fixture stack", baseDir: "/tmp/handy-fixture", commandIds: ["api"],
            },
          },
          commands: {
            api: { id: "api", projectId: "stack", name: "Fixture API", cwd: ".", command: longCommand },
          },
          groups: {},
        },
        runtime: [],
        activations: [],
        operations: [],
        mcp: { enabled: false, connectionFile: "" },
        labs: [{ labId: "default", name: "Default", namespace: "fixture-default", createdAt: 1 }],
      };
      const preview = {
        previewId: "fixture-editor-preview", sessionId, configRevision,
        diff: [{ field: "name", before: "Before", after: "After" }],
        targets: [], missingBindings: [], affectedActiveInstances: [], trustChanges: [],
      };
      window.__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener() {} };
      window.__TAURI_INTERNALS__ = {
        transformCallback() { return 1; },
        async invoke(cmd, args = {}) {
          await window.recordEditorCall(cmd, args);
          switch (cmd) {
            case "get_snapshot": return snapshot;
            case "read_logs":
            case "read_log_history": return { entries: [], hasOlder: false };
            case "plugin:event|listen": return 1;
            case "plugin:event|unlisten": return null;
            case "plugin:dialog|open": return "/tmp/handy-fixture-project";
            case "detect_commands":
              return [{ name: "Long command fixture", source: "fixture", command: longCommand, cwd: "." }];
            case "preview_desktop_project":
            case "preview_desktop_recipe": return preview;
            case "preview_portable_export":
              return {
                sessionId, configRevision, bundle: { long: "X".repeat(5000) },
                omissions: [], missingBindings: [],
              };
            case "apply_definition":
              await new Promise((resolve) => { window.finishFixtureApply = resolve; });
              throw { code: "CONFIG_CONFLICT", message: "Fixture apply conflict" };
            default: throw Error("Unhandled editor fixture: " + cmd);
          }
        },
      };
    });
    const button = (scope, name) => scope.getByRole("button", { name, exact: true });
    const focused = (locator) => locator.evaluate((element) => element === document.activeElement);
    const inDialog = (dialog) => dialog.evaluate((element) => element.contains(document.activeElement));
    const noHorizontalScroll = async (locator) => {
      const widths = await locator.evaluate((element) => [element.clientWidth, element.scrollWidth]);
      assert.equal(widths[1], widths[0]);
    };
    const reachable = (locator) => locator.evaluate((element) => {
      const bounds = element.getBoundingClientRect();
      const target = document.elementFromPoint(bounds.left + bounds.width / 2, bounds.top + bounds.height / 2);
      return element.contains(target);
    });
    await page.goto(process.env.HANDY_UI_URL ?? "http://127.0.0.1:4181/");
    const addStack = button(page, "Add a stack");
    await addStack.click();
    const project = page.getByRole("dialog", { name: "Add project", exact: true });
    assert.equal(await inDialog(project), true);
    await button(project, "Browse…").click();
    await project.getByText("Long command fixture", { exact: true }).waitFor();
    assert.equal(await project.getByLabel("Project folder").inputValue(), "/tmp/handy-fixture-project");
    await noHorizontalScroll(project);
    const projectName = project.getByLabel("Project name", { exact: true });
    const nativeLabels = { project: await projectName.getAttribute("aria-label") };
    await projectName.fill("Fixture draft");

    const add = button(project, "＋ Add manually");
    for (const name of ["API", "Worker", "Migrator", "Listener"]) {
      await add.focus();
      await page.keyboard.press("Enter");
      const card = project.getByRole("group", { name: /^Command / }).last();
      const nameInput = card.getByRole("textbox", { name: "Command name", exact: true });
      assert.equal(await focused(nameInput), true);
      await nameInput.fill(name);
      await card.getByLabel("Start executable").fill("/usr/bin/printf");
      assert.equal(await card.getByLabel("Status arguments as a JSON array").isDisabled(), true);
    }
    const listener = project.getByRole("group", { name: "Command 4", exact: true });
    const args = listener.getByLabel("Start arguments as a JSON array");
    await args.fill("[true]");
    const preview = button(project, "Preview project");
    await preview.click();
    assert.match(await args.evaluate((element) => element.validationMessage), /JSON array of strings/);
    assert.equal(calls.some(({ cmd }) => cmd === "preview_desktop_project"), false);
    await args.fill('["ready"]');
    await preview.hover();
    assert.equal(await preview.evaluate((element) => element.matches(":hover")), true);
    await preview.click();
    await project.getByRole("heading", { name: "Preview changes" }).waitFor();
    await button(project, "Back to draft").click();
    assert.equal(await inDialog(project), true);
    assert.equal(await project.getByLabel("Project name").inputValue(), "Fixture draft");
    assert.deepEqual(JSON.parse(await args.inputValue()), ["ready"]);

    await project.evaluate((element) => { element.scrollTop = element.scrollHeight / 2; });
    assert.equal(await reachable(button(project, "Close dialog")), true);
    assert.equal(await reachable(preview), true);
    await button(project, "Remove Listener").focus();
    await page.keyboard.press("Enter");
    assert.equal(await inDialog(project), true);
    assert.equal(await project.getByRole("group", { name: /^Command / }).count(), 3);
    await preview.click();
    await project.getByRole("heading", { name: "Preview changes" }).waitFor();
    const apply = button(project, "Apply changes");
    await apply.focus();
    await page.keyboard.press("Tab");
    assert.equal(await focused(button(project, "Close dialog")), true);
    await page.keyboard.press("Shift+Tab");
    assert.equal(await focused(apply), true);
    await page.keyboard.press("Enter");
    await page.waitForFunction(() => typeof window.finishFixtureApply === "function");
    assert.equal(await button(project, "Applying…").isDisabled(), true);
    await page.keyboard.press("Escape");
    assert.equal(await project.isVisible(), true);
    await page.evaluate(() => window.finishFixtureApply());
    await project.getByRole("alert").getByText("Fixture apply conflict").waitFor();
    await page.keyboard.press("Escape");
    await project.waitFor({ state: "hidden" });
    assert.equal(await focused(addStack), true);

    await button(page, "Export project").click();
    const exportDialog = page.getByRole("dialog", { name: "Export portable recipe" });
    await exportDialog.getByText("Portable JSON", { exact: true }).click();
    const json = exportDialog.getByRole("region", { name: "Portable JSON", exact: true });
    assert.deepEqual(JSON.parse(await json.textContent()), { long: "X".repeat(5000) });
    const scrollRegion = await json.evaluate((element) => ({
      height: element.clientHeight,
      contentHeight: element.scrollHeight,
      background: getComputedStyle(element).backgroundColor,
    }));
    assert.ok(scrollRegion.height <= 224 && scrollRegion.contentHeight > scrollRegion.height);
    assert.equal(scrollRegion.background, "rgb(255, 254, 249)");
    await noHorizontalScroll(json);
    await exportDialog.getByText("Portable JSON", { exact: true }).focus();
    await page.keyboard.press("Tab");
    assert.equal(await focused(json), true);
    await page.keyboard.press("PageDown");
    await page.waitForFunction((element) => element.scrollTop > 0, await json.elementHandle());
    assert.equal(await reachable(button(exportDialog, "Save portable bundle")), true);
    await page.keyboard.press("Escape");
    await exportDialog.waitFor({ state: "hidden" });

    await page.setViewportSize({ width: 760, height: 600 });
    await page.getByRole("button", { name: /Recipes/ }).click();
    const addRecipe = button(page, "New recipe");
    await addRecipe.click();
    const recipe = page.getByRole("dialog", { name: "New group", exact: true });
    const recipeName = recipe.getByLabel("Group name", { exact: true });
    nativeLabels.recipe = await recipeName.getAttribute("aria-label");
    await recipeName.fill("Fixture recipe");
    const service = recipe.getByRole("checkbox", { name: /Fixture API/ });
    nativeLabels.target = await service.getAttribute("aria-label");
    nativeLabels.targetDescription = await service.evaluate((element) => {
      const descriptionId = element.getAttribute("aria-describedby");
      return descriptionId && document.getElementById(descriptionId)?.textContent?.slice(0, 10);
    });
    await service.check();
    const search = recipe.getByLabel("Add targets");
    nativeLabels.search = await search.getAttribute("aria-label");
    await search.fill("query with no match");
    await recipe.getByText("No targets match your search.", { exact: true }).waitFor();
    await recipe.getByRole("status").filter({ hasText: "1 target selected" }).waitFor();
    await search.fill("Fixture API");
    assert.equal(await service.isChecked(), true);
    await noHorizontalScroll(recipe.locator(".target-picker"));
    await button(recipe, "Preview group").click();
    await recipe.getByRole("heading", { name: "Preview changes" }).waitFor();
    await button(recipe, "Back to draft").click();
    assert.equal(await inDialog(recipe), true);
    assert.equal(await recipe.getByLabel("Group name").inputValue(), "Fixture recipe");
    assert.equal(await service.isChecked(), true);
    await page.keyboard.press("Escape");
    await recipe.waitFor({ state: "hidden" });
    assert.equal(await focused(addRecipe), true);
    assert.deepEqual(nativeLabels, {
      project: "Project name",
      recipe: "Group name",
      target: "Fixture API",
      targetDescription: "synthetic-",
      search: "Add targets",
    });
    assert.deepEqual(errors, []);
    console.log("Project, service, and recipe editor browser checks passed.");
  } finally {
    await browser.close();
  }
}

checkEditors().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
