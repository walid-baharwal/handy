import { invoke } from "@tauri-apps/api/core";
import type { TargetRef } from "../../types";
import type {
  ManagedUsage,
  Policy,
  PolicyApplyRequest,
  PolicyPreview,
  PolicyPreviewRequest,
  ResourcePlan,
  ResourceStatus,
  StorageInventory,
} from "./types";

export const resources = {
  status: (labId: string) => invoke<ResourceStatus>("resource_status", { labId }),
  usage: (labId: string) =>
    invoke<{ labId: string; sessionId: string; entries: ManagedUsage[] }>("resource_usage", {
      labId,
    }),
  plan: (labId: string, target: TargetRef) =>
    invoke<ResourcePlan>("resource_plan", { labId, target }),
  policy: (labId: string) => invoke<Policy>("resource_policy", { labId }),
  preview: (request: PolicyPreviewRequest) =>
    invoke<PolicyPreview>("preview_resource_policy", { request }),
  apply: (request: PolicyApplyRequest) => invoke("apply_resource_policy", { request }),
  storage: (labId: string, engineServiceId?: string) =>
    invoke<StorageInventory>("resource_storage", { labId, engineServiceId }),
};
