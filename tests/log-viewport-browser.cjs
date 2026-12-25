// Run with a local Vite server and Playwright, or point HANDY_PLAYWRIGHT at a local installation.
const { chromium } = require(process.env.HANDY_PLAYWRIGHT ?? "playwright");
const assert = require("node:assert/strict");
(async () => {
  const browser = await chromium.launch({
    executablePath: process.env.HANDY_CHROME,
    headless: true,
  });
  try {
    const page = await browser.newPage({ viewport: { width: 880, height: 600 } });
    await page.context().grantPermissions(["clipboard-read", "clipboard-write"]);
    page.setDefaultTimeout(4000);
    const errors = [];
    page.on("pageerror", (error) => errors.push(error.message));
    const fixture = `
import React from 'react';
import ReactDOM from 'react-dom/client';
const {useState}=React;
import {RunningView} from '/src/features/running/index.tsx';
import '/src/styles.css';
import '/src/features/workspace/workspace.css';
import "/src/features/shell.css";
import "/src/shared-controls.css";

const labId='fixture', instanceId='7:fixtureapi';
const logs=(start,count)=>Array.from({length:count},(_,index)=>{
 const sequence=start+index;
 const payload=sequence % 9===0 ? 'large_unbroken_row_'.repeat((sequence % 12)+30) : '';
 return {commandId:'api',labId,instanceId,generationId:'g',sequence,timestamp:1700000000000+sequence,stream:'stdout',text:'line-['+sequence+'] '+payload};
});
const config={schemaVersion:1,projects:{},commands:{api:{id:'api',projectId:'x',name:'Fixture API',cwd:'.',command:'synthetic'}},groups:{}};
function Fixture(){
 const [entries,setEntries]=useState(()=>logs(10001,5000));
 const [hasOlder,setHasOlder]=useState(true);
 const [loadingOlder,setLoadingOlder]=useState(false);
 const [selected,setSelected]=useState('api');
 const [nativeSearch,setNativeSearch]=useState(undefined);
 window.showNativeMatch=()=>setNativeSearch({
  query:'suffix beyond the snapshot',
  entries:[{...logs(16000,1)[0],text:'Native match returned as a truncated prefix…'}]
 });
 window.addLogs=(first,count)=>setEntries(current=>[...current,...logs(first,count)]);
 const view=React.createElement(RunningView,{
  labId,config,activations:[],runtime:new Map([[instanceId,{labId,instanceId,status:'running',health:'healthy',managed:true}]]),logs:nativeSearch?.entries??entries,selected,
  search:nativeSearch?.query,
  onSelect:setSelected,onClear:()=>setEntries([]),onRun(){},onEstimate(){},onStop(){},
  hasOlder,loadingOlder,onLoadOlder:()=>{
   if (loadingOlder || !hasOlder) return;
   window.olderCalls=(window.olderCalls||0)+1;
   setLoadingOlder(true);
   setTimeout(()=>{
    setEntries(current=>[...logs(9801,200),...current]);setHasOlder(false);setLoadingOlder(false);
   },150);
  }
 });
 return React.createElement('div',{className:'app-shell'},
  React.createElement('aside',{className:'sidebar'},'Handy'),
  React.createElement('main',{className:'console-workspace'},
   React.createElement('section',{className:'runtime-panel shell-activity'},
    React.createElement('div',{className:'mcp-controls'},
     React.createElement('strong',null,'Local automation disabled'),
     React.createElement('button',null,'Enable local automation')),
    React.createElement('details',{className:'shell-disclosure'},React.createElement('summary',null,'Automation settings'))),
   view));
}
ReactDOM.createRoot(document.getElementById('root')).render(React.createElement(Fixture));
`;
    // Bundle only this test harness. The app's HTML and CSS are served unchanged,
    // with no dependency on Vite's private optimized dependency cache.
    const { build } = await import("vite");
    const { output } = await build({
      logLevel: "error",
      plugins: [{
        name: "log-fixture",
        resolveId(id) { if (id === "log-fixture") return "\0log-fixture"; },
        load(id) { if (id === "\0log-fixture") return fixture; },
      }],
      build: { cssCodeSplit: false, write: false, rollupOptions: { input: "log-fixture" } },
    });
    const entry = output.find(item => item.type === "chunk" && item.isEntry);
    const style = output.find(item => item.fileName.endsWith(".css"));
    await page.route(
      url => url.pathname === "/src/main.tsx" || /^\/assets\/index-[^/]+\.js$/.test(url.pathname),
      route => route.fulfill({ contentType: "text/javascript", body:
        (new URL(route.request().url()).pathname === "/src/main.tsx"
          ? "const style=document.createElement('style');style.textContent="+JSON.stringify(style.source)+";document.head.append(style);"
          : "") + entry.code }),

    );
    await page.goto(process.env.HANDY_UI_URL ?? "http://127.0.0.1:4181/");
    const panel = page.locator(".console");
    await panel.waitFor();
    const results = [];
    async function check(name, fn) {
      try {
        await fn();
        results.push({ name, pass: true });
      } catch (e) {
        results.push({ name, pass: false, error: e.message });
      }
    }
    await check("health labels are concise",async()=>{
      const service = await page.locator(".process-list").getByRole("button", {name:/Fixture API/}).innerText();
      assert.match(service, /healthy/i);
      assert.doesNotMatch(service, /healthy health/i);
    });
    await check("wide Console keeps output controls on the search row", async () => {
      await page.setViewportSize({width:1440,height:900});
      await page.getByRole("button",{name:/All services/i}).click();
      const search = await page.getByRole("searchbox").boundingBox();
      const clear = await page.getByRole("button",{name:"Clear lab logs"}).boundingBox();
      assert.equal(clear.y + clear.height / 2, search.y + search.height / 2);
      assert(search.width >= 220, "leave a useful query width");
    });
    await page.setViewportSize({width:880,height:600});
    await page.reload();
    await panel.waitFor();
    await check("clearing filtered logs requires whole lab scope confirmation",async()=>{
      await page.getByRole("button",{name:"Clear lab logs"}).click();
      const prompt=page.getByRole("dialog",{name:"Clear all logs in fixture?"});
      await prompt.getByText(/every service/).waitFor();
      await prompt.getByRole("button",{name:"Cancel"}).click();
      assert.ok(await page.locator(".log-line").count()>0);
    });
    const bottom = () => panel.evaluate((e) => e.scrollHeight - e.scrollTop - e.clientHeight);
    const wheel = async (y) => {
      await panel.hover();
      await page.mouse.wheel(0, y);
    };
    const topRow = () =>
      panel.evaluate((el) => {
        const top = el.getBoundingClientRect().top;
        const row = [...el.querySelectorAll(".log-line")].find(
          (item) => item.getBoundingClientRect().bottom > top + 1,
        );
        return (
          row && {
            key: row.textContent.match(/line-\[(\d+)\]/)[1],
            offset: row.getBoundingClientRect().top - top,
          }
        );
      });
    async function fullyVisible(locator) {
      const bounds = await locator.evaluate((element) => {
        const box = element.getBoundingClientRect();
        const main = document.querySelector("main").getBoundingClientRect();
        const console = document.querySelector(".console").getBoundingClientRect();
        const top = element.closest(".log-line") ? Math.max(main.top, console.top) : main.top;
        const bottom = element.closest(".log-line")
          ? Math.min(main.bottom, console.bottom)
          : main.bottom;
        return {
          top: box.top,
          bottom: box.bottom,
          minimum: Math.max(0, top),
          maximum: Math.min(innerHeight, bottom),
        };
      });
      assert.ok(
        bounds.top >= bounds.minimum - 1 && bounds.bottom <= bounds.maximum + 1,
        JSON.stringify(bounds),
      );
    }
    for (const [width, height] of [
      [880, 600],
      [1180, 760],
    ]) {
      await page.setViewportSize({ width, height });
      await page.reload();
      const newest = page.locator('.log-line[data-sequence="15000"]');
      await newest.waitFor();
      await check(`initial tail and toolbar are fully visible at ${width}×${height}`, async () => {
        await fullyVisible(newest);
        await fullyVisible(page.getByRole("searchbox", { name: "Search session logs" }));
      });
      await check(`search, log actions and service actions fit at ${width}×${height}`, async () => {
        const search = await page.getByRole("searchbox").boundingBox();
        assert.equal(search.height, 36);
        const toolbar = page.locator(".console-toolbar");
        const bounds = await toolbar.boundingBox();
        for (const action of await toolbar.getByRole("button").all()) {
          const box = await action.boundingBox();
          assert.equal(box.height, 30);
          assert(box.x >= bounds.x && box.x + box.width <= bounds.x + bounds.width + 1);
          assert(box.y >= search.y + search.height + 8);
        }
        assert((await panel.boundingBox()).height >= 240, "leave room to read ten log rows");
      });
      await page.evaluate(() => window.addLogs(15001, 1));
      const update = page.locator('.log-line[data-sequence="15001"]');
      await update.waitFor();
      await check(`following keeps appended tail fully visible at ${width}×${height}`, async () => {
        await fullyVisible(update);
      });
    }
    await page.setViewportSize({ width: 880, height: 600 });
    await page.reload();
    await panel.getByText("line-[15000]", { exact: false }).first().waitFor();
    await check("5000 retained lines render only viewport plus overscan", async () => {
      assert.ok(
        (await page.locator(".log-line").count()) < 90,
        `DOM contains ${await page.locator(".log-line").count()} rows`,
      );
      assert.ok((await bottom()) <= 24);
      assert.equal(
        await panel.evaluate((e) => e.scrollWidth),
        await panel.evaluate((e) => e.clientWidth),
      );
    });
    await check("mouse scroll away pauses and preserves row under live append", async () => {
      await wheel(-375);
      await page.waitForFunction(
        () =>
          document.querySelector(".console").scrollHeight -
            document.querySelector(".console").scrollTop -
            document.querySelector(".console").clientHeight >
          100,
      );
      await page.getByRole("button", { name: /Jump to latest|Paused/ }).waitFor();
      const saved = await topRow();
      await page.evaluate(() => window.addLogs(15001, 9));
      await page.getByText("5009 lines", { exact: true }).waitFor();
      assert.deepEqual(await topRow(), saved);
      assert.equal(await panel.getByText("line-[15009]", { exact: false }).count(), 0);
    });
    await check("near-top scroll loads older output and preserves the visible row", async () => {
      await wheel(-300000);
      await page.waitForFunction(() => window.olderCalls === 1);
      const before = await topRow();
      assert.ok(Number(before.key) >= 10001);
      await page.getByText("5209 lines", { exact: true }).waitFor();
      const after = await topRow();
      assert.equal(after.key, before.key);
      assert.ok(Math.abs(after.offset - before.offset) <= 2, JSON.stringify({ after, before }));
      assert.ok((await panel.evaluate((e) => e.scrollTop)) > 300);
      assert.equal(await page.evaluate(() => window.olderCalls), 1);
    });
    await check("search finds unrendered retained output and copies it", async () => {
      const search = page.getByRole("searchbox", { name: "Search session logs" });
      await search.fill("line-[12457]");
      await panel.getByText("line-[12457]", { exact: false }).waitFor();
      assert.equal(await page.locator(".log-line").count(), 1);
      await page.getByRole("button", { name: /^Copy/ }).click();
      assert.match(await page.evaluate(() => navigator.clipboard.readText()), /line-\[12457\]/);
      await search.clear();
    });
    await check("jump to latest resumes follow through append and wrapped resize", async () => {
      await wheel(-450);
      await page.getByRole("button", { name: "Jump to latest" }).click();
      assert.ok((await bottom()) <= 24);
      await page.evaluate(() => window.addLogs(15010, 12));
      await panel.getByText("line-[15021]", { exact: false }).waitFor();
      assert.ok((await bottom()) <= 24);
      await page.setViewportSize({ width: 1280, height: 800 });
      await page.waitForFunction(
        () =>
          document.querySelector(".console").scrollHeight -
            document.querySelector(".console").scrollTop -
            document.querySelector(".console").clientHeight <=
          24,
      );
      assert.ok((await page.locator(".log-line").count()) < 90);
    });
    await check("paused resize preserves variable-height reading anchor", async () => {
      await wheel(-350);
      await page.getByRole("button", { name: "Jump to latest" }).waitFor();
      const before = await topRow();
      await page.setViewportSize({ width: 880, height: 600 });
      await page.waitForTimeout(250);
      const after = await topRow();
      assert.equal(after.key, before.key);
      assert.ok(Math.abs(after.offset - before.offset) <= 2, JSON.stringify({ after, before }));
    });
    await check("sustained output keeps the rendered window bounded", async () => {
      const session = await page.context().newCDPSession(page);
      await session.send("Performance.enable");
      const metrics = async () => Object.fromEntries(
        (await session.send("Performance.getMetrics")).metrics.map(({name, value}) => [name, value])
      );
      const sample = async (work) => {
        const before = await metrics();
        await work();
        const after = await metrics();
        return {
          rendererBusyPercent: Math.round(100 * (after.TaskDuration - before.TaskDuration) /
            (after.Timestamp - before.Timestamp)),
          jsHeapMiB: Math.round(after.JSHeapUsedSize / 1048576),
        };
      };
      const idle = await sample(() => page.waitForTimeout(1000));
      await page.getByRole("button", { name: "Jump to latest" }).click();
      const streaming = await sample(async () => {
        for (let batch = 0; batch < 20; batch++) {
          await page.evaluate(first => window.addLogs(first, 100), 15022 + 100 * batch);
          await page.waitForTimeout(50);
        }
        await panel.getByText("line-[17021]", { exact: false }).waitFor();
      });
      assert.ok((await page.locator(".log-line").count()) < 90);
      assert.ok((await bottom()) <= 24);
      console.log(JSON.stringify({ idle, streaming }));
    });
    await check(
      "controlled search renders native matches whose returned prefix omits the query",
      async () => {
        await page.evaluate(() => window.showNativeMatch());
        const search = page.getByRole("searchbox", { name: "Search session logs" });
        assert.equal(await search.inputValue(), "suffix beyond the snapshot");
        const row = page.locator('.log-line[data-sequence="16000"]');
        await row.waitFor();
        assert.match(await row.textContent(), /Native match returned as a truncated prefix/);
        assert.equal(await page.getByText("1 line", { exact: true }).count(), 1);
        await page.getByRole("button", { name: /^Copy/ }).click();
        assert.match(
          await page.evaluate(() => navigator.clipboard.readText()),
          /Native match returned as a truncated prefix/,
        );
      },
    );
    console.log(JSON.stringify({ results, errors }, null, 2));
    if (results.some((x) => !x.pass) || errors.length) process.exitCode = 1;
  } finally {
    await browser.close();
  }
})().catch((e) => {
  console.error(e);
  process.exitCode = 1;
});
