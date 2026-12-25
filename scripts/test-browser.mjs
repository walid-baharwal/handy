// All fixtures share the existing production frontend and one loopback-only server.
import { spawn } from "node:child_process";
import { once } from "node:events";
import { mkdir, readdir, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { preview } from "vite";

const fixtures = (await readdir("tests")).filter((name) => name.endsWith("-browser.cjs"));
if (!fixtures.length) throw new Error("No browser fixtures discovered");
const address = { host: "127.0.0.1", port: 0, strictPort: true };
const server = await preview({ preview: address });
try {
  const url = server.resolvedUrls.local[0];
  const response = await fetch(url);
  if (!response.ok) throw new Error("Handy test server unavailable");
  await response.text();
  for (const name of fixtures) {
    console.log("Testing", name);
    const child = spawn(process.execPath, [join("tests", name)], {
      stdio: "inherit",
      env: { ...process.env, HANDY_UI_URL: url },
      timeout: 120000,
    });
    const [code, signal] = await once(child, "exit");
    if (code === 0) continue;
    process.exitCode = 1;
    // Never upload browser content, paths, field values, logs or stack traces.
    const evidence = process.env.HANDY_BROWSER_EVIDENCE;
    if (evidence) {
      await mkdir(evidence, { recursive: true });
      await writeFile(join(evidence, name + ".json"), JSON.stringify({ name, code, signal }));
    }
  }
} finally {
  await server.close();
}
