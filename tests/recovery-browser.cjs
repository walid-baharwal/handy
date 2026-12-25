// Isolated desktop IPC. All operations, including confirmation, stay inside this page.
const { chromium } = require(process.env.HANDY_PLAYWRIGHT ?? "playwright");
const assert = require("node:assert/strict");
const { mkdir } = require("node:fs/promises");
const { join } = require("node:path");
const fixture = require("./shell-browser.cjs");
const scale = require("./workspace-browser.cjs");
const screenshots = process.env.HANDY_BROWSER_SCREENSHOTS;

function installReview() {
  const original = window.__TAURI_INTERNALS__.invoke;
  const current = {
    kind: "local",
    identity: "sha256:" + "a".repeat(64),
    platform: "linux/amd64",
    provenance: "configuredLocal",
  };
  const previous = { ...current, identity: "sha256:" + "b".repeat(64) };
  const candidate = {
    sourceId: "local",
    candidateId: "api-pr-125",
    pullRequest: 125,
    commit: "c".repeat(40),
    artifact: { ...current, identity: "sha256:" + "c".repeat(64) },
    recordedAt: 0,
    availability: "selectable",
    evidence: "inspectedLocalImage",
  };
  const connectivity = {
    labId: "default",
    serviceId: "api",
    mode: "internalBridge",
    alias: "api",
    attached: true,
    peers: [{ serviceId: "worker", alias: "worker" }],
  };
  const lab = { labId: "default", namespace: "fixture-default", name: "Default lab", createdAt: 0 };
  const identity = {
    labId: "default",
    namespace: "fixture-default",
    kind: "container",
    name: "interrupted-api",
    backendId: "d".repeat(64),
  };
  const observations = [
    "exactRunning",
    "mountsUnverified",
    "changed",
    "unavailable",
    "missing",
    "exactStopped",
    "unknownIdentity",
    "checking",
    "processUnknown",
  ];
  window.mutations = [];
  window.__TAURI_INTERNALS__.invoke = async (action, args) => {
    switch (action) {
      case "get_snapshot": {
        const result = await original(action, args);
        delete result.runtime[0].worktree;
        result.runtime[0].container = {
          imageId: current.identity,
          platform: current.platform,
          verified: true,
        };
        return result;
      }
      case "confirm_process_stopped":
        window.mutations.push({ action, ...args });
        observations.pop();
        return;
      case "inspect_lab":
        return {
          lab,
          manifest: { labId: "default", revision: 2, resources: {} },
          recovery: observations.map((observation, i) => ({
            observation,
            serviceId: i ? "worker-" + i : "api",
            resourceId: "resource-" + i + "-" + "a".repeat(90),
            nextStep: i
              ? "Inspect this resource before making changes."
              : "Still running. Preview cleanup to review stopping and removing it.",
          })),
        };
      case "preview_lab_cleanup":
        return {
          previewId: "cleanup",
          labId: "default",
          manifestRevision: 2,
          targets: [{ resourceId: "orphan", identity, lifetime: "disposable" }],
          retainedResourceIds: ["database-volume"],
          includesDurableData: args.request.includeDurableData,
        };
      case "apply_lab_cleanup":
        window.mutations.push({ action, ...args.request });
        return {
          labId: "default",
          outcomes: [
            ["orphan", { state: "removed" }],
            ["database-volume", { state: "retained", reason: "Durable data" }],
          ],
        };
      case "get_container_connectivity":
        return connectivity;
      case "get_container_settings_summary":
        return {};
      case "list_image_candidates":
        return { current, previous, candidates: [candidate] };
      case "preview_image_version":
        return {
          previewId: args.request.restore ? "restore" : "switch",
          labId: "default",
          serviceId: "api",
          generationId: "fixture-generation",
          current,
          candidate: args.request.restore
            ? { ...candidate, candidateId: "prior-api", artifact: previous }
            : candidate,
          restoring: args.request.restore,
          pullRequired: false,
          connectivity,
          appliedLimits: { cpuMillicores: 500, memoryBytes: 268435456 },
          readinessDeadlineMs: 30000,
        };
      case "apply_image_version":
        window.mutations.push({ action, ...args.request, restoring: args.restoring });
        return {};
      default:
        return original(action, args);
    }
  };
}
async function check() {
  if (screenshots) await mkdir(screenshots, { recursive: true });
  const browser = await chromium.launch({
    headless: true,
    executablePath: process.env.HANDY_CHROME,
  });
  try {
    const page = await browser.newPage({
      viewport: { width: 880, height: 600 },
      reducedMotion: "reduce",
    });
    const errors = [];
    page.on("pageerror", (e) => errors.push(e.message));
    page.setDefaultTimeout(7000);
    await page.addInitScript(
      `(${fixture.toString()})();(${scale.toString()})(100);(${installReview.toString()})();`,
    );
    await page.goto(process.env.HANDY_UI_URL ?? "http://127.0.0.1:4181/");
    const button = (name) => page.getByRole("button", { name, exact: true });
    const enter = async (name) => {
      await button(name).press("Enter");
    };
    const dialog = page.getByRole("dialog");
    const shot = async (name) => {
      if (screenshots) await page.screenshot({ path: join(screenshots, name + ".png") });
    };
    const fits = async () =>
      assert.ok(
        await dialog.evaluate((el) => el.scrollWidth <= el.clientWidth),
        "dialog fits horizontally",
      );
    const focus = async (text) =>
      page.waitForFunction((value) => document.activeElement.textContent.trim() === value, text);
    await button("More for Payments 99").waitFor();
    assert.equal(await page.locator(".table-child-row").count(), 100);
    await page.locator(".table-child-row").last().getByRole("button", { name: "Logs" }).focus();
    await page.keyboard.press("Tab");
    await focus("Run");
    await page.keyboard.press("Tab");
    await focus("More");
    await page.keyboard.press("Enter");
    await page.getByRole("dialog", { name: "Payments 99" }).waitFor();
    await fits();
    await shot("long-command");
    await page.keyboard.press("Escape");
    await focus("More");
    assert.ok(await page.evaluate(() => document.querySelector("main").scrollTop > 3000));
    await enter("Manage run environments");
    await enter("Inspect resources");
    const recovery = page.getByRole("region", { name: "Recovery review" });
    await recovery.waitFor();
    for (const label of [
      "Running at startup",
      "Unverified mounts",
      "Identity mismatch",
      "Docker unavailable",
      "Missing at startup",
      "Stopped at startup",
      "Unknown container",
      "Checking Docker",
      "Check local process",
    ])
      await recovery.getByText(new RegExp(label)).waitFor();
    await fits();
    await recovery.evaluate((el) => el.scrollIntoView({ block: "start" }));
    await dialog.evaluate((el) => {
      el.scrollTop -= el.querySelector("header").offsetHeight + 10;
    });
    await shot("recovery");
    assert.ok(
      await recovery
        .locator(".operation-row")
        .first()
        .evaluate(
          (row) =>
            row.querySelector("span").getBoundingClientRect().top >=
            row.querySelector("strong").getBoundingClientRect().bottom,
        ),
      "Recovery instructions start on their own line",
    );
    await enter("Preview cleanup");
    await focus("Review lab cleanup");
    await dialog.getByText("database-volume", { exact: true }).waitFor();
    assert.equal(await dialog.getByText(/permanently removes/).count(), 0);
    await fits();
    await shot("cleanup");
    await enter("Back to labs");
    await page.getByRole("switch", { name: /Include durable data/ }).press("Space");
    await enter("Preview cleanup");
    await dialog.getByText(/permanently removes/).waitFor();
    await page.keyboard.press("Escape");
    assert.deepEqual(await page.evaluate(() => window.mutations), []);
    await enter("Manage run environments");
    await enter("Preview cleanup");
    await enter("Confirm lab cleanup");
    await dialog.getByText("Reviewed lab cleanup finished.").waitFor();
    assert.deepEqual(await page.evaluate(() => window.mutations), [
      {
        action: "apply_lab_cleanup",
        previewId: "cleanup",
        labId: "default",
        expectedSessionId: "fixture-shell",
        durableDataConfirmed: false,
      },
    ]);
    await page.keyboard.press("Escape");
    await enter("More for Fixture API");
    await enter("Versions");
    await enter("Preview switch");
    await focus("Preview version switch");
    for (const label of [
      /Default lab · Health · healthy/,
      /Only this service is replaced/,
      /30 s after launch/,
      /does not restore database contents/,
      /Preserved limits/,
      /Approved peers · worker/,
      /DNS alias api/,
    ])
      await dialog.getByText(label).first().waitFor();
    await fits();
    await shot("version-switch");
    assert.ok(
      await dialog
        .locator(".form-section-head small")
        .evaluate((el) => parseFloat(getComputedStyle(el).fontSize) >= 12),
      "Version review context must stay readable",
    );
    await page.keyboard.press("Tab");
    await focus("Back to versions");
    await page.keyboard.press("Tab");
    await focus("Switch version");
    await shot("version-scope");
    await page.keyboard.press("Enter");
    await dialog.waitFor({ state: "hidden" });
    await enter("More for Fixture API");
    await enter("Versions");
    await enter("Preview restore");
    await focus("Preview restore");
    await dialog.getByText(/prior-api/).waitFor();
    await fits();
    await enter("Restore previous image");
    await dialog.waitFor({ state: "hidden" });
    assert.deepEqual(
      await page.evaluate(() =>
        window.mutations.slice(1).map((m) => [m.action, m.previewId, m.restoring]),
      ),
      [
        ["apply_image_version", "switch", false],
        ["apply_image_version", "restore", true],
      ],
    );
    await enter("Manage run environments");
    await enter("Inspect resources");
    const clear = button("Clear process review");
    await clear.waitFor();
    assert.equal(await clear.isDisabled(), true);
    const verified = page.getByRole("switch", { name: /I verified worker-8 has stopped/ });
    await verified.press("Space");
    assert.equal(await clear.isEnabled(), true);
    await verified.press("Space");
    assert.equal(await clear.isDisabled(), true);
    await verified.press("Space");
    await enter("Clear process review");
    await dialog.getByText("Process review cleared. No command was run.").waitFor();
    assert.equal(await clear.count(), 0);
    assert.deepEqual(await page.evaluate(() => window.mutations.slice(3)), [
      {
        action: "confirm_process_stopped",
        resourceId: "resource-8-" + "a".repeat(90),
        expectedManifestRevision: 2,
        labId: "default",
        expectedSessionId: "fixture-shell",
      },
    ]);
    assert.deepEqual(errors, []);
    console.log("100 service rows, keyboard details, recovery, cleanup, switch and restore passed");
  } finally {
    await browser.close();
  }
}
check().catch((e) => {
  console.error(e);
  process.exitCode = 1;
});
