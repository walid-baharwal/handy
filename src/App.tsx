import { useEffect, useMemo, useRef, useState } from "react";
import { version as appVersion } from "../package.json";
import { api } from "./api";
import { Modal, NavButton } from "./components/ui";
import { BindingPicker } from "./features/bindings";
import { Drawer } from "./features/Drawer";
import { TrustReview } from "./features/definitions/trust";
import { EndpointSettings } from "./features/execution/endpoints";
import { GroupEditor, GroupsView } from "./features/groups";
import { VersionPicker } from "./features/images";
import { IntegrationSettings } from "./features/integration";
import { LabSettings } from "./features/labs/settings";
import type { LabRecord } from "./features/labs/types";
import { ExportPortable, ImportPortable } from "./features/portability";
import { PortableBindingSettings } from "./features/portability/bindings";
import type { PortableTarget } from "./features/portability/types";
import { ProjectEditor, ProjectsView } from "./features/projects";
import { LaunchPlan, ReadinessResults } from "./features/readiness/plan";
import { ReadinessSettings } from "./features/readiness/settings";
import { ResourcesView } from "./features/resources";
import { resources } from "./features/resources/api";
import { Estimate, LaunchEstimate } from "./features/resources/plan";
import type { ResourcePlan } from "./features/resources/types";
import { RunningView } from "./features/running";
import { StopDialog, type StopReview } from "./features/running/stop-review";
import type { WorkspaceMemory } from "./features/workspace";
import { DEFAULT_LAB_ID, describeTargets, formatError, instanceId } from "./lib/runtime";
import { useConsoleLogs } from "./lib/use-console-logs";
import type {
  Activation,
  CompactSnapshot,
  Config,
  ConnectionStatus,
  Group,
  Operation,
  Project,
  RuntimeEntry,
  StructuredExecution,
  TargetRef,
} from "./types";

type View = "projects" | "groups" | "running" | "resources";

const emptyConfig: Config = {
  schemaVersion: 1,
  projects: {},
  commands: {},
  groups: {},
};

function operationInProgress(operation: Operation) {
  return operation.state === "queued" || operation.state === "running";
}

