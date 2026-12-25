import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { DEFAULT_LAB_ID } from "./lib/runtime";
import type {
  CommandSuggestion,
  BindingDraft,
  BindingSwitchPreview,
  CompactSnapshot,
  Config,
  DefinitionApplyRequest,
  DefinitionPreview,
  DefinitionTrustReview,
  ExecutionBinding,
  Group,
  HandyCommand,
  DesktopLogHistoryPage,
  LogCursor,
  LogPage,
  Operation,
  ConnectionStatus,
  Project,
  TargetRef,
} from "./types";

export const api = {
  compactSnapshot: (labId: string) => invoke<CompactSnapshot>("get_snapshot", { labId }),
  detect: (baseDir: string) => invoke<CommandSuggestion[]>("detect_commands", { baseDir }),
  deleteProject: (id: string, expectedRevision: number) =>
    invoke<Config>("delete_project", { id, expectedRevision }),
  previewProject: (project: Project, commands: HandyCommand[], expectedConfigRevision: number) =>
    invoke<DefinitionPreview>("preview_desktop_project", {
      project,
      commands,
      expectedConfigRevision,
    }),
  previewRecipe: (recipe: Group, expectedConfigRevision: number) =>
    invoke<DefinitionPreview>("preview_desktop_recipe", { recipe, expectedConfigRevision }),
  applyDefinition: (request: DefinitionApplyRequest) => invoke("apply_definition", { request }),
  executionBindings: (labId: string, serviceId: string) =>
    invoke<ExecutionBinding[]>("list_execution_bindings", { labId, serviceId }),
  previewBindingChange: (change: BindingDraft, expectedConfigRevision: number) =>
    invoke<DefinitionPreview>("preview_binding_change", { change, expectedConfigRevision }),
  previewBindingSwitch: (instanceId: string, bindingId?: string) =>
    invoke<BindingSwitchPreview>("preview_binding_switch", { instanceId, bindingId }),
  applyBindingSwitch: (preview: BindingSwitchPreview, requestId: string, bindingId?: string) =>
    invoke<Operation>("submit_binding_operation", {
      request: {
        requestId,
        expectedSessionId: preview.sessionId,
        instanceId: preview.instanceId,
        previewId: preview.previewId,
        bindingId,
      },
    }),
  reviewDefinitionTrust: (serviceId: string) =>
    invoke<DefinitionTrustReview>("review_definition_trust", { serviceId }),
  approveDefinitionTrust: (review: DefinitionTrustReview) =>
    invoke("approve_definition_trust", {
      serviceId: review.serviceId,
      expectedConfigRevision: review.configRevision,
      executionRevision: review.executionRevision,
    }),
  deleteGroup: (id: string, expectedRevision: number) =>
    invoke<Config>("delete_group", { id, expectedRevision }),
  start: (target: TargetRef, expectedSessionId: string, labId: string) =>
    submit("start_target", scoped({ target }, labId), expectedSessionId),
  stop: (target: TargetRef, expectedSessionId: string, labId: string, externalRevision?: number) =>
    submit("stop_target", scoped({ target, externalRevision }, labId), expectedSessionId).then(
      (operation) => [operation],
    ),
  stopActivation: (activationId: string, expectedSessionId: string, labId: string) =>
    submit("stop_activation", scoped({ activationId }, labId), expectedSessionId),
  operation: (id: string) => invoke<Operation>("get_operation", { id }),
  logs: (labId: string, cursor: LogCursor, commandId?: string) =>
    invoke<LogPage>("read_logs", {
      labId,
      request: { cursor, commandId, maxEntries: 200, maxBytes: 262144 },
    }),
  logHistory: (
    labId: string,
    options: { before?: string; commandId?: string; contains?: string },
  ) =>
    invoke<DesktopLogHistoryPage>("read_log_history", {
      labId,
      request: { ...options, maxEntries: 200, maxBytes: 262144 },
    }),
  setMcpAccess: (enabled: boolean) => invoke<ConnectionStatus>("set_mcp_access", { enabled }),
  setDefinitionEdits: (enabled: boolean) =>
    invoke<ConnectionStatus>("set_definition_edits", { enabled }),
  setFullAgentControl: (enabled: boolean) =>
    invoke<ConnectionStatus>("set_full_agent_control", { enabled }),
  clearLogs: (labId: string) => invoke<number>("clear_logs", { labId }),
  quit: () => invoke<void>("quit_handy"),
  onChange: (handler: () => void): Promise<UnlistenFn> => listen("application-changed", handler),
};

