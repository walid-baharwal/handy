export type DependencyCondition = "started" | "ready" | "completed";

export interface Dependency {
  serviceId: string;
  condition: DependencyCondition;
}

export type ReadinessProbe =
  | { kind: "tcp"; host: string; port: number }
  | { kind: "http" | "remote"; endpointId: string }
  | { kind: "command" };

export interface PortClaim {
  address: string;
  port: number;
  transport: "tcp" | "udp";
}

export interface ReadinessPolicy {
  dependencies: Dependency[];
  oneShot: boolean;
  probe: ReadinessProbe | null;
  ports: PortClaim[];
  timing: { deadlineMs: number; attemptMs: number; intervalMs: number };
}

export interface GraphNode {
  serviceId: string;
  instanceId: string;
  kind: "process" | "container" | "remote";
  policy: ReadinessPolicy;
}

export interface PlannedAcquisition {
  serviceId: string;
  instanceId: string;
  action:
    | "launch"
    | "checkStatus"
    | "checkExisting"
    | "waitForAdmission"
    | "observeRemote"
    | "cleanupRequired";
  current?: NonNullable<ReadinessNodeResult["evidence"]>;
}

export interface GraphPlan {
  nodes: Record<string, GraphNode>;
  edges: { serviceId: string; prerequisite: string; condition: DependencyCondition }[];
  startOrder: string[];
  releaseOrder: string[];
  acquisitions?: PlannedAcquisition[];
}

export interface ReadinessNodeResult {
  serviceId: string;
  instanceId: string;
  phase:
    | "waiting"
    | "starting"
    | "started"
    | "ready"
    | "completed"
    | "failed"
    | "blocked"
    | "cancelled";
  elapsedMs: number;
  evidence?: {
    generationId: string;
    worktreeRevision?: string | null;
    imageId?: string | null;
  } | null;
  cause?: { code: string; prerequisite?: string } | null;
}
