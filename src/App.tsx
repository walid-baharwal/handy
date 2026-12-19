import { useEffect, useMemo, useRef, useState } from "react";
import { api } from "./api";
import { NavButton } from "./components/ui";
import { GroupEditor, GroupsView } from "./features/groups";
import { ProjectEditor, ProjectsView } from "./features/projects";
import { RunningView } from "./features/running";
import { appendBoundedLogs, mergeLogs, formatError } from "./lib/runtime";
import type {
  Activation,
  Operation,
  ConnectionStatus,
  Config,
  Group,
  LogEntry,
  ProcessStatus,
  Project,
  RuntimeEntry,
  LogCursor,
  TargetRef,
} from "./types";

type View = "projects" | "groups" | "running";

const emptyConfig: Config = { schemaVersion: 1, projects: {}, commands: {}, groups: {} };
const liveStatuses: ProcessStatus[] = ["starting", "running", "stopping"];

export default function App() {
  const [view, setView] = useState<View>("projects");
  const [config, setConfig] = useState<Config>(emptyConfig);
  const [runtime, setRuntime] = useState<RuntimeEntry[]>([]);
  const [logs, setLogs] = useState<LogEntry[]>([]);
  const [projectEditor, setProjectEditor] = useState<Project | "new" | null>(null);
  const [groupEditor, setGroupEditor] = useState<Group | "new" | null>(null);
  const [selectedLog, setSelectedLog] = useState<string | null>(null);
  const [error, setError] = useState("");
  const [loading, setLoading] = useState(true);
  const logBytes = useRef(0);
  const [sessionId, setSessionId] = useState("");
  const [configRevision, setConfigRevision] = useState(1);
  const [editorRevision, setEditorRevision] = useState(1);
  const [activations, setActivations] = useState<Activation[]>([]);
  const [operations, setOperations] = useState<Operation[]>([]);
  const [mcp, setMcp] = useState<ConnectionStatus>({ enabled: false, connectionFile: "" });
  const [mcpBusy, setMcpBusy] = useState(false);

  useEffect(() => {
    let disposed = false;
    let inFlight = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    let cursor: LogCursor | undefined;
    let knownSession = "";
    let unlisten: (() => void) | undefined;

    function schedule() {
      if (disposed || timer) return;
      timer = setTimeout(() => {
        timer = undefined;
        void refresh();
      }, 100);
    }

    async function refresh() {
      if (disposed) return;
      if (inFlight) {
        schedule();
        return;
      }
      inFlight = true;
      try {
        const snapshot = await api.snapshot();
        if (disposed) return;
        if (knownSession !== snapshot.sessionId) {
          knownSession = snapshot.sessionId;
          cursor = undefined;
          logBytes.current = 0;
          setLogs([]);
        }
        setSessionId(snapshot.sessionId);
        setConfigRevision(snapshot.configRevision);
        setConfig(snapshot.config);
        setRuntime(snapshot.runtime);
        setActivations(snapshot.activations);
        setOperations(snapshot.operations);
        setMcp(snapshot.mcp);
        if (snapshot.startupWarning) setError(snapshot.startupWarning);
        for (let pageNumber = 0; pageNumber < 8; pageNumber += 1) {
          const page = await api.logs(cursor);
          if (disposed) return;
          cursor = page.cursor;
          setLogs((current) => {
            const initial =
              page.reset || page.gap
                ? []
                : current.filter((entry) => entry.sequence >= page.earliestSequence);
            const merged = mergeLogs(initial, page.entries);
            const [next, bytes] = appendBoundedLogs([], 0, merged);
            logBytes.current = bytes;
            return next;
          });
          if (!page.hasMore) break;
          if (pageNumber === 7) schedule();
        }
      } catch (cause) {
        if (!disposed) setError(formatError(cause));
      } finally {
        inFlight = false;
        if (!disposed) setLoading(false);
      }
    }

    // Events invalidate cached state. Periodic/focus reconciliation also repairs missed events.
    void api
      .onChange(schedule)
      .then((stop) => {
        if (disposed) stop();
        else {
          unlisten = stop;
          schedule();
        }
      })
      .catch((cause) => {
        if (!disposed) setError(formatError(cause));
      });
    void refresh();
    const poll = setInterval(schedule, 2000);
    window.addEventListener("focus", schedule);
    window.addEventListener("online", schedule);
    document.addEventListener("visibilitychange", schedule);
    return () => {
      disposed = true;
      unlisten?.();
      clearInterval(poll);
      clearTimeout(timer);
      window.removeEventListener("focus", schedule);
      window.removeEventListener("online", schedule);
      document.removeEventListener("visibilitychange", schedule);
    };
  }, []);

  const runtimeById = useMemo(
    () => Object.fromEntries(runtime.map((entry) => [entry.commandId, entry])),
    [runtime],
  );
  const runningCount = runtime.filter((entry) => liveStatuses.includes(entry.status)).length;

  function showError(value: unknown) {
    setError(formatError(value));
  }

  async function run(target: TargetRef) {
    setError("");
    try {
      await api.start(target, sessionId);
    } catch (cause) {
      showError(cause);
    }
  }

  async function stop(target: TargetRef) {
    setError("");
    try {
      await api.stop(target, sessionId);
    } catch (cause) {
      showError(cause);
    }
  }

  async function removeProject(project: Project) {
    if (!confirm(`Delete ${project.name} and its commands?`)) return;
    try {
      setConfig(await api.deleteProject(project.id, configRevision));
    } catch (cause) {
      showError(cause);
    }
  }

  async function removeGroup(group: Group) {
    if (!confirm(`Delete group ${group.name}?`)) return;
    try {
      setConfig(await api.deleteGroup(group.id, configRevision));
    } catch (cause) {
      showError(cause);
    }
  }

  return (
    <div className="app-shell">
      <aside className="sidebar">
        <div className="brand">
          <span className="brand-mark">H</span>
          <div>
            <strong>handy</strong>
            <small>local service switchboard</small>
          </div>
        </div>
        <nav>
          <NavButton
            active={view === "projects"}
            onClick={() => setView("projects")}
            icon="01"
            label="Stacks"
          />
          <NavButton
            active={view === "groups"}
            onClick={() => setView("groups")}
            icon="02"
            label="Recipes"
          />
          <NavButton
            active={view === "running"}
            onClick={() => setView("running")}
            icon="03"
            label="Console"
            badge={runningCount || undefined}
          />
        </nav>
        <div className="sidebar-foot">
          <span className="status-dot" /> ON DEVICE <b>v0.1</b>
        </div>
      </aside>

      <main>
        {error && (
          <div className="error-banner">
            <span>{error}</span>
            <button aria-label="Dismiss error" onClick={() => setError("")}>
              ×
            </button>
          </div>
        )}
        {!loading && (
          <section className="runtime-panel" aria-label="Shared runtime activity">
            <div className="mcp-controls">
              <strong>MCP {mcp.enabled ? "enabled" : "disabled"}</strong>
              <span>
                {mcp.enabled
                  ? "Agents connect to this Handy runtime with handy mcp."
                  : "Enable to let local agents inspect and operate Handy."}
              </span>
              <button
                disabled={mcpBusy}
                onClick={async () => {
                  setMcpBusy(true);
                  try {
                    setMcp(await api.setMcpAccess(!mcp.enabled));
                  } catch (cause) {
                    showError(cause);
                  } finally {
                    setMcpBusy(false);
                  }
                }}
              >
                {mcp.enabled ? "Disable access" : "Enable MCP"}
              </button>
              {mcp.enabled && (
                <button
                  disabled={mcpBusy}
                  onClick={async () => {
                    setMcpBusy(true);
                    try {
                      setMcp(await api.setMcpAccess(true));
                    } catch (cause) {
                      showError(cause);
                    } finally {
                      setMcpBusy(false);
                    }
                  }}
                >
                  Rotate access
                </button>
              )}
            </div>
            {mcp.enabled && (
              <code className="connection-path">Connection file: {mcp.connectionFile}</code>
            )}
            {activations
              .filter((activation) => !["stopped", "interrupted"].includes(activation.state))
              .map((activation) => {
                const busy = operations.some(
                  (operation) =>
                    operation.activationId === activation.id &&
                    ["queued", "running"].includes(operation.state),
                );
                const retry =
                  activation.state === "partial" &&
                  activation.serviceIds.some((id) =>
                    operations.some(
                      (operation) =>
                        operation.action === "stop" &&
                        operation.activationId === activation.id &&
                        operation.results.some(
                          (result) => result.commandId === id && result.outcome === "failed",
                        ),
                    ),
                  );
                const targetName =
                  activation.target.kind === "group"
                    ? config.groups[activation.target.id]?.name
                    : activation.target.kind === "project"
                      ? config.projects[activation.target.id]?.name
                      : config.commands[activation.target.id]?.name;
                return (
                  <div className="activation-row" key={activation.id}>
                    <div>
                      <strong>{targetName ?? activation.target.id}</strong> · {activation.state} ·{" "}
                      {activation.serviceIds.length} services
                      {activation.serviceIds.length > 0 && (
                        <small>
                          {activation.serviceIds
                            .map((id) => config.commands[id]?.name ?? id)
                            .join(", ")}
                        </small>
                      )}
                      <small>
                        {activation.actor.kind === "ui"
                          ? "Desktop"
                          : `Agent ${activation.actor.sessionId.slice(0, 8)}`}{" "}
                        · activation {activation.id}
                      </small>
                    </div>
                    <button
                      disabled={busy}
                      onClick={() => {
                        void api.stopActivation(activation.id, sessionId).catch(showError);
                      }}
                    >
                      {busy ? "In progress…" : retry ? "Retry cleanup" : "Release activation"}
                    </button>
                  </div>
                );
              })}
            {operations.length > 0 && (
              <details
                className="operation-history"
                open={operations.some((operation) =>
                  ["queued", "running", "failed", "partial", "interrupted"].includes(
                    operation.state,
                  ),
                )}
              >
                <summary>
                  Operations ·{" "}
                  {
                    operations.filter((operation) =>
                      ["queued", "running"].includes(operation.state),
                    ).length
                  }{" "}
                  in progress
                </summary>
                {[...operations]
                  .sort((a, b) => b.createdAt - a.createdAt)
                  .slice(0, 12)
                  .map((operation) => (
                    <div className="operation-row" key={operation.id}>
                      <span>
                        <strong>
                          {operation.action} · {operation.state}
                        </strong>{" "}
                        · {operation.actor.kind === "ui" ? "Desktop" : "Agent"} ·{" "}
                        {operation.results.length}/{operation.serviceIds.length} services
                      </span>
                      <code>{operation.id}</code>
                      {operation.durableState && (
                        <small>
                          Last saved checkpoint · {operation.durableState} ·{" "}
                          {operation.durableResultCount} services
                        </small>
                      )}
                      {operation.results.map((result) => (
                        <small key={result.commandId}>
                          {config.commands[result.commandId]?.name ?? result.commandId}:{" "}
                          {result.outcome}
                          {result.message ? ` — ${result.message}` : ""}
                        </small>
                      ))}
                      {operation.error && (
                        <small role="alert">
                          {operation.error.code}: {operation.error.message}
                        </small>
                      )}
                    </div>
                  ))}
              </details>
            )}
          </section>
        )}
        {loading ? (
          <div className="loading">Loading Handy…</div>
        ) : view === "projects" ? (
          <ProjectsView
            config={config}
            runtime={runtimeById}
            activations={activations}
            onAdd={() => {
              setEditorRevision(configRevision);
              setProjectEditor("new");
            }}
            onEdit={(project) => {
              setEditorRevision(configRevision);
              setProjectEditor(project);
            }}
            onDelete={removeProject}
            onRun={run}
            onStop={stop}
            onLogs={(id) => {
              setSelectedLog(id);
              setView("running");
            }}
          />
        ) : view === "groups" ? (
          <GroupsView
            config={config}
            runtime={runtimeById}
            activations={activations}
            onAdd={() => {
              setEditorRevision(configRevision);
              setGroupEditor("new");
            }}
            onEdit={(group) => {
              setEditorRevision(configRevision);
              setGroupEditor(group);
            }}
            onDelete={removeGroup}
            onRun={run}
            onStop={stop}
          />
        ) : (
          <RunningView
            config={config}
            runtime={runtimeById}
            activations={activations}
            logs={logs}
            selected={selectedLog}
            onSelect={setSelectedLog}
            onRun={run}
            onStop={stop}
            onClear={() => {
              void api
                .clearLogs()
                .then((boundary) => {
                  setLogs((current) => {
                    const [logs, bytes] = appendBoundedLogs(
                      [],
                      0,
                      current.filter((entry) => entry.sequence >= boundary),
                    );
                    logBytes.current = bytes;
                    return logs;
                  });
                })
                .catch(showError);
            }}
          />
        )}
      </main>

      {projectEditor && (
        <ProjectEditor
          value={projectEditor === "new" ? undefined : projectEditor}
          config={config}
          onClose={() => setProjectEditor(null)}
          onSave={async (project, commands) => {
            setConfig(await api.saveProject(project, commands, editorRevision));
            setProjectEditor(null);
          }}
          onError={showError}
        />
      )}
      {groupEditor && (
        <GroupEditor
          value={groupEditor === "new" ? undefined : groupEditor}
          config={config}
          onClose={() => setGroupEditor(null)}
          onSave={async (group) => {
            setConfig(await api.saveGroup(group, editorRevision));
            setGroupEditor(null);
          }}
          onError={showError}
        />
      )}
    </div>
  );
}