// Legacy default-lab requests retain the same retry fingerprint.
function scoped<T extends object>(target: T, labId: string): T & { labId?: string } {
  return labId === DEFAULT_LAB_ID ? target : { ...target, labId };
}

interface PendingRequest {
  requestId: string;
  sessionId: string;
}

const pending = new Map<string, PendingRequest>();
const inFlight = new Map<string, Promise<Operation>>();
const storagePrefix = "handy.pending-operation.";

function readPending(fingerprint: string): PendingRequest | undefined {
  const active = pending.get(fingerprint);
  if (active) return active;
  try {
    const saved = localStorage.getItem(storagePrefix + fingerprint);
    if (!saved) return undefined;
    const request = JSON.parse(saved);
    if (typeof request?.requestId === "string" && typeof request?.sessionId === "string") {
      return request;
    }
  } catch {
    // The in-memory key is still available if WebView storage is unavailable.
  }
  return undefined;
}

function recordPending(fingerprint: string, request?: PendingRequest) {
  if (request) pending.set(fingerprint, request);
  else pending.delete(fingerprint);
  try {
    if (request) localStorage.setItem(storagePrefix + fingerprint, JSON.stringify(request));
    else localStorage.removeItem(storagePrefix + fingerprint);
  } catch {
    // The in-memory key is still available if WebView storage is unavailable.
  }
}

function errorCode(error: unknown) {
  return error && typeof error === "object" && "code" in error && typeof error.code === "string"
    ? error.code
    : undefined;
}

async function findReceipt(requestId: string): Promise<Operation | undefined> {
  try {
    return await api.operation(requestId);
  } catch (error) {
    if (errorCode(error) === "OPERATION_NOT_FOUND") return undefined;
    throw error;
  }
}

function clearPending(fingerprint: string, request: PendingRequest) {
  const current = readPending(fingerprint);
  if (current?.requestId === request.requestId && current.sessionId === request.sessionId) {
    recordPending(fingerprint);
  }
}

function submit(
  command: "start_target" | "stop_target" | "stop_activation",
  target: ({ target: TargetRef; externalRevision?: number } | { activationId: string }) & {
    labId?: string;
  },
  sessionId: string,
): Promise<Operation> {
  const fingerprint = JSON.stringify([command, target]);
  const existing = inFlight.get(fingerprint);
  if (existing) return existing;
  const promise = submitOnce(command, target, sessionId).finally(() => {
    if (inFlight.get(fingerprint) === promise) inFlight.delete(fingerprint);
  });
  inFlight.set(fingerprint, promise);
  return promise;
}

async function submitOnce(
  command: "start_target" | "stop_target" | "stop_activation",
  target: ({ target: TargetRef; externalRevision?: number } | { activationId: string }) & {
    labId?: string;
  },
  sessionId: string,
): Promise<Operation> {
  const fingerprint = JSON.stringify([command, target]);
  const previous = readPending(fingerprint);
  const request = previous ?? { requestId: crypto.randomUUID(), sessionId };
  if (previous) {
    const receipt = await findReceipt(request.requestId);
    if (receipt) {
      clearPending(fingerprint, request);
      return receipt;
    }
    if (request.sessionId !== sessionId) {
      clearPending(fingerprint, request);
      throw {
        code: "SESSION_CHANGED",
        message: `No receipt was found for request ${request.requestId} from the previous runtime. Review the current snapshot before starting a new operation.`,
      };
    }
  }

  const current = readPending(fingerprint);
  if (
    current &&
    (current.requestId !== request.requestId || current.sessionId !== request.sessionId)
  ) {
    throw {
      code: "REQUEST_SUPERSEDED",
      message: "Another request is already pending for this action.",
    };
  }
  recordPending(fingerprint, request);
  const args = { ...target, requestId: request.requestId, expectedSessionId: request.sessionId };
  try {
    const result =
      command === "stop_target"
        ? (await invoke<Operation[]>(command, args))[0]
        : await invoke<Operation>(command, args);
    clearPending(fingerprint, request);
    return result;
  } catch (error) {
    const code = errorCode(error);
    if (code && code !== "RECEIPT_DURABILITY_UNCERTAIN") {
      clearPending(fingerprint, request);
    } else {
      const receipt = await findReceipt(request.requestId).catch(() => undefined);
      if (receipt) {
        clearPending(fingerprint, request);
        return receipt;
      }
    }
    throw error;
  }
}
