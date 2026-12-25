import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { bytesFromMiB, formatBytes, formatCpu, MIB, wholeNumber } from "../src/lib/resources.ts";
import {
  appendBoundedLogs,
  aggregateStatus,
  canStop,
  DEFAULT_LAB_ID,
  defaultRuntimeEntry,
  hasDesktopActivation,
  instanceId,
  mergeLogs,
} from "../src/lib/runtime.ts";
import type { Activation, LogEntry, RuntimeEntry } from "../src/types.ts";

test("frontend, Cargo, and Tauri agree on the package version", () => {
  const packageVersion = JSON.parse(
    readFileSync(new URL("../package.json", import.meta.url), "utf8"),
  ).version;
  const cargoManifest = readFileSync(new URL("../src-tauri/Cargo.toml", import.meta.url), "utf8");
  const cargoPackage = cargoManifest.split(/^\[package\]$/m)[1]?.split(/^\[/m)[0];
  const cargoVersion = cargoPackage?.match(/^version\s*=\s*"([^"]+)"\s*$/m)?.[1];
  const tauriVersion = JSON.parse(
    readFileSync(new URL("../src-tauri/tauri.conf.json", import.meta.url), "utf8"),
  ).version;

  assert.equal(typeof packageVersion, "string");
  assert.equal(cargoVersion, packageVersion, "Cargo version");
  assert.equal(tauriVersion, packageVersion, "Tauri version");
});

function log(sequence: number, text: string): LogEntry {
  return {
    sequence,
    timestamp: 0,
    commandId: "test",
    instanceId: instanceId(DEFAULT_LAB_ID, "test"),
    labId: DEFAULT_LAB_ID,
    stream: "stdout",
    text,
  };
}

test("bounded logs keep the newest complete UTF-8 entries", () => {
  let logs: LogEntry[] = [];
  let bytes = 0;

  [logs, bytes] = appendBoundedLogs(logs, bytes, [log(1, "1234"), log(2, "éé")], 8);
  [logs, bytes] = appendBoundedLogs(logs, bytes, [log(3, "last")], 8);

  assert.deepEqual(
    logs.map((entry) => entry.sequence),
    [2, 3],
  );
  assert.equal(bytes, 8);
});

test("snapshot and pending logs merge once in sequence order", () => {
  assert.deepEqual(
    mergeLogs([log(1, "first"), log(2, "duplicate")], [log(2, "second"), log(3, "last")]),
    [log(1, "first"), log(2, "second"), log(3, "last")],
  );
});

test("external services require a stop command", () => {
  assert.equal(canStop("running", undefined, false), false);
  assert.equal(canStop("running", "docker compose down", false), true);
  assert.equal(canStop("running", undefined, true), true);
});

test("command status uses its default lab instance even when another lab reports it", () => {
  const defaultEntry: RuntimeEntry = {
    commandId: "db",
    instanceId: "7:defaultdb",
    labId: DEFAULT_LAB_ID,
    status: "stopped",
    managed: false,
    cleanupPending: false,
    health: "unknown",
  };
  const otherEntry: RuntimeEntry = {
    ...defaultEntry,
    instanceId: "4:répdb",
    labId: "rép",
    status: "running",
    managed: true,
  };
  assert.equal(instanceId(otherEntry.labId, otherEntry.commandId), otherEntry.instanceId);
  const runtime = new Map([[otherEntry.instanceId, otherEntry]]);
  assert.equal(defaultRuntimeEntry(runtime, "db"), undefined);
  runtime.set(defaultEntry.instanceId, defaultEntry);
  assert.equal(defaultRuntimeEntry(runtime, "db"), defaultEntry);
});

test("recipe controls use acquisitions instead of borrowing another recipe's running state", () => {
  const target = { kind: "group", id: "recipe" } as const;
  const agent: Activation = {
    id: "agent-run",
    target,
    actor: { kind: "mcp", sessionId: "agent" },
    state: "active",
    serviceIds: ["db"],
  };
  assert.equal(hasDesktopActivation(target, [agent]), false);
  const desktop: Activation = {
    ...agent,
    id: "desktop-run",
    actor: { kind: "ui", sessionId: "desktop" },
  };
  assert.equal(hasDesktopActivation(target, [agent, desktop]), true);
  assert.equal(hasDesktopActivation(target, [agent, { ...desktop, state: "stopped" }]), false);
  assert.equal(hasDesktopActivation(target, [{ ...desktop, state: "interrupted" }]), false);
  assert.equal(hasDesktopActivation(target, [{ ...desktop, labId: "other" }]), false);
  assert.equal(hasDesktopActivation({ kind: "group", id: "other" }, [desktop]), false);
});

