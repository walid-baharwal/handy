export interface LabRecord {
  labId: string;
  name: string;
  namespace: string;
  createdAt: number;
}

export interface ExactResource {
  backendId: string;
  namespace: string;
  labId: string;
  name: string;
  kind: string;
}

export interface LabResource {
  id: string;
  kind: string;
  lifetime: "disposable" | "durable";
  intendedName: string;
  createdBy: string;
  state: {
    state: "creationPending" | "owned" | "retained" | "removed";
    identity?: ExactResource | null;
    reason?: string;
  };
}

export interface RecoveryReview {
  resourceId: string;
  serviceId: string | null;
  observation:
    | "checking"
    | "exactRunning"
    | "exactStopped"
    | "missing"
    | "changed"
    | "mountsUnverified"
    | "processUnknown"
    | "unknownIdentity"
    | "unavailable";
  nextStep: string;
}

export interface LabDetail {
  recovery?: RecoveryReview[];
  lab: LabRecord;
  manifest: { labId: string; revision: number; resources: Record<string, LabResource> };
}

export interface LabCleanupPreview {
  previewId: string;
  labId: string;
  manifestRevision: number;
  targets: { resourceId: string; identity: ExactResource; lifetime: LabResource["lifetime"] }[];
  retainedResourceIds: string[];
  includesDurableData: boolean;
}

export interface LabCleanupResult {
  labId: string;
  outcomes: [string, { state: "removed" | "retained"; reason?: string }][];
}

export type VersionReference =
  | { kind: "worktree"; bindingId: string; revision: string; dirty: boolean }
  | { kind: "publishedImage"; repository: string; digest: string; platform: string }
  | { kind: "localImage"; imageId: string; platform: string; recipeDigest?: string | null }
  | { kind: "remoteEndpoint"; endpointId: string };

export interface LabRestorePreview {
  previewId: string;
  labId: string;
  configRevision: number;
  manifestRevision: number;
  changes: { serviceId: string; current: VersionReference | null; selected: VersionReference }[];
  blockers: { kind: string; reference: string | VersionReference }[];
  preservedResourceSlots: string[];
}
