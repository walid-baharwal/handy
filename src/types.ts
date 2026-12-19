export type TargetKind = "project" | "command" | "group";

export interface TargetRef {
  kind: TargetKind;
  id: string;
}

export interface Project {
  id: string;
  name: string;
  baseDir: string;
  commandIds: string[];
}

export interface HandyCommand {
  id: string;
  projectId: string;
  name: string;
  command: string;
  cwd: string;
  stopCommand?: string;
  statusCommand?: string;
}

export interface Group {
  id: string;
  name: string;
  targets: TargetRef[];
}

export interface Config {
  schemaVersion: 1;
  projects: Record<string, Project>;
  commands: Record<string, HandyCommand>;
  groups: Record<string, Group>;
}

export type ProcessStatus =
  | "stopped"
  | "starting"
  | "running"
  | "stopping"
  | "completed"
  | "failed";

interface InstanceIdentity {
  instanceId: string;
  labId: string;
  generationId?: string;
}

export interface RuntimeEntry extends InstanceIdentity {
  commandId: string;
  status: ProcessStatus;
  managed: boolean;
  cleanupPending: boolean;
  health: "unknown" | "healthy" | "unhealthy";
  exitCode?: number;
  startedAt?: number;
}

export interface LogEntry extends InstanceIdentity {
  sequence: number;
  timestamp: number;
  commandId: string;
  stream: "stdout" | "stderr" | "system";
  text: string;
}

export interface CompactSnapshot {
  sessionId: string;
  revision: number;
  configRevision: number;
  config: Config;
  runtime: RuntimeEntry[];
  activations: Activation[];
  /** Pending operations and up to twelve terminal receipts. */
  operations: Operation[];
  mcp: ConnectionStatus;
  startupWarning?: string;
}

export interface Actor {
  kind: "ui" | "mcp";
  sessionId: string;
}

export interface Activation {
  id: string;
  target: TargetRef;
  actor: Actor;
  state: "starting" | "active" | "partial" | "stopped" | "interrupted";
  serviceIds: string[];
  labId?: string;
  instanceIds?: string[];
  retryCleanup?: boolean;
}

export interface Operation {
  id: string;
  requestId: string;
  runtimeSessionId: string;
  action: "start" | "stop";
  target?: TargetRef;
  activationId?: string;
  actor: Actor;
  state: "queued" | "running" | "succeeded" | "partial" | "failed" | "interrupted";
  serviceIds: string[];
  labId?: string;
  results: (Partial<InstanceIdentity> & {
    commandId: string;
    outcome: string;
    status: ProcessStatus;
    message?: string;
  })[];
  error?: { code: string; message: string };
  createdAt: number;
  durableState?: Operation["state"];
  durableResultCount?: number;
}

export interface ConnectionStatus {
  enabled: boolean;
  connectionFile: string;
}

export interface LogCursor {
  sessionId: string;
  sequence: number;
}

export interface LogPage {
  entries: LogEntry[];
  cursor: LogCursor;
  earliestSequence: number;
  hasMore: boolean;
  gap: boolean;
  reset: boolean;
}

export interface CommandSuggestion {
  name: string;
  command: string;
  cwd: string;
  source: string;
  stopCommand?: string;
  statusCommand?: string;
}
