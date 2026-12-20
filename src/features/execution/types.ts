import type { ImagePage, ImageScope } from "../images/types";

export type ConfiguredArtifact =
  | { kind: "published"; repository: string; digest: string; platform: string }
  | {
      kind: "local";
      imageId: string;
      platform: string;
      exactBuild?: { revision: string; recipeDigest: string };
    };

export interface ContainerBinding {
  dockerExecutable: string;
  dockerConfig: string;
  dockerContext: string;
  artifact: ConfiguredArtifact;
  candidates: unknown[];
  listLocalImages: boolean;
  compose?: { worktreeBindingId: string; composePath: string; serviceId: string } | null;
  connectivity?: { labId: string; alias: string; peers?: PeerSetting[] } | null;
}

export interface PeerSetting {
  variable: string;
  alias: string;
}

export interface ConnectivityView {
  labId: string;
  serviceId: string;
  mode: "detached" | "internalBridge";
  alias?: string | null;
  peers: { serviceId: string; alias: string }[];
  peerSettings?: PeerSetting[];
  attached: boolean;
}

export interface AppliedContainerLimits {
  cpuMillicores?: number | null;
  memoryBytes?: number | null;
}

export interface RegistrySource {
  id: string;
  repository: string;
  platform: string;
  curlExecutable: string;
  tokenOrigin?: string;
  blobRedirectOrigin?: string;
  tagPrefix?: string;
  pullRequestAnnotation?: string;
}

export interface ImageDiscoverRequest extends ImageScope {
  sourceId: string;
  commit?: string;
  pullRequest?: number;
  tag?: string;
  afterTag?: string;
}

export interface ImageDiscoveryPage {
  page: ImagePage;
  nextTag?: string;
}

export interface BuildRecipe {
  commit: string;
  context: string;
  dockerfile: string;
  platform: string;
  arguments: Record<string, string>;
  network: "none";
  memoryBytes: number;
  cpuCount: number;
  useCache: boolean;
  credentialRefs: string[];
}

export interface BuildRequest extends ImageScope {
  bindingId: string;
  expectedSessionId: string;
  recipe: BuildRecipe;
}

export interface BuildPreview {
  previewId: string;
  recipe: BuildRecipe;
  recipeDigest: string;
  archiveDigest: string;
  archiveBytes: number;
  localBaseImages: string[];
}

export interface BuildApplyRequest {
  previewId: string;
  recipeDigest: string;
  expectedSessionId: string;
  requestId: string;
}

export interface EndpointApproval {
  id?: string;
  name: string;
  scheme: "http" | "https";
  host: string;
  port: number;
  path: string;
}

export interface EndpointView extends EndpointApproval {
  id: string;
}

export interface EndpointObservation {
  endpointId: string;
  statusCode: number;
  elapsedMs: number;
  observedAt: number;
}
