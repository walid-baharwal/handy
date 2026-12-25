// Serve the frontend locally with Vite, then run node tests/resource-settings-browser.cjs.
// HANDY_PLAYWRIGHT and HANDY_CHROME can point to a local browser installation.
const { chromium } = require(process.env.HANDY_PLAYWRIGHT ?? "playwright");
const assert = require("node:assert/strict");

const width = Number(process.env.HANDY_UI_WIDTH || 880);
const height = Number(process.env.HANDY_UI_HEIGHT || 600);
const url = process.env.HANDY_UI_URL || "http://127.0.0.1:4181/";
async function run(mode) {
  const browser = await chromium.launch({
    executablePath: process.env.HANDY_CHROME,
    headless: true,
  });
  try {
    const page = await browser.newPage({ viewport: { width, height } });
    page.setDefaultTimeout(4500);
    const errors = [],
      calls = [];
    page.on("pageerror", (e) => errors.push(e.message));
    await page.exposeFunction("recordCall", (cmd, args) => calls.push({ cmd, args }));
    await page.addInitScript(
      ({ startApproved, failureMode }) => {
        const sessionId = "fixture-session",
          labId = "fixture",
          serviceId = "api",
          configRevision = 7;
        const labs = ["default", labId, "fixture-neighbor"].map((id) => ({
          labId: id,
          name:
            id === "default" ? "Default lab" : id === labId ? "Synthetic lab" : "Neighbor fixture",
          namespace: "fixture-" + id,
          createdAt: 1,
        }));
        const project = {
          id: "stack",
          name: "Fixture stack",
          baseDir: "/tmp/handy-synthetic",
          commandIds: [serviceId],
        };
        const service = {
          id: serviceId,
          projectId: "stack",
          name: "Fixture API",
          cwd: ".",
          command: "synthetic",
        };
        const instanceId = "7:fixtureapi";
        const artifact = {
          kind: "local",
          identity: "sha256:" + "a".repeat(64),
          platform: "linux/amd64",
          provenance: "configuredLocal",
        };
        const other = { ...artifact, identity: "sha256:" + "b".repeat(64) };
        const candidate = {
          candidateId: "fixture-version",
          sourceId: "fixture-source",
          availability: "selectable",
          artifact: other,
          recordedAt: 1,
          evidence: "inspectedLocalImage",
        };
        const connectivity = {
          labId,
          serviceId,
          mode: "internalBridge",
          alias: "api",
          attached: true,
          peers: [{ serviceId: "db", alias: "db", attached: true }],
        };
        const summary = {
          revision: 1,
          loopbackPort: 18080,
          gatewayContainerPort: 8080,
          data: true,
          configFiles: 0,
          secretInputs: 0,
          environment: 0,
          localEndpoint: false,
        };
        window.fixturePolicyRevision = 1;
        const metric = { value: 0, source: "synthetic", reason: null };
        const dimensions = [
          {
            dimension: "memory",
            total: 1024,
            available: 256,
            reserve: 128,
            usable: 128,
            remaining: -128,
            shortfall: 128,
            additional: 256,
          },
        ];
        const settings = {
          gateway: { containerPort: 8080, hostPort: 18080 },
          data: { target: "/data", format: "v1", volumeId: "old-current" },
        };
        let approved = startApproved,
          estimates = 0;
        const reserve = { cpuPercent: 0, memoryPercent: 0, diskBytes: 0 };
        const budget = { cpuMillis: 500, memoryBytes: 536870912 };
        const delay = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
        window.__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener() {} };
        window.__TAURI_INTERNALS__ = {
          transformCallback() {
            return 1;
          },
          async invoke(cmd, args = {}) {
            await window.recordCall(cmd, args);
            const map = {
              get_snapshot: () => ({
                sessionId,
                revision: 1,
                configRevision,
                config: {
                  schemaVersion: 1,
                  projects: { stack: project },
                  commands: { api: service },
                  groups: {},
                },
                runtime:
                  args.labId === labId
                    ? [
                        {
                          commandId: serviceId,
                          labId,
                          instanceId,
                          generationId: "g",
                          status: "running",
                          managed: true,
                          cleanupPending: false,
                          health: "healthy",
                          container: {
                            imageId: artifact.identity,
                            platform: artifact.platform,
                            verified: true,
                            networkAlias: "api",
                            gatewayPort: 18080,
                          },
                        },
                      ]
                    : [],
                activations: [],
                operations: [],
                mcp: { enabled: false, connectionFile: "" },
                labs,
                unresolvedServiceIds: [],
              }),
              read_logs: () => ({ entries: [], nextCursor: null }),
              resource_status: () => ({
                sessionId,
                labId,
                policyRevision: window.fixturePolicyRevision,
                reserve: { cpuPercent: 0, memoryPercent: 0, diskBytes: 0 },
                host: {
                  sampledAt: 1,
                  processCount: failureMode==="resources-paper" ? {value:null,source:"unavailable"} : metric,
                  gpuStatus: metric,
                  gpus: [],
                  memoryAvailable: metric,
                },
                dimensions: failureMode==="resources-paper" ? [{...dimensions[0],available:null,usable:null}] : dimensions,
              }),
              resource_usage: () => ({ entries: [{serviceId,instanceId,labId,generationId:"previous",coverage:"stale-generation",cpuMillicores:999}] }),
              resource_policy: () => ({
                labId,
                sessionId,
                configRevision,
                policyRevision: window.fixturePolicyRevision,
                reserve,
                services:
                  failureMode === "resources-paper"
                    ? []
                    : [{ serviceId, source: "balanced", request: budget, limitState: "advisory" }],
              }),
              preview_resource_policy: () => ({
                previewId: "resource-preview",
                sessionId,
                configRevision,
                policyRevision: window.fixturePolicyRevision,
                reserveBefore: reserve,
                reserveAfter: reserve,
                changes: args.request.changes.map((change) => ({
                  serviceId: change.serviceId,
                  scope: change.scope,
                  before: { request: budget },
                  after: { request: change.request, limits: change.limits },
                })),
              }),
              resource_plan: async () => {
                if (failureMode === "resources-error" && ++estimates === 1) {
                  await delay(250);
                  throw Error("Synthetic plan unavailable");
                }
                return {
                  labId,
                  sessionId,
                  configRevision,
                  runtimeRevision: 1,
                  policyRevision: window.fixturePolicyRevision,
                  sampledAt: 1,
                  status: "insufficient",
                  dimensions,
                  contributors: [],
                  unresolvedServiceIds: [],
                  optionalUnknowns: [],
                };
              },
              list_image_candidates: () => ({
                current: artifact,
                previous: other,
                candidates: [candidate],
              }),
              get_container_connectivity: () => connectivity,
              get_container_settings_summary: () => summary,
              get_container_settings: () => ({
                labId,
                serviceId,
                configRevision,
                settings,
                approvedImages: [artifact],
                dataChoices: [
                  { id: "old-current", format: "v1", current: true },
                  { id: "recover-prior", format: "v0", current: false },
                ],
              }),
              preview_image_version: () => {
                if (!approved)
                  throw {
                    code: "LOCAL_INPUT_APPROVAL_REQUIRED",
                    message: "Review the exact candidate",
                  };
                return {
                  previewId: "image-prev",
                  labId,
                  serviceId,
                  generationId: "g",
                  current: artifact,
                  candidate,
                  restoring: false,
                  pullRequired: false,
                  expiresAt: 999,
                  connectivity,
                  serviceSettings: summary,
                };
              },
              preview_container_settings: () => ({
                previewId: "settings-prev",
                sessionId,
                configRevision,
                changes: ["Publish container TCP 8080 on 127.0.0.1:18080"],
                restartRequired: false,
                affectedActivationIds: [],
                approvedImage: other,
              }),
              apply_definition: () => {
                approved = true;
                return {};
              },
              apply_image_version: () => ({}),
              preview_lab_cleanup: async () => {
                if (failureMode === "labs-error" && args.request.labId === "fixture") {
                  await delay(250);
                  throw Error("Synthetic cleanup preview unavailable");
                }
                return {
                  previewId: "cleanup-prev",
                  labId: args.request.labId,
                  manifestRevision: 1,
                  targets: [],
                  retainedResourceIds: ["retained-volume"],
                  includesDurableData: args.request.includeDurableData,
                };
              },
              "plugin:event|listen": () => 1,
              "plugin:event|unlisten": () => null,
            };
            if (!map[cmd]) throw Error("Unhandled fixture invoke: " + cmd);
            return map[cmd]();
          },
        };
      },
      { startApproved: mode === "versions-focus", failureMode: mode },
    );
    const button = (name) => page.getByRole("button", { name, exact: true });
    const visible = async (locator) => locator.waitFor({ state: "visible" });
    const named = (label) => page.getByText(label, { exact: true });
    await page.goto(url);
    await visible(named("Fixture API"));
    await page.getByRole("combobox", { name: "Run environment", exact: true }).selectOption("fixture");
    const fit = async (loc) => {
      assert.equal(await page.evaluate(() => document.documentElement.scrollWidth), width);
      assert(await loc.evaluate((e) => e.scrollWidth <= e.clientWidth + 1));
    };
    const scrollModal = async (dialog, control) => {
      await dialog.hover();
      await page.mouse.wheel(0, 413);
      await control.scrollIntoViewIfNeeded();
      assert(await dialog.evaluate((e) => e.scrollTop > 0 || e.scrollHeight <= e.clientHeight + 1));
      assert(await control.isVisible());
      await fit(dialog);
    };
    if (mode === "resources-layout") {
      await page.getByRole("button", { name: /Resources/ }).click();
      const target = page.getByLabel("Launch target");
      const estimate = button("Estimate launch");
      await target.scrollIntoViewIfNeeded();
      assert(await estimate.isDisabled());
      if (process.env.HANDY_UI_CAPTURE)
        await page.screenshot({ path: process.env.HANDY_UI_CAPTURE });
      for (const [control, action] of [
        [target, estimate],
        [page.getByLabel("Optional approved Docker engine"), button("Inspect storage")],
      ]) {
        await control.scrollIntoViewIfNeeded();
        const selectBox = await control.boundingBox(),
          buttonBox = await action.boundingBox();
        assert.deepEqual([selectBox.height, buttonBox.height], [36, 36]);
        assert.equal(selectBox.y, buttonBox.y);
        assert(selectBox.height >= 36, "the themed select has a legible click target");
        assert(buttonBox.height >= 36, "the adjacent action has a legible click target");
        assert(
          buttonBox.x - selectBox.x - selectBox.width >= 10,
          "leave separation between related controls",
        );
        const label = await control.evaluate((el) =>
          Number.parseFloat(getComputedStyle(el.parentElement).fontSize),
        );
        assert(label >= 13, "resource labels are sized for reading");
      }
      assert.equal(await page.evaluate(() => document.documentElement.scrollWidth), width);
      await page.setViewportSize({ width: 1440, height: 900 });
      const host = await page.getByRole("region", {name:"Host availability"}).boundingBox();
      const launch = await page.getByRole("region", {name:"Estimate a launch"}).boundingBox();
      const services = await page.getByRole("region", {name:"Service resource settings"}).boundingBox();
      const storage = await page.getByRole("region", {name:"Storage inventory"}).boundingBox();
      assert(storage.y + storage.height <= services.y, "Storage precedes long service lists");
      assert.equal(host.y, launch.y, "Compare host and launch side by side on wide screens");
      assert.equal(launch.x - host.x - host.width, 16);
      console.log("Both resource control rows have matched controls, readable labels and spacing");
      return;
    }
    if (mode === "resources-paper") {
      await page.getByRole("button", { name: /Resources/ }).click();
      const regions = [
        "Host availability",
        "Estimate a launch",
        "Service resource settings",
        "Storage inventory",
      ];
      for (const name of regions) {
        const region = page.getByRole("region", { name, exact: true });
        await region.scrollIntoViewIfNeeded();
        const style = await region.evaluate((e) => {
          const style = getComputedStyle(e),
            body = getComputedStyle(document.body);
          return {
            bg: style.backgroundColor,
            border: style.borderTopColor,
            radius: style.borderRadius,
            fg: body.color,
          };
        });
        assert.equal(style.bg, "rgb(246, 244, 236)", name + " should match the Stacks paper");
        assert.equal(style.border, style.fg, name + " should use the same dark ink as Stacks");
        assert.equal(style.radius, "0px", name + " should have square controls and frame");
      }
      await visible(page.getByRole("heading", { name: "Service resources" }));
      await visible(named("No service resources to configure in this lab."));
      await visible(page.getByText(/Available capacity unknown.*Usable capacity unknown/));
      await visible(page.getByText(/Processes: Unavailable/));
      await visible(page.getByText(/Sampled.*Stale/));
      await button("Edit reserve").click();
      const reserve = page.getByRole("dialog",{name:"System reserve"});
      assert.equal((await reserve.getByLabel("CPU reserve percent").boundingBox()).y,
        (await reserve.getByLabel("Memory reserve percent").boundingBox()).y);
      await reserve.getByLabel("CPU reserve percent").fill("101");
      await button("Stage reserve").click();
      await visible(reserve.getByRole("alert"));
      await page.keyboard.press("Escape");
      await button("Keep editing").click();
      assert.equal(await reserve.getByLabel("CPU reserve percent").inputValue(),"101");
      await button("Cancel").click();
      await button("Discard changes").click();
      assert.equal(await page.evaluate(() => document.documentElement.scrollWidth), width);
      if (process.env.HANDY_UI_CAPTURE) {
        await page.locator("main").evaluate((element) => {
          element.scrollTop = 0;
        });
        await page.screenshot({ path: process.env.HANDY_UI_CAPTURE });
      }
      console.log(
        "Resources paper, square ink borders, section headings and empty service state passed",
      );
      return;
    }
    if (mode === "resource-draft") {
      await page.getByRole("button", { name: /Resources/ }).click();
      const editor = page.getByRole("dialog", { name: "Service resources" });
      await visible(named("No verified usage sample for this generation."));
      assert.equal(await page.getByText(/stale-generation/).count(),0);
      const edit = button("Edit resources");
      await edit.click();
      assert.equal((await editor.getByLabel("Apply to").boundingBox()).y,
        (await editor.getByLabel("Preset").boundingBox()).y);
      await editor.getByLabel("Apply to").selectOption("service");
      await editor.getByLabel("CPU request in millicores").fill("750");
      await editor.getByLabel("Memory request in MiB").fill("768");
      await button("Close dialog").click();
      await button("Keep editing").click();
      assert.equal(await editor.getByLabel("Memory request in MiB").inputValue(),"768");
      await scrollModal(editor, editor.getByRole("button", { name: "Stage settings" }));
      await editor.getByRole("button", { name: "Stage settings" }).click();
      await edit.click();
      assert.equal(
        await editor.getByLabel("Apply to").inputValue(),
        "service",
        "reopen the most recently edited scope",
      );
      assert.equal(await editor.getByLabel("CPU request in millicores").inputValue(), "750");
      assert.equal(await editor.getByLabel("Memory request in MiB").inputValue(), "768");
      await editor.getByLabel("CPU request in millicores").fill("800");
      await editor.getByRole("button", { name: "Stage settings" }).click();
      const filter = page.getByRole("searchbox", {name:"Filter services"});
      await filter.fill("nonmatching");
      assert.equal(await edit.count(), 0);
      await visible(page.getByText("No services match this filter."));
      await visible(page.getByText(/1 staged change · 1 hidden by filter/));
      await button("Preview batch (1)").click();
      const request = calls.findLast((x) => x.cmd === "preview_resource_policy").args.request;
      assert.equal(request.changes.length, 1);
      assert.equal(request.changes[0].scope, "service");
      assert.equal(request.changes[0].request.cpuMillis, 800);
      assert.equal(request.changes[0].request.memoryBytes, 805306368);
      await fit(page.getByRole("dialog", { name: "Review resource policy" }));
      const comparison = page.getByRole("dialog", { name: "Review resource policy" }).getByText(/^Before:/);
      assert(await comparison.evaluate((el) => parseFloat(getComputedStyle(el).fontSize) >= 13), "Readable policy comparison");
      await button("Back to batch").click();
      await page.evaluate(()=>{window.fixturePolicyRevision=2});
      await button("Refresh").click();
      await button("Review against latest policy").click();
      await button("Preview batch (1)").click();
      const next = calls.findLast((x)=>x.cmd==="preview_resource_policy").args.request;
      assert.equal(next.expectedPolicyRevision,2);
      assert.deepEqual(next.changes,request.changes);
      assert.equal(calls.some(x=>x.cmd==="apply_resource_policy"),false);
      console.log("Resource edits kept staged scope, values and a single reviewed change");
      return;
    }
    if (mode === "versions-focus") {
      await button("More for Fixture API").click();
      await button("Versions").click();
      const dialog = page.getByRole("dialog", { name: "Service versions" });
      const preview = button("Preview switch");
      await scrollModal(dialog, preview);
      await preview.hover();
      assert(await preview.isEnabled());
      await preview.click();
      const heading = dialog.getByText("Preview version switch", { exact: true });
      await visible(heading);
      await visible(dialog.getByText(/Success confirms launch only/));
      assert(
        await heading.evaluate((e) => document.activeElement === e),
        "move keyboard focus to the replacement review",
      );
      assert.equal(calls.filter((x) => x.cmd === "apply_image_version").length, 0);
      await fit(dialog);
      console.log("Version review focuses new content without applying it");
      return;
    }
    if (mode === "lab-scope" || mode === "labs-error") {
      await button("Manage run environments").click();
      const dialog = page.getByRole("dialog", { name: "Run environments" });
      const durable = dialog.getByRole("switch", { name: /Include durable data/ });
      const preview = dialog.getByRole("button", { name: "Preview cleanup", exact: true });
      await fit(dialog);
      if (mode === "labs-error") {
        await preview.click();
        assert(await preview.isDisabled());
        const alert = dialog.getByRole("alert");
        await visible(alert);
        assert.match(await alert.textContent(), /Synthetic cleanup preview unavailable/);
        assert(await preview.isEnabled());
        assert.equal(calls.filter((x) => x.cmd === "apply_lab_cleanup").length, 0);
        console.log("Cleanup preview reports errors and re-enables actions without applying");
        return;
      }
      await durable.hover();
      await durable.click();
      assert.equal(await durable.getAttribute("aria-checked"), "true");
      await dialog.getByLabel("Selected run environment").selectOption("fixture-neighbor");
      assert.equal(
        await durable.getAttribute("aria-checked"),
        "false",
        "durable cleanup choice is specific to the selected lab",
      );
      await preview.click();
      await visible(dialog.getByText("retained-volume", { exact: true }));
      const request = calls.findLast((x) => x.cmd === "preview_lab_cleanup").args.request;
      assert.deepEqual(request, {
        labId: "fixture-neighbor",
        expectedSessionId: "fixture-session",
        includeDurableData: false,
      });
      assert(await dialog.getByRole("button", { name: "Confirm lab cleanup" }).isDisabled());
      assert.equal(calls.filter((x) => x.cmd === "apply_lab_cleanup").length, 0);
      await fit(dialog);
      console.log("Changing labs reset durable cleanup consent; empty review cannot apply");
      return;
    }
    if (mode === "resources-error") {
      await page.getByRole("button", { name: /Resources/ }).click();
      await page.getByLabel("Launch target").selectOption("command:api");
      await button("Estimate launch").click();
      assert(await button("Estimating…").isDisabled());
      await visible(page.getByRole("alert"));
      assert.match(await page.getByRole("alert").textContent(), /Synthetic plan unavailable/);
      await button("Estimate launch").click();
      await visible(page.getByText(/short by|insufficient|shortfall/i).first());
      assert.equal(await page.evaluate(() => document.documentElement.scrollWidth), width);
      console.log("Launch estimate error can be retried and the successful result is displayed");
      return;
    }
    await page.getByRole("button", { name: /Resources/ }).click();
    await page.getByLabel("Launch target").selectOption("command:api");
    await button("Estimate launch").click();
    await visible(page.getByText(/short by|insufficient|shortfall/i).first());
    assert.equal(calls.findLast((x) => x.cmd === "resource_plan").args.labId, "fixture");
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth), width);
    console.log(`Resources estimate and ${width}px layout passed`);
    await page.getByRole("button", { name: /Stacks/ }).click();
    const run = button("Run stack");
    await run.click();
    const shortageDialog = page.getByRole("dialog", {
      name: "Launch may exceed available resources",
    });
    await visible(shortageDialog);
    assert.equal(await shortageDialog.evaluate((e) => e.contains(document.activeElement)), true);
    await page.waitForFunction(
      () =>
        getComputedStyle(document.querySelector(".nav-active")).backgroundColor ===
        "rgb(199, 242, 91)",
    );
    assert.equal(
      await page.evaluate(
        () => getComputedStyle(document.querySelector(".nav-active")).backgroundColor,
      ),
      "rgb(199, 242, 91)",
    );
    await page.keyboard.press("Shift+Tab");
    assert.equal(
      await page.evaluate(() => document.activeElement.textContent.trim()),
      "Start anyway",
    );
    await page.keyboard.press("Tab");
    assert.equal(
      await page.evaluate(() => document.activeElement.getAttribute("aria-label")),
      "Close dialog",
    );
    await page.keyboard.press("Escape");
    await shortageDialog.waitFor({ state: "hidden" });
    assert.equal(await run.evaluate((e) => e === document.activeElement), true);
    assert.equal(calls.filter((x) => x.cmd === "start_target").length, 0);
    console.log(
      "Shortage warning required consent, preserved theme and passed keyboard focus checks",
    );
    await button("More for Fixture API").click();
    await button("Versions").click();
    await visible(page.getByText("Verified host listener · 127.0.0.1:18080"));
    await button("Preview switch").click();
    await button("Review required image access").click();
    await page.getByLabel("Data volume").selectOption("recover-prior");
    await page.keyboard.press("Escape");
    await button("Keep editing").click();
    assert.equal(await page.getByLabel("Data volume").inputValue(),"recover-prior");
    assert.equal(await page.getByLabel("Data compatibility format").inputValue(), "v0");
    await button("Preview settings").click();
    await visible(named("Publish container TCP 8080 on 127.0.0.1:18080"));
    const settingsCall = calls.findLast((x) => x.cmd === "preview_container_settings").args.request;
    assert.equal(settingsCall.labId, "fixture");
    assert.equal(settingsCall.approvedCandidateId, "fixture-version");
    assert.equal(settingsCall.settings.data.volumeId, "recover-prior");
    await button("Approve image access").click();
    await button("Preview switch").click();
    await visible(named("Approved lab inputs"));
    await button("Switch version").click();
    assert.equal(
      calls.findLast((x) => x.cmd === "apply_image_version").args.request.previewId,
      "image-prev",
    );
    console.log("Connected settings, volume recovery and exact artifact switch passed");
    await button("Manage run environments").click();
    await button("Preview cleanup").click();
    await visible(page.getByText("retained-volume"));
    assert.deepEqual(calls.findLast((x) => x.cmd === "preview_lab_cleanup").args.request, {
      labId: "fixture",
      expectedSessionId: "fixture-session",
      includeDurableData: false,
    });
    assert.equal(calls.filter((x) => x.cmd === "apply_lab_cleanup").length, 0);
    assert.deepEqual(errors, []);
    console.log("Isolated lab cleanup preview retained durable data; no browser JS errors");
  } finally {
    await browser.close();
  }
}

(async () => {
  const cases = process.env.HANDY_UI_CASE
    ? [process.env.HANDY_UI_CASE]
    : [
        "baseline",
        "lab-scope",
        "labs-error",
        "resource-draft",
        "resources-error",
        "versions-focus",
        "resources-layout",
        "resources-paper",
      ];
  for (const name of cases) await run(name);
})().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
