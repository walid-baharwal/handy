import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import type {
  CommandSuggestion,
  Config,
  Group,
  HandyCommand,
  LogCursor,
  LogPage,
  Operation,
  ConnectionStatus,
  Project,
  Snapshot,
  TargetRef,
} from "./types";

export const api = {
  snapshot: () => invoke<Snapshot>("get_snapshot"),
  detect: (baseDir: string) => invoke<CommandSuggestion[]>("detect_commands", { baseDir }),
  saveProject: (project: Project, commands: HandyCommand[], expectedRevision: number) =>
    invoke<Config>("save_project", { project, commands, expectedRevision }),
  deleteProject: (id: string, expectedRevision: number) =>
    invoke<Config>("delete_project", { id, expectedRevision }),
  saveGroup: (group: Group, expectedRevision: number) =>
    invoke<Config>("save_group", { group, expectedRevision }),
  deleteGroup: (id: string, expectedRevision: number) =>
    invoke<Config>("delete_group", { id, expectedRevision }),
  start: (target: TargetRef, expectedSessionId: string) =>
    submit<Operation>("start_target", { target, expectedSessionId }),
  stop: (target: TargetRef, expectedSessionId: string) =>
    submit<Operation[]>("stop_target", { target, expectedSessionId }),
  stopActivation: (activationId: string, expectedSessionId: string) =>
    submit<Operation>("stop_activation", { activationId, expectedSessionId }),
  operation: (id: string) => invoke<Operation>("get_operation", { id }),
  logs: (cursor?: LogCursor) =>
    invoke<LogPage>("read_logs", { request: { cursor, maxEntries: 200, maxBytes: 262144 } }),
  setMcpAccess: (enabled: boolean) => invoke<ConnectionStatus>("set_mcp_access", { enabled }),
  clearLogs: () => invoke<number>("clear_logs"),
  onChange: (handler: () => void): Promise<UnlistenFn> => listen("application-changed", handler),
};

// Keep a failed submission's key so a retry of the same action cannot create another activation.
const pending = new Map<string, string>();
async function submit<T>(command: string, arguments_: Record<string, unknown>): Promise<T> {
  const fingerprint = JSON.stringify([command, arguments_]);
  const requestId = pending.get(fingerprint) ?? crypto.randomUUID();
  pending.set(fingerprint, requestId);
  try {
    const result = await invoke<T>(command, { ...arguments_, requestId });
    pending.delete(fingerprint);
    return result;
  } catch (error) {
    // Application errors are definitive. Transport failures retain their key for the next retry.
    if (typeof error === "object" && error && "code" in error) pending.delete(fingerprint);
    throw error;
  }
}
