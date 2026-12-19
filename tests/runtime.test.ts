import assert from "node:assert/strict";
import test from "node:test";
import { appendBoundedLogs, canStop, hasDesktopActivation, mergeLogs } from "../src/lib/runtime.ts";
import type { Activation, LogEntry } from "../src/types.ts";

function log(sequence: number, text: string): LogEntry {
  return { sequence, timestamp: 0, commandId: "test", stream: "stdout", text };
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
  assert.equal(hasDesktopActivation({ kind: "group", id: "other" }, [desktop]), false);
});
