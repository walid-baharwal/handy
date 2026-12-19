type Role = "ui" | "api" | "worker" | "gateway" | "identity" | "store";
type Version = { kind: "worktree"; revision: string } | { kind: "image"; id: string };
export type Budget = Record<"cpuMillis" | "memoryBytes" | "swapBytes" | "pids", number>;

type DatasetMode =
  | { kind: "fresh"; schemaRevision: string }
  | {
      kind: "migrated";
      previousResourceId: string;
      previousSchemaRevision: string;
      migratedSchemaRevision: string;
      previousVersion: Version;
      rollbackReceiptId: string;
    };

interface Scenario {
  purpose: "baseline" | "migrated" | "rollback";
  labId: string;
  target: { kind: "command" | "project" | "group"; id: string };
  components: {
    serviceId: string;
    role: Role;
    version: Version;
    declaredContract: string;
    demand: Budget;
  }[];
  auxiliary: { name: string; role: "helper" | "build"; demand: Budget }[];
  observedHeadroom: Budget;
  datasets: { resourceId: string; storeServiceId: string; mode: DatasetMode }[];
  networks: string[];
  sample: {
    gatewayServiceId: string;
    endpointId: string;
    testIdentity: string;
    expectedEffect: string;
    expectedRefusal: number;
  };
}

export interface InventoryComponent {
  serviceId: string;
  role: Role;
  expected: Version;
  declaredContract: string;
  instanceId: string;
  actual?: Version | null;
  generationId?: string | null;
  status: string;
  health: string;
}

export interface IntegrationReview {
  scenario: Scenario;
  inventory: InventoryComponent[];
  ports: Record<string, { address: string; port: number; transport: string }[]>;
  totalDemand: Budget;
  capacity: "sufficient" | "insufficient" | "unknown";
  blockers: { reason: string; [detail: string]: string }[];
}

export interface IntegrationPreview {
  previewId: string;
  sessionId: string;
  configRevision: number;
  manifestRevision: number;
  review: IntegrationReview;
}

export interface Observation {
  state: "passed" | "failed" | "unavailable" | "skipped";
  status?: number | null;
  elapsedMs: number;
}

export interface IntegrationReceipt extends IntegrationPreview {
  requestId: string;
  actor: { kind: string; sessionId: string };
  startedAt: number;
  completedAt?: number | null;
  state: "running" | "passed" | "failed" | "interrupted";
  sample: Observation;
  refusal: Observation;
}
