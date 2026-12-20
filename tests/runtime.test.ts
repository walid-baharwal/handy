import assert from "node:assert/strict";
import test from "node:test";
import { bytesFromMiB, formatBytes, formatCpu, MIB, wholeNumber } from "../src/lib/resources.ts";
import {
  appendBoundedLogs,
  canStop,
  DEFAULT_LAB_ID,
  defaultRuntimeEntry,
  hasDesktopActivation,
  instanceId,
  mergeLogs,
} from "../src/lib/runtime.ts";
import type { Activation, LogEntry, RuntimeEntry } from "../src/types.ts";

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
