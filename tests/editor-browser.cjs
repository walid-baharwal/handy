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
          groups: {
            existing: {id:"existing",name:"Saved routine",targets:[{kind:"project",id:"stack"}]},
          },
        },
        runtime: [],
        activations: [],
        operations: [],
        mcp: { enabled: false, connectionFile: "" },
        labs: [{ labId: "default", name: "Default", namespace: "fixture-default", createdAt: 1 }],
      };
      const fixtureMode = new URL(location.href).searchParams.get("mode");
      if (fixtureMode === "onboarding") {
        snapshot.config.projects = {};
        snapshot.config.commands = {};
        snapshot.config.groups = {};
      } else if (fixtureMode) {
        const managed = fixtureMode === "shared";
        const target = {kind:"command",id:"api"};
        Object.assign(snapshot.config.commands.api, {
          statusCommand: "fixture status",
          stopCommand: fixtureMode==="compose" ? "docker compose -f compose.yaml down" : "fixture stop api",
        });
        if (fixtureMode==="scoped") {
          snapshot.config.commands.api.stopCommand = "docker compose -f /tmp/down/compose.yaml stop down";
        }
        if (fixtureMode==="context") {
          snapshot.config.commands.api.stopCommand = "docker --context local compose down";
        }
        if (fixtureMode==="structured") {
          delete snapshot.config.commands.api.stopCommand;
          delete snapshot.config.commands.api.statusCommand;
          snapshot.desktopExecutions = {api:{
            start:{executable:"fixture",args:["start"]},
            status:{executable:"fixture",args:["status"]},
            cleanup:{executable:"fixture",args:["stop","api"]},
          }};
        }
        snapshot.runtime = [{labId:"default",instanceId:"7:defaultapi",commandId:"api",status:"running",managed,health:"healthy",statusUnknown:fixtureMode==="unknown"}];
        if (managed) snapshot.activations = ["ui","mcp"].map(kind=>({
          id:"run-"+kind, labId:"default",target,actor:{kind,sessionId:kind+"-owner"},serviceIds:["api"],state:"active",
        }));
      }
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
            case "stop_target":
            case "stop_activation":
              await new Promise(resolve => {window.finishStop=resolve});
              return cmd==="stop_target"?[{}]:{};
            case "read_logs":
            case "read_log_history": return { entries: [], hasOlder: false };
            case "plugin:event|listen": return 1;
            case "plugin:event|unlisten": return null;
            case "plugin:dialog|open": return "/tmp/handy-fixture-project";
            case "detect_commands":
              if(window.delayDetect){
                window.delayDetect=false;
                await new Promise(resolve=>{window.finishDetection=resolve});
                return [{name:"Stale detection",source:"fixture",command:"stale",cwd:"."}];
              }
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
    const project = page.getByRole("dialog", { name: "Add stack", exact: true });
    assert.equal(await inDialog(project), true);
    await button(project, "Browse…").click();
    await project.getByText("Long command fixture", { exact: true }).waitFor();
    assert.equal(await project.getByLabel("Stack folder").inputValue(), "/tmp/handy-fixture-project");
    await noHorizontalScroll(project);
    const folder=project.getByLabel("Stack folder");
    await page.evaluate(()=>{window.delayDetect=true});
    await button(project,"Browse…").click();
    await page.waitForFunction(()=>!!window.finishDetection);
    await folder.fill("/tmp/handy-fixture/");
    await project.getByText(/Existing stack “Fixture stack”/).waitFor();
    await folder.fill("/tmp/other-root");
    assert.equal(await project.getByText(/Existing stack/).count(), 0);
    assert.equal(await project.getByText("Long command fixture").count(), 0);
    await button(project, "Browse…").click();
    await project.getByText("Long command fixture").waitFor();
    await page.evaluate(()=>window.finishDetection());
    await page.evaluate(()=>new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve))));
    assert.equal(await project.getByText("Stale detection").count(),0);
    await project.getByText("Long command fixture").waitFor();
    await page.mouse.click(5,5);
    await button(page,"Keep editing").click();
    assert.equal(await folder.inputValue(), "/tmp/handy-fixture-project");
    const projectName = project.getByLabel("Stack name", { exact: true });
    const nativeLabels = { project: await projectName.getAttribute("aria-label") };
    await projectName.fill(" fixture STACK ");
    await project.getByText(/Existing stack “Fixture stack”/).waitFor();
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
    const advanced = listener.getByText("Status and cleanup", {exact:true});
    await advanced.press("Enter");
    await listener.getByLabel("Cleanup executable").waitFor();
    for (const width of [1280, 760, 880]) {
      await page.setViewportSize({ width, height: 600 });
      await noHorizontalScroll(project);
      const geometry = await listener.evaluate((card) => {
        const fields = [...card.querySelectorAll("input")];
        const name = fields[0].getBoundingClientRect();
        const number = card.querySelector(".drag-index").getBoundingClientRect();
        const remove = card.querySelector(".icon-danger").getBoundingClientRect();
        return {
          labels: fields.every((input) => input.labels[0]?.innerText.trim()),
          gap: parseFloat(getComputedStyle(card.querySelector(".split-fields")).columnGap),
          row: [name, number, remove].map((rect) => Math.round(rect.top + rect.height / 2)),
          fits: fields.every((input) => input.offsetWidth <= input.parentElement.clientWidth),
        };
      });
      assert(geometry.labels, "Filled commands retain visible field labels");
      assert(geometry.gap >= 8 && geometry.fits, "Paired inputs fit with space for focus rings");
      assert.equal(new Set(geometry.row).size, 1, "Command number, name and remove action line up");
    }
    assert(await listener.getByLabel("Cleanup executable").isVisible());
    await advanced.press("Enter");
    assert(await listener.getByLabel("Cleanup executable").isHidden());
    const args = listener.getByLabel("Start arguments as a JSON array");
    await args.fill("[true]");
    const preview = button(project, "Preview stack");
    await preview.click();
    assert.match(await args.evaluate((element) => element.validationMessage), /JSON array of strings/);
    assert.equal(calls.some(({ cmd }) => cmd === "preview_desktop_project"), false);
    await args.fill('["ready"]');
    const firstCard = project.getByRole("group", {name:"Command 1",exact:true});
    await firstCard.getByText("Status and cleanup",{exact:true}).click();
    await firstCard.getByLabel("Status executable").fill("curl");
    const badStatus=firstCard.getByLabel("Status arguments as a JSON array");
    await badStatus.fill("not-json");
    await firstCard.getByText("Status and cleanup",{exact:true}).click();
    await preview.click();
    await badStatus.waitFor();
    assert(await focused(badStatus) && await reachable(badStatus), "Invalid command is revealed and focused");
    await badStatus.fill("[]");
    await project.getByLabel("Jump to command").selectOption({label:"4 · Listener"});
    assert(await focused(listener.getByLabel("Command name")));

    await preview.hover();
    assert.equal(await preview.evaluate((element) => element.matches(":hover")), true);
    await preview.click();
    await project.getByRole("heading", { name: "Preview changes" }).waitFor();
    await button(project, "Back to draft").click();
    assert.equal(await inDialog(project), true);
    assert.equal(await project.getByLabel("Stack name").inputValue(), "Fixture draft");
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
    await button(page,"Discard changes").click();
    await project.waitFor({ state: "hidden" });
    assert.equal(await focused(addStack), true);

    const more = button(page, "More for Fixture stack");
    await more.click();
    await button(page, "Export stack").click();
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
    const recipe = page.getByRole("dialog", { name: "New recipe", exact: true });
    const recipeName = recipe.getByLabel("Recipe name", { exact: true });
    nativeLabels.recipe = await recipeName.getAttribute("aria-label");
    await recipeName.fill(" Saved Routine ");
    await recipe.getByText(/Existing recipe “Saved routine”/).waitFor();
    await recipeName.fill("Fixture recipe");
    const service = recipe.getByRole("checkbox", { name: /Fixture API/ });
    nativeLabels.target = await service.getAttribute("aria-label");
    nativeLabels.targetDescription = await service.evaluate((element) => {
      const descriptionId = element.getAttribute("aria-describedby");
      return descriptionId && document.getElementById(descriptionId)?.textContent?.slice(0, 10);
    });
    const targetHeight = () => service.evaluate((element) => element.closest("label").offsetHeight);
    const heightBeforeSelection = await targetHeight();
    await service.check();
    assert.equal(await targetHeight(), heightBeforeSelection, "Choosing a service keeps nearby rows in place");
    await noHorizontalScroll(recipe);
    assert(await service.evaluate((element) => {
      const row = element.closest("label");
      return row.scrollWidth <= row.clientWidth && parseFloat(getComputedStyle(row.querySelector("strong")).fontSize) >= 13;
    }), "Target names stay readable alongside long commands");
    const targetSummary = recipe.locator(".modal-actions").getByRole("status");
    assert(await reachable(targetSummary), "Selection count stays visible above the footer");
    const fullCommand = recipe.getByText("Service", {exact:true}).locator("..").locator("small");
    assert.equal(await fullCommand.getAttribute("title"), "synthetic-" + "x".repeat(1600));
    // The saved recipe names the entire stack. The new recipe selects its only service.
    await recipe.getByText(/Existing recipe “Saved routine”/).waitFor();
    const search = recipe.getByLabel("Add targets");
    nativeLabels.search = await search.getAttribute("aria-label");
    await search.fill("query with no match");
    await recipe.getByText("No targets match your search.", { exact: true }).waitFor();
    await recipe.getByRole("status").filter({ hasText: "1 target selected" }).waitFor();
    await search.fill("Fixture API");
    assert.equal(await service.isChecked(), true);
    await noHorizontalScroll(recipe.locator(".target-picker"));
    await button(recipe, "Preview recipe").click();
    await recipe.getByRole("heading", { name: "Preview changes" }).waitFor();
    await button(recipe, "Back to draft").click();
    assert.equal(await inDialog(recipe), true);
    assert.equal(await recipe.getByLabel("Recipe name").inputValue(), "Fixture recipe");
    assert.equal(await service.isChecked(), true);
    await page.keyboard.press("Escape");
    await button(page,"Discard changes").click();
    await recipe.waitFor({ state: "hidden" });
    assert.equal(await focused(addRecipe), true);
    assert.deepEqual(nativeLabels, {
      project: "Stack name",
      recipe: "Recipe name",
      target: "Fixture API",
      targetDescription: "synthetic-",
      search: "Add targets",
    });
    const emptyUrl = new URL(process.env.HANDY_UI_URL ?? "http://127.0.0.1:4181/");
    emptyUrl.searchParams.set("mode","onboarding");
    await page.goto(emptyUrl.href,{waitUntil:"domcontentloaded"});
    await page.getByText(/Choose a folder.*Run a service.*Logs.*release your run/).waitFor();
    assert.equal(await button(page,"Add a stack").count(),1);
    await button(page,"Add a stack").press("Enter");
    await project.getByText(/shared across labs/).waitFor();
    await button(project,"Cancel").click();
    for(const mode of ["unknown","compose","context","scoped","external","structured","shared"]){
      const url = new URL(process.env.HANDY_UI_URL ?? "http://127.0.0.1:4181/");
      url.searchParams.set("mode",mode);
      await page.goto(url.href,{waitUntil:"domcontentloaded"});
      const row=page.locator(".table-child-row").filter({hasText:"Fixture API"});
      await row.waitFor();
      if(mode==="unknown"){
        assert.equal(await button(row,"Check status").isDisabled(),true);
        continue;
      }
      const count = calls.filter(call=>call.cmd.startsWith("stop_")).length;
      const trigger=button(row,mode==="shared"?"Release":"Stop");
      await trigger.click();
      const action=mode==="shared"?"Release my run":"Stop external service";
      const dialog=page.getByRole("dialog",{name:action+"?"});
      await dialog.waitFor();
      assert.equal(calls.filter(call=>call.cmd.startsWith("stop_")).length,count);
      if(mode==="compose" || mode==="context"){
        assert.equal(await button(dialog,action).isDisabled(),true);
        await button(dialog,"Cancel").click();
        continue;
      }
      if (mode==="scoped") await dialog.getByText(/stop down/).waitFor();
      else await dialog.getByText(mode==="shared"?/Shared with Agent mcp-owne/:mode==="structured"?/"args":\["stop","api"\]/:/fixture stop api/).waitFor();
      await button(dialog,action).click();
      await page.waitForFunction(()=>!!window.finishStop);
      const pending=button(row,mode==="shared"?"Releasing…":"Stopping…");
      assert.equal(await pending.isDisabled(),true);
      const submitted = calls.filter(call=>call.cmd.startsWith("stop_"));
      assert.equal(submitted.length,count+1);
      if(mode==="shared"){
        assert.equal(submitted.at(-1).cmd,"stop_activation");
        assert.equal(submitted.at(-1).args.activationId,"run-ui");
      }else{
        assert.equal(submitted.at(-1).cmd,"stop_target");
        assert.equal(submitted.at(-1).args.externalRevision,7);
      }
      await page.evaluate(()=>window.finishStop());
      await trigger.waitFor();
    }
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