test("resource displays keep unavailable metrics distinct from measured zero", () => {
  assert.equal(formatBytes(null), "Unavailable");
  assert.equal(formatBytes(0), "0 B");
  assert.equal(formatCpu(null), "Unavailable");
  assert.equal(formatCpu(0), "0m");
});

test("resource request units reject fractional, blank and overflowing inputs", () => {
  assert.equal(wholeNumber("512", MIB), 512 * MIB);
  assert.equal(wholeNumber("0"), 0);
  assert.throws(() => wholeNumber(""));
  assert.throws(() => wholeNumber("1.5", MIB));
  assert.throws(() => wholeNumber("9007199254740991", MIB));
});

test("editable MiB values preserve exact byte amounts returned by policy", () => {
  assert.equal(bytesFromMiB(String((MIB + 1) / MIB)), MIB + 1);
  assert.equal(bytesFromMiB("0.5"), MIB / 2);
  assert.throws(() => bytesFromMiB("0.1"));
});

test("console starts at the latest watermark and merges requested older history with a live tail", async () => {
  const { createLogWindow } = await import("../src/lib/log-window.ts");
  const cursor = (sequence: number) => ({ sessionId: "fixture", sequence });
  const historyCalls: Array<string | undefined> = [];
  const tailCalls: number[] = [];
  let sendOlder: (page: import("../src/types.ts").DesktopLogHistoryPage) => void = () => {};
  const window = createLogWindow({
    labId: DEFAULT_LAB_ID,
    sessionId: "fixture",
    async history(before) {
      historyCalls.push(before);
      if (before)
        return new Promise((resolve) => {
          sendOlder = resolve;
        });
      return {
        entries: [log(5, "latest")],
        olderCursor: "before-5",
        hasOlder: true,
        watermark: cursor(5),
        epoch: 1,
        earliestSequence: 1,
        reset: false,
        gap: false,
      };
    },
    async tail(from) {
      tailCalls.push(from.sequence);
      return {
        entries: [log(6, "live")],
        cursor: cursor(6),
        earliestSequence: 1,
        hasMore: false,
        reset: false,
        gap: false,
      };
    },
    async clear() {
      return 7;
    },
    publish() {},
  });

  await window.refresh();
  assert.deepEqual(historyCalls, [undefined]);
  assert.deepEqual(tailCalls, []);
  const older = window.loadOlder();
  await window.refresh();
  sendOlder({
    entries: [log(4, "older")],
    hasOlder: false,
    watermark: cursor(5),
    epoch: 1,
    earliestSequence: 1,
    reset: false,
    gap: false,
  });
  await older;
  assert.deepEqual(tailCalls, [5]);
  assert.deepEqual(historyCalls, [undefined, "before-5"]);
  assert.deepEqual(
    window.view().entries.map((entry) => entry.sequence),
    [4, 5, 6],
  );
});

test("console discards pending history across clear and uses the new epoch", async () => {
  const { createLogWindow } = await import("../src/lib/log-window.ts");
  const cursor = (sequence: number) => ({ sessionId: "fixture", sequence });
  let cleared = false;
  let sendOlder: (page: import("../src/types.ts").DesktopLogHistoryPage) => void = () => {};
  const window = createLogWindow({
    labId: DEFAULT_LAB_ID,
    sessionId: "fixture",
    async history(before) {
      if (before)
        return new Promise((resolve) => {
          sendOlder = resolve;
        });
      return cleared
        ? {
            entries: [log(11, "after clear")],
            hasOlder: false,
            watermark: cursor(11),
            epoch: 11,
            earliestSequence: 11,
            reset: false,
            gap: false,
          }
        : {
            entries: [log(5, "before clear")],
            olderCursor: "old",
            hasOlder: true,
            watermark: cursor(5),
            epoch: 1,
            earliestSequence: 1,
            reset: false,
            gap: false,
          };
    },
    async tail() {
      throw Error("unexpected live request");
    },
    async clear() {
      cleared = true;
      return 11;
    },
    publish() {},
  });

  await window.refresh();
  const older = window.loadOlder();
  await window.clear();
  sendOlder({
    entries: [log(4, "cleared older")],
    hasOlder: false,
    watermark: cursor(5),
    epoch: 1,
    earliestSequence: 1,
    reset: false,
    gap: false,
  });
  await older;
  assert.deepEqual(
    window.view().entries.map((entry) => entry.sequence),
    [11],
  );
  assert.equal(window.view().hasOlder, false);
});

