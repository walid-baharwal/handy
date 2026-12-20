import { useEffect, useMemo, useRef, useState } from "react";
import { api } from "./api";
import { Modal, NavButton } from "./components/ui";
import { BindingPicker } from "./features/bindings";
import { TrustReview } from "./features/definitions/trust";
import { EndpointSettings } from "./features/execution/endpoints";
import { GroupEditor, GroupsView } from "./features/groups";
import { VersionPicker } from "./features/images";
import { IntegrationSettings } from "./features/integration";
import { ProjectEditor, ProjectsView } from "./features/projects";
import { LaunchPlan, ReadinessResults } from "./features/readiness/plan";
import { ReadinessSettings } from "./features/readiness/settings";
import { RunningView } from "./features/running";
import { ResourcesView } from "./features/resources";
import { resources } from "./features/resources/api";
import { Estimate, LaunchEstimate } from "./features/resources/plan";
import type { ResourcePlan } from "./features/resources/types";
import { LabSettings } from "./features/labs/settings";
import type { LabRecord } from "./features/labs/types";
import { ExportPortable, ImportPortable } from "./features/portability";
import { PortableBindingSettings } from "./features/portability/bindings";
import type { PortableTarget } from "./features/portability/types";
import {
  appendBoundedLogs,
  DEFAULT_LAB_ID,
  instanceId,
  mergeLogs,
  formatError,
} from "./lib/runtime";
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
  StructuredExecution,
  LogCursor,
  TargetRef,
} from "./types";

type View = "projects" | "groups" | "running" | "resources";

const emptyConfig: Config = {
  schemaVersion: 1,
  projects: {},
  commands: {},
  groups: {},
};
const liveStatuses: ProcessStatus[] = ["starting", "running", "stopping"];

function operationInProgress(operation: Operation) {
  return operation.state === "queued" || operation.state === "running";
}

