// Shared surfaces in the real app, with all IPC supplied by the shell fixture.
const assert = require("node:assert/strict");
const { join } = require("node:path");
const { mkdir } = require("node:fs/promises");
const { chromium } = require(process.env.HANDY_PLAYWRIGHT ?? "playwright");
const fixture = require("./shell-browser.cjs");
async function check() {
  const browser = await chromium.launch({
    executablePath: process.env.HANDY_CHROME,
    headless: true,
  });
  try {
    const page = await browser.newPage({
      viewport: { width: 880, height: 600 },
      colorScheme: "dark",
      reducedMotion: "reduce",
    });
    page.setDefaultTimeout(6000);
    await page.addInitScript(fixture);
    await page.goto(process.env.HANDY_UI_URL ?? "http://127.0.0.1:4181/");
    const shoot = async (name) => {
      if (process.env.HANDY_BROWSER_SCREENSHOTS) {
        await mkdir(process.env.HANDY_BROWSER_SCREENSHOTS, { recursive: true });
        await page.screenshot({ path: join(process.env.HANDY_BROWSER_SCREENSHOTS, name + ".png") });
      }
    };
    const button = (name) => page.getByRole("button", { name, exact: true });
    const dialog = page.getByRole("dialog");
    const fits = async () =>
      assert.ok(await dialog.evaluate((el) => el.scrollWidth <= el.clientWidth));
    const select = page.getByRole("combobox", { name: "Run environment", exact: true });
    await select.waitFor();
    const checkSelect = async (el) => {
      const state = await el.evaluate((node) => ({
        appearance: getComputedStyle(node).appearance,
        decoration: getComputedStyle(node).backgroundImage,
        padding:
          parseFloat(getComputedStyle(node).paddingInlineEnd) +
          parseFloat(getComputedStyle(node).borderInlineEndWidth),
        picker: CSS.supports("appearance:base-select")
          ? getComputedStyle(node, "::picker(select)").backgroundColor
          : null,
      }));
      assert.ok(
        ["none", "base-select"].includes(state.appearance),
        "Use a themed, keyboard-native select",
      );
      assert.match(state.decoration, /linear-gradient/);
      assert.ok(state.padding >= 30);
      if (state.picker) assert.equal(state.picker, "rgb(246, 244, 236)");
    };
    await checkSelect(select);
    await button("Manage run environments").click();
    const lab = dialog.locator("select").first();
    await checkSelect(lab);
    assert.equal((await lab.boundingBox()).height, 36);
    assert.equal((await button("Close dialog").boundingBox()).height, 30);
    await lab.focus();
    await page.keyboard.press("Alt+ArrowDown");
    if (await page.evaluate(() => CSS.supports("appearance:base-select"))) {
      await page.waitForFunction(() => document.querySelector(".modal select:open"));
      await shoot("picker");
      await page.keyboard.press("Escape");
      await dialog.waitFor();
      assert.ok(await lab.evaluate((el) => el === document.activeElement));
    } else await page.keyboard.press("Escape");
    const toggle = dialog.getByRole("switch", { name: /Include durable data/ });
    await toggle.focus();
    await page.keyboard.press("Space");
    assert.equal(await toggle.getAttribute("aria-checked"), "true");
    assert.equal(
      await toggle.evaluate((el) => getComputedStyle(el).backgroundColor),
      "rgb(199, 242, 91)",
    );
    await fits();
    await shoot("dialog");
    await toggle.press("Space");
    await button("Close dialog").press("Enter");
    await page
      .locator("nav")
      .getByRole("button", { name: /Recipes/ })
      .click();
    await page.getByRole("button", { name: /New recipe/ }).click();
    const box = dialog.getByRole("checkbox").first();
    await box.focus();
    await page.keyboard.press("Space");
    assert.ok(await box.isChecked());
    assert.equal(await box.evaluate((el) => getComputedStyle(el).appearance), "none");
    assert.ok((await box.boundingBox()).width >= 18);
    await fits();
    await shoot("checkbox");
    await page.emulateMedia({ forcedColors: "active" });
    assert.equal(await box.evaluate((el) => getComputedStyle(el).appearance), "auto");
    assert.ok(await box.isChecked());
    console.log("Shared controls passed keyboard, dark preference and forced colors");
  } finally {
    await browser.close();
  }
}
check().catch((e) => {
  console.error(e);
  process.exitCode = 1;
});