test("console can traverse more than 2000 retained rows and then follow a new tail", async () => {
  const { createLogWindow } = await import("../src/lib/log-window.ts");
  const count = 2_600;
  const cursor = (sequence: number) => ({ sessionId: "fixture", sequence });
  const window = createLogWindow({
    labId: DEFAULT_LAB_ID,
    sessionId: "fixture",
    async history(before) {
      const end = before ? Number(before) : count + 1;
      const start = Math.max(1, end - 200);
      return {
        entries: Array.from({ length: end - start }, (_, index) => log(start + index, "retained")),
        olderCursor: start > 1 ? String(start) : undefined,
        hasOlder: start > 1,
        watermark: cursor(count),
        epoch: 1,
        earliestSequence: 1,
        reset: false,
        gap: false,
      };
    },
    async tail() {
      return {
        entries: [log(count + 1, "live")],
        cursor: cursor(count + 1),
        earliestSequence: 1,
        hasMore: false,
        reset: false,
        gap: false,
      };
    },
    async clear() {
      return count + 2;
    },
    publish() {},
  });

  await window.refresh();
  for (let page = 0; page < 20 && window.view().hasOlder; page += 1) await window.loadOlder();
  assert.equal(window.view().entries[0]?.sequence, 1);
  assert.equal(window.view().entries.length, count);
  assert.equal(window.view().hasOlder, false);
  await window.refresh();
  assert.equal(window.view().entries.at(-1)?.sequence, count + 1);
});

test("console discards expired retention and leaves idle polls unchanged", async () => {
  const { createLogWindow } = await import("../src/lib/log-window.ts");
  const cursor = (sequence: number) => ({ sessionId: "fixture", sequence });
  let floor = 1;
  let publications = 0;
  const window = createLogWindow({
    labId: DEFAULT_LAB_ID,
    sessionId: "fixture",
    async history() {
      return {
        entries: [log(4, "old"), log(5, "retained")],
        olderCursor: "before-4",
        hasOlder: true,
        watermark: cursor(5),
        epoch: 1,
        earliestSequence: floor,
        reset: false,
        gap: false,
      };
    },
    async tail() {
      return {
        entries: [],
        cursor: cursor(5),
        earliestSequence: floor,
        hasMore: false,
        reset: false,
        gap: false,
      };
    },
    async clear() {
      return 6;
    },
    publish() {
      publications += 1;
    },
  });

  await window.refresh();
  const initial = window.view().entries;
  await window.refresh();
  assert.equal(window.view().entries, initial);
  assert.equal(publications, 1);
  floor = 5;
  await window.refresh();
  assert.equal(window.view().expired, true);
  assert.deepEqual(
    window.view().entries.map((entry) => entry.sequence),
    [5],
  );
  assert.equal(window.view().hasOlder, false);
});

test("console preserves native matches whose displayed row was truncated", async () => {
  const { createLogWindow } = await import("../src/lib/log-window.ts");
  const cursor = (sequence: number) => ({ sessionId: "fixture", sequence });
  const window = createLogWindow({
    labId: DEFAULT_LAB_ID,
    sessionId: "fixture",
    contains: "needle",
    async history() {
      return {
        entries: [log(5, "prefix [entry truncated for response]")],
        hasOlder: false,
        watermark: cursor(5),
        epoch: 1,
        earliestSequence: 1,
        reset: false,
        gap: false,
      };
    },
    async tail() {
      return {
        entries: [log(6, "irrelevant"), log(7, "NEEDLE")],
        cursor: cursor(7),
        earliestSequence: 1,
        hasMore: false,
        reset: false,
        gap: false,
      };
    },
    async clear() {
      return 8;
    },
    publish() {},
  });

  await window.refresh();
  await window.refresh();
  assert.deepEqual(
    window.view().entries.map((entry) => entry.sequence),
    [5, 7],
  );
});

test("transitions, partial failures and unknown status stay distinct from Running", () => {
  assert.equal(aggregateStatus(["starting", "starting"]), "Starting");
  assert.equal(aggregateStatus(["running", "starting"]), "Starting");
  assert.equal(aggregateStatus(["stopping", "stopping"]), "Stopping");
  assert.equal(aggregateStatus(["running", "failed"]), "Partial");
  assert.equal(aggregateStatus(["running", "running"]), "Running");
  assert.equal(aggregateStatus(["unknown"]), "Unknown");
});
