import type { ContainerSettingsSummary } from "../execution/localSettingsTypes";
import type { AppliedContainerLimits, ConnectivityView } from "../execution/types";

export interface ImageArtifact {
  kind: "published" | "local";
  identity: string;
  platform: string;
  provenance: "configuredRegistry" | "configuredLocal" | "exactLocalBuild";
}

export interface ImageCandidate {
  candidateId: string;
  sourceId: string;
  pullRequest?: number | null;
  commit?: string | null;
  tag?: string | null;
  recordedAt: number;
  availability: "selectable" | "archived" | "checkedOnly";
  evidence:
    | "publishedDigest"
    | "inspectedLocalImage"
    | "exactLocalBuild"
    | "archivedBlob"
    | "checkedCommit";
  artifact?: ImageArtifact | null;
}

export interface ImageScope {
  labId: string;
  serviceId: string;
}

export interface ImageFilter {
  sourceId?: string;
  pullRequest?: number;
  commit?: string;
}

export interface ImageCatalogRequest extends ImageScope, ImageFilter {
  cursor?: string;
  limit?: number;
}

export interface ImagePage {
  candidates: ImageCandidate[];
  nextCursor?: string | null;
  current?: ImageArtifact | null;
  previous?: ImageArtifact | null;
}

export interface ImagePreviewRequest extends ImageScope {
  candidateId?: string;
  restore?: boolean;
  pullRequested?: boolean;
  expectedSessionId: string;
}

export interface ImagePreview {
  previewId: string;
  labId: string;
  serviceId: string;
  generationId: string;
  current?: ImageArtifact | null;
  candidate: ImageCandidate;
  restoring: boolean;
  pullRequired: boolean;
  readinessDeadlineMs?: number;
  expiresAt: number;
  connectivity?: ConnectivityView | null;
  appliedLimits?: AppliedContainerLimits | null;
  serviceSettings?: ContainerSettingsSummary | null;
}

export interface ImageSwitchRequest {
  previewId: string;
  expectedSessionId: string;
  requestId: string;
}
