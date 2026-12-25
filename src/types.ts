import type { LabRecord } from "./features/labs/types";
import type { ReadinessNodeResult } from "./features/readiness/types";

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

export interface ProcessInvocation {
  executable: string;
  args: string[];
}

export interface StructuredExecution {
  start: ProcessInvocation;
  status?: ProcessInvocation | null;
  cleanup?: ProcessInvocation | null;
}

export interface HandyCommand {
  id: string;
  projectId: string;
  name: string;
  command: string;
  cwd: string;
  stopCommand?: string;
  statusCommand?: string;
  execution?: StructuredExecution;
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
  statusUnknown?: boolean;
  commandId: string;
  status: ProcessStatus;
  managed: boolean;
  cleanupPending: boolean;
  health: "unknown" | "healthy" | "unhealthy";
  worktree?: { bindingId: string; revision: string; dirty: boolean };
  container?: {
    runtimeId?: string;
    imageId: string;
    platform: string;
    verified: boolean;
    networkAlias?: string | null;
    gatewayPort?: number | null;
  };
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
  reuseFacts?: Record<string, { action: string; ownershipCount: number }>;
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
  pendingTrustServiceIds?: string[];
  unresolvedServiceIds?: string[];
  desktopExecutions?: Record<string, StructuredExecution>;
  labs?: LabRecord[];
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
  action: "build" | "start" | "stop" | "restart" | "switch";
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
    networkAlias?: string | null;
  })[];
  error?: { code: string; message: string };
  createdAt: number;
  durableState?: Operation["state"];
  durableResultCount?: number;
  readiness?: ReadinessNodeResult[];
  buildArtifact?: {
    imageId: string;
    revision: string;
    recipeDigest: string;
    platform: string;
    archiveDigest: string;
    cacheAllowed: boolean;
  };
}

export interface ConnectionStatus {
  enabled: boolean;
  connectionFile: string;
  definitionEditsEnabled?: boolean;
  fullAgentControlEnabled?: boolean;
}

export interface DefinitionPreview {
  previewId: string;
  sessionId: string;
  configRevision: number;
  diff: { field: string; before?: unknown; after?: unknown }[];
  missingBindings: string[];
  affectedActiveInstances: string[];
  trustChanges: {
    serviceId: string;
    executionRevision: number;
    approved: boolean;
  }[];
  expiresAt: number;
}

export interface DefinitionApplyRequest {
  previewId: string;
  expectedSessionId: string;
  expectedConfigRevision: number;
  requestId: string;
}

export interface ExecutionBinding {
  id: string;
  name: string;
  slot: string;
  kind: string;
  root?: string | null;
  checkout: string | null;
  environmentKeys: string[];
}

export interface BindingDraft {
  name: string;
  slot: string;
  root: string;
  git: string;
  expectedHead?: string;
  environment: { key: string; credentialRef: string }[];
  serviceId?: string;
  recipeId?: string;
}

export interface BindingSwitchPreview {
  previewId: string;
  sessionId: string;
  instanceId: string;
  generationId: string;
  configRevision: number;
  current: ExecutionBinding | null;
  replacement: ExecutionBinding | null;
  blockers: string[];
}

export interface DefinitionTrustReview {
  serviceId: string;
  sessionId: string;
  configRevision: number;
  executionRevision: number;
  approved: boolean;
  execution:
    | ({ kind: "process" } & StructuredExecution)
    | {
        kind: "legacy";
        start: string;
        status?: string | null;
        cleanup?: string | null;
      };
  workingDirectory: string;
}

export interface LogCursor {
  sessionId: string;
  labId?: string;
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

export interface DesktopLogHistoryPage {
  entries: LogEntry[];
  olderCursor?: string;
  hasOlder: boolean;
  watermark: LogCursor;
  epoch: number;
  earliestSequence: number;
  reset: boolean;
  gap: boolean;
}

export interface CommandSuggestion {
  name: string;
  command: string;
  cwd: string;
  source: string;
  stopCommand?: string;
  statusCommand?: string;
}
