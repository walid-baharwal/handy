import type { TargetRef } from "../../types";

export interface Metric {
  value: number | null;
  source: string;
  reason?: string | null;
}

export interface HostSample {
  sampledAt: number;
  cpuEstimate: boolean;
  cpuTotal: Metric;
  cpuAvailable: Metric;
  memoryTotal: Metric;
  memoryAvailable: Metric;
  swapTotal: Metric;
  swapAvailable: Metric;
  diskTotal: Metric;
  diskAvailable: Metric;
  processCount: Metric;
  gpuStatus: Metric;
  gpus: { deviceId: string; name?: string; vramAvailable: Metric }[];
}

export interface Reserve {
  cpuPercent: number;
  memoryPercent: number;
  diskBytes: number;
}
export interface Budget {
  cpuMillis: number;
  memoryBytes: number;
  diskBytes?: number | null;
  gpu?: { deviceId: string; vramBytes: number } | null;
}
export interface Limits {
  cpuMillis?: number | null;
  memoryBytes?: number | null;
}
export interface ServicePolicy {
  serviceId: string;
  source: "balanced" | "service" | "lab";
  request: Budget;
  limits?: Limits | null;
  appliedLimits?: Limits | null;
  limitState: "unsupported" | "restartRequired" | "applied" | "requested" | "advisory";
}
export interface Policy {
  sessionId: string;
  labId: string;
  configRevision: number;
  policyRevision: number;
  reserve: Reserve;
  services: ServicePolicy[];
}
export interface PolicyChange {
  serviceId: string;
  scope: "service" | "lab";
  request?: Budget;
  limits?: Limits;
}
export interface PolicyPreviewRequest {
  labId: string;
  expectedConfigRevision: number;
  expectedPolicyRevision: number;
  changes: PolicyChange[];
  reserve?: Reserve;
}
export interface ScopedSetting {
  request: Budget;
  limits?: Limits | null;
}
export interface PolicyPreview {
  previewId: string;
  sessionId: string;
  configRevision: number;
  policyRevision: number;
  changes: {
    serviceId: string;
    scope: PolicyChange["scope"];
    before: ScopedSetting | null;
    after: ScopedSetting | null;
  }[];
  reserveBefore: Reserve;
  reserveAfter: Reserve;
}
export interface PolicyApplyRequest {
  previewId: string;
  expectedSessionId: string;
  expectedConfigRevision: number;
  expectedPolicyRevision: number;
  requestId: string;
}
export interface ManagedUsage {
  instanceId: string;
  labId: string;
  serviceId: string;
  generationId: string;
  coverage: string;
  sampledAt?: number | null;
  cpuMillicores?: number | null;
  memoryBytes?: number | null;
  peakCpuMillicores?: number | null;
  peakMemoryBytes?: number | null;
  unavailableReason?: string | null;
}

export interface Dimension {
  dimension: "cpu" | "memory" | "disk" | "vram" | "swap";
  total?: number | null;
  deviceId?: string | null;
  available?: number | null;
  reserve?: number | null;
  usable?: number | null;
  additional?: number | null;
  remaining?: number | null;
  shortfall?: number | null;
  reason?: string | null;
}
export interface ResourcePlan {
  sessionId: string;
  sampledAt: number;
  labId: string;
  target?: TargetRef;
  configRevision: number;
  runtimeRevision: number;
  policyRevision: number;
  status: "fits" | "insufficient" | "unknown";
  dimensions: Dimension[];
  contributors: {
    serviceId: string;
    instanceId: string;
    action: string;
    request?: Budget | null;
  }[];
  blocker?: { code: string; message: string } | null;
  unresolvedServiceIds: string[];
  optionalUnknowns?: string[];
}

export interface ResourceStatus {
  sessionId: string;
  labId: string;
  policyRevision: number;
  reserve: Reserve;
  host: HostSample;
  dimensions: Dimension[];
}
export interface StorageInventory {
  filesystemScope: string;
  engineScope?: string | null;
  availableBytes?: number | null;
  availableReason?: string | null;
  categories: {
    id: string;
    bytes?: number | null;
    measurement: string;
    retention: string;
    reason: string;
  }[];
}
