import type {
  Activation,
  CompactSnapshot,
  Config,
  LogEntry,
  ProcessStatus,
  RuntimeEntry,
  TargetRef,
} from "../types";

export const LOG_LIMIT_BYTES = 32 * 1024 * 1024;
export const DEFAULT_LAB_ID = "default";
const textEncoder = new TextEncoder();

export interface CommonViewProps {
  reuseFacts?: CompactSnapshot["reuseFacts"];
  operations?: CompactSnapshot["operations"];
  pendingAction?: (target: TargetRef) => string | undefined;
  labId: string;
  config: Config;
  activations: Activation[];
  runtime: ReadonlyMap<string, RuntimeEntry>;
  onRun: (target: TargetRef) => void;
  onEstimate: (target: TargetRef) => void;
  onStop: (target: TargetRef) => void;
}

export function instanceId(labId: string, commandId: string) {
  return `${textEncoder.encode(labId).length}:${labId}${commandId}`;
}

export function defaultRuntimeEntry(runtime: CommonViewProps["runtime"], commandId: string) {
  return scopedRuntimeEntry(runtime, DEFAULT_LAB_ID, commandId);
}

export function scopedRuntimeEntry(
  runtime: CommonViewProps["runtime"],
  labId: string,
  commandId: string,
) {
  return runtime.get(instanceId(labId, commandId));
}

export function appendBoundedLogs(
  current: LogEntry[],
  currentBytes: number,
  incoming: LogEntry[],
  limit = LOG_LIMIT_BYTES,
): [LogEntry[], number] {
  const logs = [...current, ...incoming];
  let bytes =
    currentBytes +
    incoming.reduce((total, entry) => total + textEncoder.encode(entry.text).length, 0);
  let remove = 0;
  while (bytes > limit && remove < logs.length) {
    bytes -= textEncoder.encode(logs[remove].text).length;
    remove += 1;
  }
  return [remove ? logs.slice(remove) : logs, bytes];
}

export function mergeLogs(...sources: LogEntry[][]): LogEntry[] {
  const entries = new Map<number, LogEntry>();
  for (const source of sources) {
    for (const entry of source) entries.set(entry.sequence, entry);
  }
  return [...entries.values()].sort((a, b) => a.sequence - b.sequence);
}

const liveStatuses: ProcessStatus[] = ["starting", "running", "stopping"];

export function isLive(status?: ProcessStatus) {
  return Boolean(status && liveStatuses.includes(status));
}

export function canStop(
  status?: ProcessStatus,
  stopCommand?: string,
  managed = false,
  cleanupPending = false,
) {
  const hasStopCommand = Boolean(stopCommand?.trim());
  return (
    cleanupPending ||
    (isLive(status) && (managed || hasStopCommand)) ||
    ((status === "completed" || status === "failed") && hasStopCommand && managed)
  );
}

export function aggregateStatus(statuses: Array<ProcessStatus | "unknown" | undefined>) {
  if (statuses.length === 0 || statuses.every((status) => !status || status === "stopped")) {
    return "Stopped";
  }
  if (statuses.includes("unknown")) return "Unknown";
  const live = statuses.filter((status) => status !== "unknown" && isLive(status)).length;
  if (live && statuses.includes("failed")) return "Partial";
  if (statuses.includes("starting") && statuses.includes("stopping")) return "Partial";
  if (statuses.includes("stopping")) return "Stopping";
  if (statuses.includes("starting")) return "Starting";
  if (live === statuses.length) return "Running";
  if (live > 0) return "Partial";
  if (statuses.some((status) => status === "failed")) return "Failed";
  if (statuses.every((status) => status === "completed")) return "Completed";
  return "Stopped";
}

export function resolveGroup(id: string, config: Config, visiting = new Set<string>()): string[] {
  if (visiting.has(id)) return [];
  visiting.add(id);
  const ids = new Set<string>();
  for (const target of config.groups[id]?.targets ?? []) {
    if (target.kind === "command") ids.add(target.id);
    if (target.kind === "project") {
      config.projects[target.id]?.commandIds.forEach((commandId) => ids.add(commandId));
    }
    if (target.kind === "group") {
      resolveGroup(target.id, config, visiting).forEach((commandId) => ids.add(commandId));
    }
  }
  visiting.delete(id);
  return [...ids];
}

export function describeTargets(targets: TargetRef[], config: Config) {
  if (!targets.length) return "No targets yet";
  return targets
    .map((target) =>
      target.kind === "project"
        ? config.projects[target.id]?.name
        : target.kind === "command"
          ? config.commands[target.id]?.name
          : config.groups[target.id]?.name,
    )
    .filter(Boolean)
    .join(" · ");
}

export function formatError(value: unknown): string {
  if (value instanceof Error) return value.message;
  if (value && typeof value === "object" && "message" in value) {
    const code = "code" in value ? `${String(value.code)}: ` : "";
    return code + String(value.message);
  }
  return String(value);
}

export function hasDesktopActivation(
  target: TargetRef,
  activations: Activation[],
  labId = DEFAULT_LAB_ID,
): boolean {
  return activations.some(
    (activation) =>
      (activation.labId ?? DEFAULT_LAB_ID) === labId &&
      activation.actor.kind === "ui" &&
      activation.target.kind === target.kind &&
      activation.target.id === target.id &&
      !["stopped", "interrupted"].includes(activation.state),
  );
}
