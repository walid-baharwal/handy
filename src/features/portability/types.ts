export interface PortableTarget {
  kind: "recipe" | "project";
  id: string;
}

export interface PortableNotice {
  kind: string;
  id: string;
  message: string;
}

export interface MissingPortableBinding {
  id: string;
  name: string;
  kind: string;
}

export interface ExportPreview {
  sessionId: string;
  configRevision: number;
  bundle: unknown;
  omissions: PortableNotice[];
  missingBindings: MissingPortableBinding[];
}

export interface PortableMappedDefinition {
  bundleId: string;
  name: string;
  kind: "project" | "service" | "recipe" | "binding";
  localId: string;
}

export interface ImportPreview {
  previewId: string;
  sessionId: string;
  configRevision: number;
  additions: PortableMappedDefinition[];
  reused: PortableMappedDefinition[];
  conflicts?: PortableNotice[];
  missingBindings: MissingPortableBinding[];
  omissions?: PortableNotice[];
}

export interface ImportApplied {
  requestId: string;
  previewId: string;
  sessionId: string;
  configRevision: number;
  mapping: Record<string, string>;
}