export default function App() {
  const workspaceMemory = useRef(new Map<string, WorkspaceMemory>()).current;
  const [backView, setBackView] = useState<"groups" | "projects">();
  const [view, setView] = useState<View>("projects");
  const [estimatedTarget, setEstimatedTarget] = useState<TargetRef | null>(null);
  const [launchWarnings, setLaunchWarnings] = useState<
    { target: TargetRef; plan: ResourcePlan; opener: Element | null }[]
  >([]);
  const launchWarning = launchWarnings[0];
  function dismissLaunchWarning() {
    setLaunchWarnings((warnings) => warnings.slice(1));
  }
  const [reuseFacts, setReuseFacts] = useState<CompactSnapshot["reuseFacts"]>();
  const [stopReview, setStopReview] = useState<StopReview>();
  const submitting = useRef(new Map<string, string>());
  const [pending, setPending] = useState(new Map<string, string>());
  const [runtimeRevision, setRuntimeRevision] = useState(0);
  const [labId, setLabId] = useState(DEFAULT_LAB_ID);
  const labRef = useRef(DEFAULT_LAB_ID);
  // Leaving a lab invalidates outstanding launch consent, even when returning to it.
  const labSelection = useRef(0);
  const latestDefinition = useRef({ sessionId: "", configRevision: 1 });
  const [labs, setLabs] = useState<LabRecord[]>([]);
  const [labSettings, setLabSettings] = useState(false);
  const [storedConfig, setConfig] = useState<Config>(emptyConfig);
  const [desktopExecutions, setDesktopExecutions] = useState<Record<string, StructuredExecution>>(
    {},
  );
  const [runtime, setRuntime] = useState<RuntimeEntry[]>([]);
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
  const [logSearch, setLogSearch] = useState("");
  const [error, setError] = useState("");
  const [loading, setLoading] = useState(true);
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
  const selectedLogId = selectedLog && storedConfig.commands[selectedLog] ? selectedLog : undefined;
  const consoleLogs = useConsoleLogs(
    view === "running",
    labId,
    sessionId,
    selectedLogId,
    logSearch || undefined,
  );

  function selectLab(id: string) {
    if (id === labRef.current) return;
    labSelection.current += 1;
    labRef.current = id;
    setLoading(true);
    setEstimatedTarget(null);
    setLaunchWarnings([]);
    setStopReview(undefined);
    setReuseFacts(undefined);
    setError("");
    setRuntime([]);
    setOperations([]);
    setActivations([]);
    setSelectedLog(null);
    setLogSearch("");
    setBackView(undefined);
    setLabId(id);
  }

  useEffect(() => {
    let disposed = false;
    let inFlight = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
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
        latestDefinition.current = {
          sessionId: snapshot.sessionId,
          configRevision: snapshot.configRevision,
        };
        setSessionId(snapshot.sessionId);
        setReuseFacts(snapshot.reuseFacts);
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
    (entry) => entry.labId === labId && entry.status === "running" && !entry.statusUnknown,
  ).length;
  const issues = runtime.filter(
    (r) =>
      r.labId === labId &&
      (r.status === "failed" || r.health === "unhealthy" || r.statusUnknown || r.cleanupPending),
  ).length;
  const inProgress = operations.filter(operationInProgress);
  const operationsNeedingAttention = operations.filter((operation) =>
    ["failed", "partial", "interrupted"].includes(operation.state),
  ).length;
  const currentActivations = activations.filter(
    (activation) =>
      (activation.labId ?? DEFAULT_LAB_ID) === labId &&
      !["stopped", "interrupted"].includes(activation.state),
  );

  function showError(value: unknown) {
    setError(formatError(value));
  }

  function actionKey(target: TargetRef) {
    return JSON.stringify([sessionId, labId, target.kind, target.id]);
  }
  function pendingAction(target: TargetRef) {
    const local = pending.get(actionKey(target));
    if (local) return local;
    const operation = inProgress.find(
      (item) =>
        (item.target?.id === target.id && item.target.kind === target.kind) ||
        (target.kind === "command" && item.serviceIds.includes(target.id)),
    );
    if (operation)
      return operation.state === "queued"
        ? "Queued…"
        : {
            start: "Starting…",
            stop: "Stopping…",
            restart: "Restarting…",
            switch: "Switching…",
            build: "Building…",
          }[operation.action];
  }
  async function submitAction(target: TargetRef, label: string, submit: () => Promise<unknown>) {
    const key = actionKey(target);
    if (submitting.current.has(key) || pendingAction(target)) return;
    submitting.current.set(key, label);
    setPending(new Map(submitting.current));
    setError("");
    try {
      await submit();
    } catch (cause) {
      if (labRef.current === labId)
        showError(`${label} ${describeTargets([target], config)} · ${formatError(cause)}`);
    } finally {
      submitting.current.delete(key);
      setPending(new Map(submitting.current));
    }
  }
  function outdatedPlan(plan: ResourcePlan) {
    return (
      plan.labId !== labId || plan.sessionId !== sessionId || plan.configRevision !== configRevision
    );
  }
  const warningChanged = launchWarning && outdatedPlan(launchWarning.plan);
  function start(target: TargetRef) {
    return submitAction(target, "Starting…", () => api.start(target, sessionId, labId));
  }
  function run(target: TargetRef) {
    const opener = document.activeElement;
    const selection = labSelection.current;
    return submitAction(target, "Starting…", async () => {
      let timer: ReturnType<typeof setTimeout> | undefined;
      try {
        const estimate = await Promise.race([
          resources.plan(labId, target).catch(() => undefined),
          new Promise<undefined>((resolve) => {
            timer = setTimeout(resolve, 1200);
          }),
        ]);
        if (selection !== labSelection.current) return;
        if (
          sessionId !== latestDefinition.current.sessionId ||
          configRevision !== latestDefinition.current.configRevision ||
          (estimate && outdatedPlan(estimate))
        ) {
          setError("The launch configuration changed. Review the target and run it again.");
          return;
        }
        if (estimate?.status === "insufficient") {
          setLaunchWarnings((warnings) => [...warnings, { target, plan: estimate, opener }]);
        } else {
          await api.start(target, sessionId, labId);
        }
      } finally {
        clearTimeout(timer);
      }
    });
  }

  function stop(target: TargetRef, exact?: Activation) {
    const activation =
      exact ??
      currentActivations.find(
        (item) =>
          item.actor.kind === "ui" &&
          item.target.kind === target.kind &&
          item.target.id === target.id,
      );
    const entry =
      target.kind === "command" ? runtimeByInstance.get(instanceId(labId, target.id)) : undefined;
    const external =
      !activation && entry?.status === "running" && !entry.managed && !entry.cleanupPending;
    setStopReview({ target, activation, revision: configRevision, sessionId, labId, external });
  }
  function confirmStop(review: StopReview) {
    setStopReview(undefined);
    const { target, activation, external } = review;
    void submitAction(target, activation ? "Releasing…" : "Stopping…", async () => {
      if (activation) await api.stopActivation(activation.id, sessionId, labId);
      else await api.stop(target, sessionId, labId, external ? review.revision : undefined);
    });
  }
  async function removeProject(project: Project) {
    if (!confirm(`Delete ${project.name} and its services?`)) return;
    try {
      setConfig(await api.deleteProject(project.id, configRevision));
    } catch (cause) {
      showError(cause);
    }
  }

  async function removeGroup(group: Group) {
    if (!confirm(`Delete recipe ${group.name}?`)) return;
    try {
      setConfig(await api.deleteGroup(group.id, configRevision));
    } catch (cause) {
      showError(cause);
    }
  }

  return (
    <div className="app-shell">
      <aside className="sidebar">
        <Drawer
          name="Handy app"
          label={
            <span className="brand">
              <span className="brand-mark">H</span>
              <strong>handy</strong>
              <span className="brand-options" aria-hidden="true">
                •••
              </span>
            </span>
          }
        >
          <h2>Handy · v{appVersion}</h2>
          <p>
            Closing the window keeps services and enabled automation running. Reopen Handy from the
            app launcher, tray, or taskbar.
          </p>
          <div className="activation-row">
            <small>
              Quit stops managed services across all labs and exits after cleanup. Saved automation
              grants apply the next time Handy opens.
            </small>
            <button
              type="button"
              className="danger-text"
              onClick={() => void api.quit().catch(showError)}
            >
              Quit Handy
            </button>
          </div>
        </Drawer>{" "}
        <nav aria-label="Main navigation">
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
            onClick={() => {
              setBackView(undefined);
              setView("running");
            }}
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
        {!loading && (
          <div className="shell-utilities">
            {" "}
            <div className="mcp-controls">
              <div className="mcp-copy">
                {mcp.enabled && !mcp.fullAgentControlEnabled && (
                  <strong>
                    {mcp.definitionEditsEnabled
                      ? "Definition edits enabled"
                      : "Local automation enabled"}
                  </strong>
                )}
                {mcp.enabled && mcp.fullAgentControlEnabled && (
                  <small className="full-agent-status" role="status">
                    Full agent control active
                  </small>
                )}
                <small id="automation-access-help">
                  {mcp.enabled
                    ? "Access stays on across restarts. Disable access clears all automation grants."
                    : "Enable to allow access from the Handy CLI and MCP."}
                </small>
              </div>
              <div className="mcp-actions">
                <button
                  type="button"
                  aria-disabled={mcpBusy}
                  aria-describedby="automation-access-help"
                  onClick={async () => {
                    if (mcpBusy) return;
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
              </div>
            </div>
            <Drawer label="Automation settings">
              <h2>Agent access</h2>
              <p>
                {mcp.enabled
                  ? "Access stays on across restarts. Disable access to clear all grants."
                  : "Enable local automation to connect Handy CLI and MCP clients."}
              </p>

              {mcp.enabled && (
                <div className="activation-row">
                  <button
                    type="button"
                    role="switch"
                    aria-checked={mcp.definitionEditsEnabled === true}
                    disabled={mcp.fullAgentControlEnabled}
                    aria-disabled={mcpBusy || mcp.fullAgentControlEnabled}
                    onClick={async () => {
                      if (mcpBusy) return;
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
                  <small>
                    {mcp.fullAgentControlEnabled
                      ? "Included in full control. Turn it off to change the separate edit grant."
                      : mcp.definitionEditsEnabled
                        ? "Allowed across restarts"
                        : "Off"}
                  </small>
                </div>
              )}
              {mcp.enabled && (
                <>
                  <div className="activation-row">
                    <button
                      type="button"
                      role="switch"
                      aria-checked={mcp.fullAgentControlEnabled === true}
                      aria-describedby="full-agent-control-warning"
                      aria-disabled={mcpBusy}
                      onClick={async () => {
                        if (mcpBusy) return;
                        setMcpBusy(true);
                        try {
                          setMcp(await api.setFullAgentControl(!mcp.fullAgentControlEnabled));
                        } catch (cause) {
                          showError(cause);
                        } finally {
                          setMcpBusy(false);
                        }
                      }}
                    >
                      Full agent control
                      <span aria-hidden="true">
                        {" "}
                        · {mcp.fullAgentControlEnabled ? "ON" : "OFF"}
                      </span>
                    </button>
                    <small id="full-agent-control-warning">
                      All connected agents can run commands, edit or delete definitions, use local
                      paths, approve execution and changes, and apply reviewed cleanup. Full control
                      stays on across restarts and credential rotation until you turn it off or
                      choose Disable access.
                    </small>
                  </div>
                  <div className="activation-row">
                    <small id="automation-rotate-help">
                      Rotate access keeps your grants and replaces the credential. Agents must
                      reconnect.
                    </small>
                    <div className="mcp-actions">
                      {mcp.enabled && (
                        <button
                          type="button"
                          aria-disabled={mcpBusy}
                          aria-describedby="automation-rotate-help"
                          onClick={async () => {
                            if (mcpBusy) return;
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
                  </div>
                  <code className="connection-path">Connection file: {mcp.connectionFile}</code>
                </>
              )}
              <h3>Connections and checks</h3>
              <div className="mcp-actions">
                {" "}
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
            </Drawer>
          </div>
        )}{" "}
        <div className="sidebar-foot">
          <span className="status-dot" /> ON DEVICE <b>v{appVersion}</b>
        </div>
      </aside>

      <main className={view === "running" ? "console-workspace" : undefined}>
        {error && (
          <div className="error-banner" role="alert">
            <span>{error}</span>
            <button type="button" aria-label="Dismiss error" onClick={() => setError("")}>
              ×
            </button>
          </div>
        )}
        {!loading && (
          <section className="runtime-panel shell-activity" aria-label="Shared runtime activity">
            <div className="context-content">
              <div className="run-environment" role="group" aria-label="Run environment controls">
                <label className="lab-picker">
                  <span>Run environment</span>
                  <select
                    title={labs.find((lab) => lab.labId === labId)?.name ?? "Default lab"}
                    value={labId}
                    onChange={(event) => selectLab(event.target.value)}
                  >
                    {labs.length === 0 && <option value={DEFAULT_LAB_ID}>Default lab</option>}
                    {labs.map((lab) => (
                      <option key={lab.labId} value={lab.labId}>
                        {lab.name}
                      </option>
                    ))}
                  </select>
                </label>
                <button
                  className="lab-manage"
                  type="button"
                  aria-label="Manage run environments"
                  disabled={!sessionId}
                  onClick={() => setLabSettings(true)}
                >
                  Manage
                </button>
              </div>
              {view === "running" && backView && (
                <button type="button" onClick={() => setView(backView)}>
                  Back to service
                </button>
              )}
              <div className="runtime-overview">
                <span className="workspace-totals">
                  {runningCount} running ·{" "}
                  <span className={issues ? "danger-text" : ""}>
                    {issues} {issues === 1 ? "issue" : "issues"}
                  </span>
                </span>
                <Drawer
                  key={labId}
                  name={`Runtime activity · ${currentActivations.length} ${currentActivations.length === 1 ? "activation" : "activations"} · ${inProgress.length} in progress`}
                  label={
                    <>
                      Activity <span className="runtime-count">{currentActivations.length}</span>
                      <span aria-live="polite">
                        {operationsNeedingAttention > 0 && (
                          <strong>
                            {" · "}
                            {operationsNeedingAttention}{" "}
                            {operationsNeedingAttention === 1 ? "needs" : "need"} attention
                          </strong>
                        )}
                      </span>
                    </>
                  }
                >
                  <h2>Runtime activity</h2>
                  <small>
                    {labs.find((lab) => lab.labId === labId)?.name ?? labId} · {inProgress.length}{" "}
                    in progress
                  </small>
                  {currentActivations.length === 0 && operations.length === 0 && (
                    <p>No active runs or recent operations in this environment.</p>
                  )}
                  {currentActivations.map((activation) => {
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
                          <strong>{targetName ?? activation.target.id}</strong> · {activation.state}{" "}
                          · {activation.serviceIds.length}{" "}
                          {activation.serviceIds.length === 1 ? "service" : "services"}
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
                          type="button"
                          disabled={busy}
                          onClick={() => {
                            stop(activation.target, activation);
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
                              <ReadinessResults
                                results={operation.readiness}
                                config={config}
                                onLogs={(id) => {
                                  document
                                    .querySelector<HTMLDetailsElement>(".shell-disclosure[open]")
                                    ?.removeAttribute("open");
                                  setBackView(undefined);
                                  setSelectedLog(id);
                                  setLogSearch("");
                                  setView("running");
                                }}
                              />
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
                </Drawer>
              </div>
            </div>
          </section>
        )}
        {loading ? (
          <div className="loading">Loading Handy…</div>
        ) : view === "projects" ? (
          <ProjectsView
            memory={workspaceMemory}
            key={labId}
            labId={labId}
            config={config}
            runtime={runtimeByInstance}
            activations={activations}
            pendingAction={pendingAction}
            operations={operations}
            reuseFacts={reuseFacts}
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
              setLogSearch("");
              setBackView("projects");
              setSelectedLog(id);
              setView("running");
            }}
          />
        ) : view === "groups" ? (
          <GroupsView
            memory={workspaceMemory}
            key={labId}
            pendingTrust={pendingTrust}
            onPortableBindings={setPortableBindingService}
            onReviewTrust={setTrustReview}
            onBindings={setBindingServiceId}
            onVersions={(serviceId) => setVersionEditor({ serviceId })}
            onReadiness={setReadinessServiceId}
            onLogs={(id) => {
              setLogSearch("");
              setBackView("groups");
              setSelectedLog(id);
              setView("running");
            }}
            labId={labId}
            config={config}
            runtime={runtimeByInstance}
            activations={activations}
            pendingAction={pendingAction}
            operations={operations}
            reuseFacts={reuseFacts}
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
          <>
            {consoleLogs.error && (
              <div className="error-banner" role="alert">
                {consoleLogs.error}
              </div>
            )}
            <RunningView
              key={`${sessionId}:${labId}`}
              labId={labId}
              config={config}
              runtime={runtimeByInstance}
              activations={activations}
              pendingAction={pendingAction}
              operations={operations}
              reuseFacts={reuseFacts}
              logs={consoleLogs.entries}
              expired={consoleLogs.expired}
              labName={labs.find((lab) => lab.labId === labId)?.name}
              hasOlder={consoleLogs.hasOlder}
              loadingOlder={consoleLogs.loadingOlder}
              onLoadOlder={consoleLogs.loadOlder}
              olderError={consoleLogs.olderError}
              search={logSearch}
              onSearch={setLogSearch}
              selected={selectedLog}
              onSelect={setSelectedLog}
              onRun={run}
              onEstimate={setEstimatedTarget}
              onStop={stop}
              onClear={consoleLogs.clear}
            />
          </>
        )}
      </main>

      {stopReview && (
        <StopDialog
          review={stopReview}
          config={config}
          runtime={runtimeByInstance}
          activations={currentActivations}
          changed={
            sessionId !== stopReview.sessionId ||
            configRevision !== stopReview.revision ||
            labId !== stopReview.labId ||
            Boolean(pendingAction(stopReview.target))
          }
          labName={labs.find((lab) => lab.labId === labId)?.name ?? labId}
          onClose={() => setStopReview(undefined)}
          onConfirm={() => confirmStop(stopReview)}
        />
      )}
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
          key={actionKey(launchWarning.target)}
          returnFocus={launchWarning.opener}
          title="Launch may exceed available resources"
          subtitle={`Lab ${labId}`}
          onClose={dismissLaunchWarning}
        >
          <form className="decision-review" onSubmit={(event) => event.preventDefault()}>
            {warningChanged ? (
              <p role="alert">
                The launch configuration changed. Cancel and review the target before running it
                again.
              </p>
            ) : (
              <Estimate plan={launchWarning.plan} config={config} compact />
            )}
            <div className="modal-actions">
              <button type="button" onClick={dismissLaunchWarning}>
                Cancel
              </button>
              <button
                type="button"
                className="primary"
                onClick={() => {
                  dismissLaunchWarning();
                  setView("resources");
                }}
              >
                Adjust settings
              </button>
              <button
                type="button"
                className="danger-text"
                disabled={warningChanged}
                onClick={() => {
                  if (warningChanged) return;
                  const { target } = launchWarning;
                  dismissLaunchWarning();
                  void start(target);
                }}
              >
                Start anyway
              </button>
            </div>
          </form>
        </Modal>
      )}
    </div>
  );
}
