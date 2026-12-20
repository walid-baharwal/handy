import type { ImageArtifact } from "../images/types";

export interface ContainerSettings {
  gateway?: { containerPort: number; hostPort: number } | null;
  data?: { target: string; format: string; fresh?: boolean; volumeId?: string | null } | null;
  files?: { source: string; target: string }[];
  environment?: { name: string; value: string }[];
  secrets?: {
    name: string;
    reference: string;
    target?: string | null;
    allowEnvironment?: boolean;
  }[];
  localEndpoint?: { url: string; region: string } | null;
}

export interface ContainerSettingsView {
  labId: string;
  serviceId: string;
  configRevision: number;
  settings?: ContainerSettings | null;
  revision?: number | null;
  approvedImages: ImageArtifact[];
  dataChoices?: { id: string; format: string; current: boolean }[];
}

export interface ContainerSettingsPreview {
  previewId: string;
  sessionId: string;
  configRevision: number;
  changes: string[];
  restartRequired: boolean;
  affectedActivationIds: string[];
  approvedImage?: ImageArtifact | null;
}

export interface ContainerSettingsSummary {
  revision?: number | null;
  gatewayContainerPort?: number | null;
  loopbackPort?: number | null;
  data: boolean;
  configFiles: number;
  secretInputs: number;
  environment: number;
  localEndpoint: boolean;
}

export type LocalImageApproval = { candidateId: string } | { restore: true };