export default function App() {
  const [view, setView] = useState<View>("projects");
  const [estimatedTarget, setEstimatedTarget] = useState<TargetRef | null>(null);
  const [launchWarnings, setLaunchWarnings] = useState<{ target: TargetRef; plan: ResourcePlan }[]>(
    [],
  );
  const launchWarning = launchWarnings[0];
  function dismissLaunchWarning() {
    setLaunchWarnings((warnings) => warnings.slice(1));
  }
  const pendingEstimates = useRef(new Set<string>());
  const [runtimeRevision, setRuntimeRevision] = useState(0);
  const [labId, setLabId] = useState(DEFAULT_LAB_ID);
  const labRef = useRef(DEFAULT_LAB_ID);
  const [labs, setLabs] = useState<LabRecord[]>([]);
  const [labSettings, setLabSettings] = useState(false);
  const [storedConfig, setConfig] = useState<Config>(emptyConfig);
  const [desktopExecutions, setDesktopExecutions] = useState<Record<string, StructuredExecution>>(
    {},
  );
  const [runtime, setRuntime] = useState<RuntimeEntry[]>([]);
  const [logs, setLogs] = useState<LogEntry[]>([]);
  const [projectEditor, setProjectEditor] = useState<Project | "new" | null>(null);
  const [groupEditor, setGroupEditor] = useState<Group | "new" | null>(null);
  const [exportTarget, setExportTarget] = useState<PortableTarget | null>(null);
  const [importingPortable, setImportingPortable] = useState(false);
  const [portableBindingService, setPortableBindingService] = useState<string | null>(null);
  const [trustReview, setTrustReview] = useState<string | null>(null);
  const [bindingServiceId, setBindingServiceId] = useState<string | null>(null);
  const [versionEditor, setVersionEditor] = useState<{
    serviceId: string;
    initialSetup?: "localSettings";
  }>();
  const versionServiceId = versionEditor?.serviceId;
  const [readinessServiceId, setReadinessServiceId] = useState<string | null>(null);
  const [plannedRecipe, setPlannedRecipe] = useState<Group | null>(null);
  const [endpointSettings, setEndpointSettings] = useState(false);
  const [integrationSettings, setIntegrationSettings] = useState(false);
  const [unresolvedServices, setUnresolvedServices] = useState<ReadonlySet<string>>(new Set());
  const [pendingTrust, setPendingTrust] = useState<ReadonlySet<string>>(new Set());
  const [selectedLog, setSelectedLog] = useState<string | null>(null);
  const [error, setError] = useState("");
  const [loading, setLoading] = useState(true);
  const logBytes = useRef(0);
  const [sessionId, setSessionId] = useState("");
  const [configRevision, setConfigRevision] = useState(1);
  const [editorRevision, setEditorRevision] = useState(1);
  const [activations, setActivations] = useState<Activation[]>([]);
  const [operations, setOperations] = useState<Operation[]>([]);
  const [mcp, setMcp] = useState<ConnectionStatus>({
    enabled: false,
    connectionFile: "",
  });
  const [mcpBusy, setMcpBusy] = useState(false);

  function selectLab(id: string) {
    if (id === labRef.current) return;
    labRef.current = id;
    setLoading(true);
    setEstimatedTarget(null);
    setLaunchWarnings([]);
    setError("");
    setLogs([]);
    setRuntime([]);
    setOperations([]);
    setActivations([]);
    setSelectedLog(null);
    setLabId(id);
  }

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
        const snapshot = await api.compactSnapshot(labId);
        if (disposed || labRef.current !== labId) return;
        if (knownSession !== snapshot.sessionId) {
          knownSession = snapshot.sessionId;
          cursor = undefined;
          logBytes.current = 0;
          setLogs([]);
        }
        setSessionId(snapshot.sessionId);
        setConfigRevision(snapshot.configRevision);
        setRuntimeRevision(snapshot.revision);
        if (snapshot.labs) setLabs(snapshot.labs);
        setConfig(snapshot.config);
        setDesktopExecutions(snapshot.desktopExecutions ?? {});
        setPendingTrust(new Set(snapshot.pendingTrustServiceIds));
        setUnresolvedServices(new Set(snapshot.unresolvedServiceIds));
        setRuntime(snapshot.runtime);
        setActivations(
          snapshot.activations.filter(
            (activation) => (activation.labId ?? DEFAULT_LAB_ID) === labId,
          ),
        );
        setOperations(
          snapshot.operations.filter((operation) => (operation.labId ?? DEFAULT_LAB_ID) === labId),
        );
        setMcp(snapshot.mcp);
        if (snapshot.startupWarning) setError(snapshot.startupWarning);
        for (let pageNumber = 0; pageNumber < 8; pageNumber += 1) {
          const page = await api.logs(labId, cursor);
          if (disposed || labRef.current !== labId) return;
          cursor = page.cursor;
          setLogs((current) => {
            const initial =
              page.reset || page.gap
                ? []
                : current.filter((entry) => entry.sequence >= page.earliestSequence);
            const merged = mergeLogs(
              initial,
              page.entries.filter((entry) => entry.labId === labId),
            );
            const [next, bytes] = appendBoundedLogs([], 0, merged);
            logBytes.current = bytes;
            return next;
          });
          if (!page.hasMore) break;
          if (pageNumber === 7) schedule();
        }
      } catch (cause) {
        if (!disposed && labRef.current === labId) setError(formatError(cause));
      } finally {
        inFlight = false;
        if (!disposed && labRef.current === labId) setLoading(false);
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
  }, [labId]);

  const config = useMemo(() => {
    const commands = { ...storedConfig.commands };
    for (const [serviceId, execution] of Object.entries(desktopExecutions)) {
      if (Object.hasOwn(commands, serviceId)) {
        commands[serviceId] = { ...commands[serviceId], execution };
      }
    }
    return { ...storedConfig, commands };
  }, [storedConfig, desktopExecutions]);
  const runtimeByInstance = useMemo(
    () => new Map(runtime.map((entry) => [entry.instanceId, entry])),
    [runtime],
  );
  const runningCount = runtime.filter(
    (entry) => entry.labId === labId && liveStatuses.includes(entry.status),
  ).length;
  const inProgress = operations.filter(operationInProgress);

  function showError(value: unknown) {
    setError(formatError(value));
  }

  async function start(target: TargetRef) {
    setError("");
    try {
      await api.start(target, sessionId, labId);
    } catch (cause) {
      showError(cause);
    }
  }

  async function run(target: TargetRef) {
    const key = JSON.stringify([labId, target.kind, target.id]);
    if (pendingEstimates.current.has(key)) return;
    pendingEstimates.current.add(key);
    let timer: ReturnType<typeof setTimeout> | undefined;
    try {
      const estimate = await Promise.race([
        resources.plan(labId, target).catch(() => undefined),
        new Promise<undefined>((resolve) => {
          timer = setTimeout(resolve, 1200);
        }),
      ]);
      if (labRef.current !== labId) return;
      if (estimate?.status === "insufficient") {
        setLaunchWarnings((warnings) => [...warnings, { target, plan: estimate }]);
      } else {
        await start(target);
      }
    } finally {
      clearTimeout(timer);
      pendingEstimates.current.delete(key);
    }
  }

  async function stop(target: TargetRef) {
    setError("");
    try {
      await api.stop(target, sessionId, labId);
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
          <label>
            Lab
            <select value={labId} onChange={(event) => selectLab(event.target.value)}>
              {labs.length === 0 && <option value={DEFAULT_LAB_ID}>Default lab</option>}
              {labs.map((lab) => (
                <option key={lab.labId} value={lab.labId}>
                  {lab.name}
                </option>
              ))}
            </select>
          </label>
          <button type="button" disabled={!sessionId} onClick={() => setLabSettings(true)}>
            Manage labs
          </button>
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
          <NavButton
            active={view === "resources"}
            onClick={() => setView("resources")}
            icon="04"
            label="Resources"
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
              <strong>Local automation {mcp.enabled ? "enabled" : "disabled"}</strong>
              <span>
                {mcp.enabled
                  ? "The Handy CLI and MCP can inspect and operate this runtime."
                  : "Enable to allow access from the Handy CLI and MCP."}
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
                {mcp.enabled ? "Disable access" : "Enable local automation"}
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
              <button type="button" onClick={() => setEndpointSettings(true)}>
                Remote dependencies
              </button>
              <button
                type="button"
                disabled={!sessionId}
                onClick={() => setIntegrationSettings(true)}
              >
                Integration verification
              </button>
            </div>
            {mcp.enabled && (
              <div className="activation-row">
                <button
                  type="button"
                  role="switch"
                  aria-checked={mcp.definitionEditsEnabled === true}
                  disabled={mcpBusy}
                  onClick={async () => {
                    setMcpBusy(true);
                    try {
                      setMcp(await api.setDefinitionEdits(!mcp.definitionEditsEnabled));
                    } catch (cause) {
                      showError(cause);
                    } finally {
                      setMcpBusy(false);
                    }
                  }}
                >
                  Allow definition edits
                </button>
                <small>{mcp.definitionEditsEnabled ? "Allowed until restart" : "Off"}</small>
              </div>
            )}
            {mcp.enabled && (
              <code className="connection-path">Connection file: {mcp.connectionFile}</code>
            )}
            {activations
              .filter(
                (activation) =>
                  (activation.labId ?? DEFAULT_LAB_ID) === DEFAULT_LAB_ID &&
                  !["stopped", "interrupted"].includes(activation.state),
              )
              .map((activation) => {
                const busy = inProgress.some(
                  (operation) => operation.activationId === activation.id,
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
                        · lab {labId} · activation {activation.id}
                      </small>
                    </div>
                    <button
                      disabled={busy}
                      onClick={() => {
                        void api.stopActivation(activation.id, sessionId, labId).catch(showError);
                      }}
                    >
                      {busy
                        ? "In progress…"
                        : activation.retryCleanup
                          ? "Retry cleanup"
                          : "Release activation"}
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
                <summary>Operations · {inProgress.length} in progress</summary>
                {[...operations]
                  .sort((a, b) => b.createdAt - a.createdAt)
                  .map((operation) => (
                    <div className="operation-row" key={operation.id}>
                      <span>
                        <strong>
                          {operation.action} · {operation.state}
                        </strong>{" "}
                        · {operation.actor.kind === "ui" ? "Desktop" : "Agent"} ·{" "}
                        {operation.results.length}/{operation.serviceIds.length} services
                      </span>
                      <code>
                        Lab {labId} · {operation.id}
                      </code>
                      {operation.durableState && (
                        <small>
                          Last saved checkpoint · {operation.durableState} ·{" "}
                          {operation.durableResultCount} services
                        </small>
                      )}
                      {operation.buildArtifact && (
                        <>
                          <small>
                            Built {operation.buildArtifact.platform} ·{" "}
                            {operation.buildArtifact.cacheAllowed
                              ? "cache allowed"
                              : "cache disabled"}
                          </small>
                          <code>{operation.buildArtifact.imageId}</code>
                          <small>Commit {operation.buildArtifact.revision}</small>
                          <small>Recipe {operation.buildArtifact.recipeDigest}</small>
                          <small>Archive {operation.buildArtifact.archiveDigest}</small>
                        </>
                      )}
                      {operation.results.map((result) => (
                        <small key={result.instanceId ?? result.commandId}>
                          {config.commands[result.commandId]?.name ?? result.commandId}:{" "}
                          {result.outcome}
                          {result.networkAlias && ` · DNS alias ${result.networkAlias}`}
                          {result.message ? ` — ${result.message}` : ""}
                        </small>
                      ))}
                      {operation.readiness && operation.readiness.length > 0 && (
                        <ReadinessResults results={operation.readiness} config={config} />
                      )}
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
            labId={labId}
            config={config}
            runtime={runtimeByInstance}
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
            onExport={(project) => setExportTarget({ kind: "project", id: project.id })}
            onRun={run}
            onEstimate={setEstimatedTarget}
            onStop={stop}
            pendingTrust={pendingTrust}
            unresolvedServices={unresolvedServices}
            onPortableBindings={setPortableBindingService}
            onReviewTrust={setTrustReview}
            onBindings={setBindingServiceId}
            onVersions={(serviceId) => setVersionEditor({ serviceId })}
            onReadiness={setReadinessServiceId}
            onLogs={(id) => {
              setSelectedLog(id);
              setView("running");
            }}
          />
        ) : view === "groups" ? (
          <GroupsView
            labId={labId}
            config={config}
            runtime={runtimeByInstance}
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
            unresolvedServices={unresolvedServices}
            onExport={(group) => setExportTarget({ kind: "recipe", id: group.id })}
            onImport={() => setImportingPortable(true)}
            onPlan={setPlannedRecipe}
            onRun={run}
            onEstimate={setEstimatedTarget}
            onStop={stop}
          />
        ) : view === "resources" ? (
          <ResourcesView
            key={labId}
            labId={labId}
            config={config}
            configRevision={configRevision}
            runtimeRevision={runtimeRevision}
            runtime={runtimeByInstance}
          />
        ) : (
          <RunningView
            labId={labId}
            config={config}
            runtime={runtimeByInstance}
            activations={activations}
            logs={logs}
            selected={selectedLog}
            onSelect={setSelectedLog}
            onRun={run}
            onEstimate={setEstimatedTarget}
            onStop={stop}
            onClear={() => {
              void api
                .clearLogs(labId)
                .then((boundary) => {
                  if (labRef.current !== labId) return;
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
          unresolvedServices={unresolvedServices}
          config={config}
          onClose={() => setProjectEditor(null)}
          initialRevision={editorRevision}
          configRevision={configRevision}
          sessionId={sessionId}
          onApplied={() => setProjectEditor(null)}
          onError={showError}
        />
      )}
      {groupEditor && (
        <GroupEditor
          value={groupEditor === "new" ? undefined : groupEditor}
          config={config}
          onClose={() => setGroupEditor(null)}
          initialRevision={editorRevision}
          configRevision={configRevision}
          sessionId={sessionId}
          onApplied={() => setGroupEditor(null)}
        />
      )}
      {trustReview && (
        <TrustReview
          serviceId={trustReview}
          serviceName={config.commands[trustReview]?.name ?? trustReview}
          sessionId={sessionId}
          configRevision={configRevision}
          onClose={() => setTrustReview(null)}
        />
      )}
      {bindingServiceId && config.commands[bindingServiceId] && (
        <BindingPicker
          labId={labId}
          key={bindingServiceId}
          command={config.commands[bindingServiceId]}
          commands={config.commands}
          runtime={runtimeByInstance.get(instanceId(labId, bindingServiceId))}
          recipes={Object.values(config.groups)}
          configRevision={configRevision}
          sessionId={sessionId}
          onClose={() => setBindingServiceId(null)}
        />
      )}
      {versionServiceId && config.commands[versionServiceId] && (
        <VersionPicker
          labId={labId}
          labs={labs}
          key={instanceId(labId, versionServiceId)}
          command={config.commands[versionServiceId]}
          runtime={runtimeByInstance.get(instanceId(labId, versionServiceId))}
          sessionId={sessionId}
          configRevision={configRevision}
          initialSetup={versionEditor?.initialSetup}
          onClose={() => setVersionEditor(undefined)}
        />
      )}
      {endpointSettings && (
        <EndpointSettings
          configRevision={configRevision}
          onClose={() => setEndpointSettings(false)}
        />
      )}
      {plannedRecipe && (
        <LaunchPlan
          recipe={plannedRecipe}
          config={config}
          labId={labId}
          onClose={() => setPlannedRecipe(null)}
        />
      )}
      {readinessServiceId && config.commands[readinessServiceId] && (
        <ReadinessSettings
          key={readinessServiceId}
          command={config.commands[readinessServiceId]}
          config={config}
          configRevision={configRevision}
          sessionId={sessionId}
          onClose={() => setReadinessServiceId(null)}
        />
      )}
      {labSettings && (
        <LabSettings
          labs={labs}
          labId={labId}
          sessionId={sessionId}
          onSelect={selectLab}
          onCreated={(lab) =>
            setLabs((current) => [...current.filter((item) => item.labId !== lab.labId), lab])
          }
          onClose={() => setLabSettings(false)}
        />
      )}
      {exportTarget && (
        <ExportPortable
          target={exportTarget}
          targetName={
            (exportTarget.kind === "recipe"
              ? config.groups[exportTarget.id]?.name
              : config.projects[exportTarget.id]?.name) ?? exportTarget.id
          }
          sessionId={sessionId}
          configRevision={configRevision}
          onClose={() => setExportTarget(null)}
        />
      )}
      {importingPortable && (
        <ImportPortable
          config={config}
          sessionId={sessionId}
          configRevision={configRevision}
          onClose={() => setImportingPortable(false)}
          onReviewStacks={() => {
            setView("projects");
            setImportingPortable(false);
          }}
        />
      )}
      {portableBindingService && config.commands[portableBindingService] && (
        <PortableBindingSettings
          key={instanceId(labId, portableBindingService)}
          labId={labId}
          command={config.commands[portableBindingService]}
          configRevision={configRevision}
          sessionId={sessionId}
          onClose={() => setPortableBindingService(null)}
          onConfigure={(editor) => {
            const command = config.commands[portableBindingService];
            setPortableBindingService(null);
            if (editor === "project") {
              setEditorRevision(configRevision);
              setProjectEditor(config.projects[command.projectId]);
            }
            if (editor === "worktree") setBindingServiceId(command.id);
            if (editor === "container") setVersionEditor({ serviceId: command.id });
            if (editor === "localSettings") {
              setVersionEditor({ serviceId: command.id, initialSetup: "localSettings" });
            }
            if (editor === "endpoint") setEndpointSettings(true);
            if (editor === "readiness") setReadinessServiceId(command.id);
          }}
        />
      )}
      {integrationSettings && (
        <IntegrationSettings
          labId={labId}
          sessionId={sessionId}
          configRevision={configRevision}
          onClose={() => setIntegrationSettings(false)}
        />
      )}
      {estimatedTarget && (
        <LaunchEstimate
          target={estimatedTarget}
          labId={labId}
          config={config}
          configRevision={configRevision}
          runtimeRevision={runtimeRevision}
          onClose={() => setEstimatedTarget(null)}
        />
      )}
      {launchWarning && (
        <Modal
          title="Launch may exceed available resources"
          subtitle={`Lab ${labId}`}
          onClose={dismissLaunchWarning}
        >
          <form
            onSubmit={(event) => {
              event.preventDefault();
              const { target } = launchWarning;
              dismissLaunchWarning();
              void start(target);
            }}
          >
            <Estimate plan={launchWarning.plan} config={config} compact />
            <div className="modal-actions">
              <button type="button" onClick={dismissLaunchWarning}>
                Cancel
              </button>
              <button
                type="button"
                onClick={() => {
                  dismissLaunchWarning();
                  setView("resources");
                }}
              >
                Adjust settings
              </button>
              <button type="submit" className="primary">
                Start anyway
              </button>
            </div>
          </form>
        </Modal>
      )}
    </div>
  );
}
