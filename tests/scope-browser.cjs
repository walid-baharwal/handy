// Exercise real navigation with deferred synthetic desktop replies. No live profile.
const { chromium } = require(process.env.HANDY_PLAYWRIGHT ?? "playwright");
const assert = require("node:assert/strict");
const fixture = require("./shell-browser.cjs");

function delayedReplies() {
  const invoke = window.__TAURI_INTERNALS__.invoke;
  window.starts = [];
  window.rev = 7;
  window.__TAURI_INTERNALS__.invoke = async (command, args) => {
    if (command === "get_snapshot") {
      const snapshot = await invoke(command, args);
      snapshot.configRevision = window.rev;
      snapshot.config.projects.stack.name = "Stack " + window.rev;
      return snapshot;
    }
    if (command === "read_log_history") {
      const page = await invoke(command, args);
      page.entries[0].text = "Output from " + args.labId;
      if (window.delayLogs && args.labId === "default") {
        await new Promise((resolve) => {
          window.releaseLogs = resolve;
        });
      }
      return page;
    }
    if (command === "resource_plan") {
      const plan = {
        labId: args.labId,
        sessionId: "fixture-shell",
        configRevision: window.rev,
        runtimeRevision: 1,
        status: "insufficient",
        dimensions: [],
        contributors: [],
      };
      if (window.delayPlan) {
        await new Promise((resolve) => {
          window.releasePlan = resolve;
        });
        plan.status = "fits";
      }
      return plan;
    }
    if (command === "start_target") {
      window.starts.push(args);
      return {};
    }
    if (command === "preview_desktop_project") {
      await new Promise((resolve) => {
        window.releasePreview = resolve;
      });
      return {
        previewId: "old",
        sessionId: "fixture-shell",
        configRevision: window.rev,
        diff: [],
        targets: [],
        missingBindings: [],
        affectedActiveInstances: [],
        trustChanges: [],
      };
    }
    return invoke(command, args);
  };
}

async function run() {
  const browser = await chromium.launch({ executablePath: process.env.HANDY_CHROME });
  const failures = [];
  try {
    for (const check of ["logs", "warning", "round-trip", "draft"]) {
      const page = await browser.newPage({ viewport: { width: 880, height: 600 } });
      try {
        page.setDefaultTimeout(5000);
        await page.addInitScript(fixture);
        await page.addInitScript(delayedReplies);
        await page.goto(process.env.HANDY_UI_URL ?? "http://127.0.0.1:4181/");
        const button = (name) => page.getByRole("button", { name, exact: true });
        const lab = page.getByRole("combobox", { name: "Run environment" });
        const paint = () =>
          page.evaluate(
            () =>
              new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))),
          );
        await page.locator("table").getByText("Stack 7", { exact: true }).waitFor();
        if (check === "logs") {
          await page.evaluate(() => {
            window.delayLogs = true;
          });
          await button("Logs").click();
          await page.waitForFunction(() => !!window.releaseLogs);
          await lab.selectOption("fixture");
          await page.getByText("Output from fixture").waitFor();
          await page.evaluate(() => window.releaseLogs());
          await paint();
          assert.equal(await page.getByText("Output from default").count(), 0);
          await page.getByText("Output from fixture").waitFor();
        } else if (check === "warning") {
          await button("Run stack").click();
          await button("Start anyway").waitFor();
          await page.evaluate(() => {
            window.rev = 8;
            window.dispatchEvent(new Event("focus"));
          });
          await page.locator("table").getByText("Stack 8", { exact: true }).waitFor();
          assert.equal(
            await button("Start anyway").isDisabled(),
            true,
            "Stale launch confirmation must be disabled",
          );
          await button("Cancel").click();
        } else if (check === "round-trip") {
          await page.evaluate(() => {
            window.delayPlan = true;
          });
          await button("Run stack").click();
          await page.waitForFunction(() => !!window.releasePlan);
          await lab.selectOption("fixture");
          await lab.selectOption("default");
          await page.evaluate(() => window.releasePlan());
          await paint();
          await button("Run stack").waitFor();
        } else {
          await button("Add a stack").click();
          await page.getByLabel("Stack folder").fill("/tmp/fixture");
          const name = page.getByLabel("Stack name");
          await name.fill("Original");
          await button("Preview stack").click();
          await page.waitForFunction(() => !!window.releasePreview);
          await name.fill("Edited while waiting");
          await page.evaluate(() => window.releasePreview());
          await paint();
          await page
            .getByRole("alert")
            .getByText(/draft changed/)
            .waitFor();
          assert.equal(
            await button("Apply changes").count(),
            0,
            "Stale preview must not replace newer edits",
          );
          assert.equal(await name.inputValue(), "Edited while waiting");
        }
        assert.deepEqual(
          await page.evaluate(() => window.starts),
          [],
          "A prior lab selection must not launch anything",
        );
        console.log(check, "passed");
      } catch (error) {
        failures.push(check + " " + error.message);
      } finally {
        await page.close();
      }
    }
    assert.deepEqual(failures, []);
  } finally {
    await browser.close();
  }
}
run().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
