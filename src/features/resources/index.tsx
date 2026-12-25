import { useEffect, useState } from "react";
import { Modal, PageHeader } from "../../components/ui";
import { formatBytes, formatCpu } from "../../lib/resources";
import { formatError } from "../../lib/runtime";
import type { Config, RuntimeEntry, TargetRef } from "../../types";
import { resources } from "./api";
import { Estimate, formatCapacity } from "./plan";
import { ReserveEditor, ServiceBudgetEditor } from "./policy";
import type {
  Dimension,
  HostSample,
  ManagedUsage,
  Policy,
  PolicyChange,
  PolicyPreview,
  Reserve,
  ResourcePlan,
  ResourceStatus,
  ServicePolicy,
  StorageInventory,
  ScopedSetting,
} from "./types";
import "./resources.css";

function sampleAge(timestamp?: number | null) {
  if (!timestamp || timestamp > Date.now()) return "Sample age unknown";
  const seconds = Math.floor((Date.now() - timestamp) / 1000);
  return `${new Date(timestamp).toLocaleTimeString()} · ${seconds}s ago${seconds > 15 ? " · Stale" : ""}`;
}

const dimensions = {
  cpu: "CPU",
  memory: "Memory",
  disk: "Profile storage",
  swap: "Swap",
  vram: "Dedicated VRAM",
};
const limitNames = {
  unsupported: "Unsupported",
  restartRequired: "Restart required",
  applied: "Applied",
  requested: "Requested for next launch",
  advisory: "Advisory",
};
function settingLabel(setting: ScopedSetting | null) {
  if (!setting) return "Inherited";
  const { request, limits } = setting;
  return `${formatCpu(request.cpuMillis)} CPU · ${formatBytes(request.memoryBytes)} memory · ${formatBytes(request.diskBytes)} disk${request.gpu ? ` · ${formatBytes(request.gpu.vramBytes)} VRAM on ${request.gpu.deviceId}` : ""}${limits ? ` · limits ${formatCpu(limits.cpuMillis)} CPU / ${formatBytes(limits.memoryBytes)} memory` : ""}`;
}
function availableMetric(host: HostSample, { dimension, deviceId }: Dimension) {
  if (dimension === "vram")
    return host.gpus.find((gpu) => gpu.deviceId === deviceId)?.vramAvailable;
  return {
    cpu: host.cpuAvailable,
    memory: host.memoryAvailable,
    disk: host.diskAvailable,
    swap: host.swapAvailable,
  }[dimension];
}
const profiles = { balanced: "Balanced", service: "Service default", lab: "Lab override" };

export function ResourcesView({
  labId,
  config,
  configRevision,
  runtimeRevision,
  runtime,
}: {
  labId: string;
  config: Config;
  configRevision: number;
  runtimeRevision: number;
  runtime: ReadonlyMap<string, RuntimeEntry>;
}) {
  const [status, setStatus] = useState<ResourceStatus>();
  const [usage, setUsage] = useState<ManagedUsage[]>([]);
  const [policy, setPolicy] = useState<Policy>();
  const [storage, setStorage] = useState<StorageInventory>();
  const [storageBusy, setStorageBusy] = useState(false);
  const [engineServiceId, setEngineServiceId] = useState("");
  const [sampleError, setSampleError] = useState("");
  const [error, setError] = useState("");
  const [refresh, setRefresh] = useState(0);
  const [policyRefresh, setPolicyRefresh] = useState(0);
  const [edit, setEdit] = useState<ServicePolicy | "reserve">();
  const [draft, setDraft] = useState<PolicyChange[]>([]);
  const [reserve, setReserve] = useState<Reserve>();
  const [base, setBase] = useState<Policy>();
  const [review, setReview] = useState<{
    preview: PolicyPreview;
    requestId: string;
    attempted: boolean;
  }>();
  const [busy, setBusy] = useState(false);
  const [selected, setSelected] = useState("");
  const [serviceFilter, setServiceFilter] = useState("");
  const [plan, setPlan] = useState<ResourcePlan>();
  const [planBusy, setPlanBusy] = useState(false);
  const stale =
    base &&
    policy &&
    (base.sessionId !== policy.sessionId ||
      base.policyRevision !== policy.policyRevision ||
      base.configRevision !== configRevision);
  // An unrelated policy change can be reviewed without retyping staged requests.
  // Never transfer a draft to a different session or a changed service definition.
  const canRefreshDraft =
    policy &&
    base &&
    policy.sessionId === base.sessionId &&
    policy.configRevision === configRevision &&
    base.configRevision === configRevision &&
    draft.every((change) =>
      policy.services.some((service) => service.serviceId === change.serviceId),
    );
  const name = (id: string) => config.commands[id]?.name ?? id;
  const query = serviceFilter.trim().toLowerCase();
  const visibleServices = policy?.services.filter(({ serviceId }) =>
    name(serviceId).toLowerCase().includes(query),
  );
  const hiddenChanges = draft.filter(
    (change) => !name(change.serviceId).toLowerCase().includes(query),
  ).length;
  const stagedCount = draft.length + Number(Boolean(reserve));

  useEffect(() => {
    let disposed = false;
    let pending = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    async function sample() {
      clearTimeout(timer);
      if (disposed || document.hidden || pending) return;
      pending = true;
      const [host, managed] = await Promise.allSettled([
        resources.status(labId),
        resources.usage(labId),
      ]);
      pending = false;
      if (disposed) return;
      setStatus(host.status === "fulfilled" ? host.value : undefined);
      setUsage(managed.status === "fulfilled" ? managed.value.entries : []);
      setSampleError(
        [host, managed]
          .flatMap((result) => (result.status === "rejected" ? [formatError(result.reason)] : []))
          .join(" · "),
      );
      if (!document.hidden) timer = setTimeout(() => void sample(), 5000);
    }
    function visibility() {
      clearTimeout(timer);
      if (!document.hidden) void sample();
    }
    document.addEventListener("visibilitychange", visibility);
    void sample();
    return () => {
      disposed = true;
      clearTimeout(timer);
      document.removeEventListener("visibilitychange", visibility);
    };
  }, [labId, refresh]);

  useEffect(() => {
    let disposed = false;
    void resources.policy(labId).then(
      (value) => {
        if (!disposed) setPolicy(value);
      },
      (cause: unknown) => {
        if (!disposed) setError(formatError(cause));
      },
    );
    return () => {
      disposed = true;
    };
  }, [labId, configRevision, policyRefresh, status?.policyRevision, status?.host.sampledAt]);

  function discard() {
    setDraft([]);
    setReserve(undefined);
    setBase(undefined);
    setReview(undefined);
  }

  async function preview() {
    if (!base || stale || busy) return;
    setBusy(true);
    setError("");
    try {
      const preview = await resources.preview({
        labId,
        expectedConfigRevision: base.configRevision,
        expectedPolicyRevision: base.policyRevision,
        changes: draft,
        reserve,
      });
      setReview({ preview, requestId: crypto.randomUUID(), attempted: false });
    } catch (cause) {
      setError(formatError(cause));
    } finally {
      setBusy(false);
    }
  }

  async function apply(event: React.FormEvent) {
    event.preventDefault();
    if (!review || busy || (stale && !review.attempted)) return;
    const { preview, requestId } = review;
    setBusy(true);
    setError("");
    setReview({ ...review, attempted: true });
    try {
      await resources.apply({
        previewId: preview.previewId,
        expectedSessionId: preview.sessionId,
        expectedConfigRevision: preview.configRevision,
        expectedPolicyRevision: preview.policyRevision,
        requestId,
      });
      discard();
      setPolicyRefresh((count) => count + 1);
      setRefresh((count) => count + 1);
      setPlan(undefined);
    } catch (cause) {
      setError(formatError(cause));
    } finally {
      setBusy(false);
    }
  }

  async function estimate(event: React.FormEvent) {
    event.preventDefault();
    if (!selected || planBusy) return;
    const [kind, ...id] = selected.split(":");
    if (kind !== "group" && kind !== "project" && kind !== "command") return;
    const target: TargetRef = { kind, id: id.join(":") };
    setPlanBusy(true);
    setError("");
    try {
      setPlan(await resources.plan(labId, target));
    } catch (cause) {
      setPlan(undefined);
      setError(formatError(cause));
    } finally {
      setPlanBusy(false);
    }
  }
  async function loadStorage() {
    setStorageBusy(true);
    setError("");
    try {
      setStorage(await resources.storage(labId, engineServiceId || undefined));
    } catch (cause) {
      setError(formatError(cause));
    } finally {
      setStorageBusy(false);
    }
  }

  return (
    <section className="page workspace-page resources-page">
      <PageHeader
        title="Resources"
        action={
          <button
            type="button"
            onClick={() => {
              setRefresh((n) => n + 1);
              setPolicyRefresh((n) => n + 1);
            }}
          >
            Refresh
          </button>
        }
      />
      {sampleError && <p role="status">{sampleError}</p>}
      {error && !review && (
        <div className="error-banner" role="alert">
          <span>{error}</span>
        </div>
      )}
      <div className="resource-overview">
        <section className="resource-section" aria-label="Host availability">
          <div className="resource-section-head">
            <div>
              <h2>Host availability</h2>
              {status && (
                <small>
                  Sampled {sampleAge(status.host.sampledAt)}
                  {status.host.cpuEstimate ? " · CPU estimated" : ""}
                </small>
              )}
            </div>
            <button type="button" disabled={!policy} onClick={() => setEdit("reserve")}>
              Edit reserve
            </button>
          </div>
          {!status && <p role="status">Host measurements unavailable.</p>}
          <div className="resource-metrics">
            {status?.dimensions.map((item) => {
              const metric = availableMetric(status.host, item);
              return (
                <div key={`${item.dimension}:${item.deviceId ?? ""}`} className="resource-detail">
                  <strong>
                    {dimensions[item.dimension]} {item.deviceId}
                  </strong>
                  {item.usable != null && (
                    <b className="usable-capacity">{formatCapacity(item, item.usable)} usable</b>
                  )}
                  <small>
                    {item.available == null
                      ? "Available capacity unknown"
                      : formatCapacity(item, item.available) + " available"}{" "}
                    · {formatCapacity(item, item.reserve)} reserved
                    {item.usable == null && " · Usable capacity unknown"}
                  </small>
                  <small>
                    {formatCapacity(item, item.total)} total · {metric?.reason ?? metric?.source}
                  </small>
                </div>
              );
            })}
          </div>
          {status && (
            <div className="resource-detail resource-observations">
              <small>
                Processes: {status.host.processCount.value ?? "Unavailable"} ·{" "}
                {status.host.processCount.reason || status.host.processCount.source}
              </small>
              {status.host.gpuStatus.value === 0 && <small>No GPU detected.</small>}
              {status.host.gpuStatus.reason && <small>GPU: {status.host.gpuStatus.reason}</small>}
            </div>
          )}
        </section>
        <section className="resource-section" aria-label="Estimate a launch">
          <div className="resource-section-head">
            <div>
              <h2>Estimate a launch</h2>
              <small>Check extra demand without starting anything.</small>
            </div>
          </div>
          <form className="resource-control-row" onSubmit={estimate}>
            <label>
              Launch target
              <select
                value={selected}
                disabled={planBusy}
                onChange={(event) => {
                  setSelected(event.target.value);
                  setPlan(undefined);
                }}
              >
                <option value="">Choose a target</option>
                <optgroup label="Recipes">
                  {Object.values(config.groups).map((item) => (
                    <option key={item.id} value={`group:${item.id}`}>
                      {item.name}
                    </option>
                  ))}
                </optgroup>
                <optgroup label="Stacks">
                  {Object.values(config.projects).map((item) => (
                    <option key={item.id} value={`project:${item.id}`}>
                      {item.name}
                    </option>
                  ))}
                </optgroup>
                <optgroup label="Services">
                  {Object.values(config.commands).map((item) => (
                    <option key={item.id} value={`command:${item.id}`}>
                      {item.name}
                    </option>
                  ))}
                </optgroup>
              </select>
            </label>
            <button type="submit" disabled={!selected || planBusy}>
              {planBusy ? "Estimating…" : "Estimate launch"}
            </button>
          </form>
          {plan && (
            <Estimate
              plan={plan}
              config={config}
              stale={
                plan.configRevision !== configRevision ||
                plan.runtimeRevision !== runtimeRevision ||
                plan.policyRevision !== policy?.policyRevision
              }
            />
          )}
        </section>
      </div>
      <section className="resource-section" aria-label="Storage inventory">
        <div className="resource-storage">
          <div className="resource-section-head">
            <h2>Storage</h2>
          </div>
          <div className="resource-control-row">
            <label>
              Optional approved Docker engine
              <select
                value={engineServiceId}
                disabled={storageBusy}
                onChange={(event) => {
                  setEngineServiceId(event.target.value);
                  setStorage(undefined);
                }}
              >
                <option value="">Profile filesystem only</option>
                {Object.values(config.commands).map((command) => (
                  <option key={command.id} value={command.id}>
                    {command.name}
                  </option>
                ))}
              </select>
            </label>
            <button type="button" disabled={storageBusy} onClick={() => void loadStorage()}>
              {storageBusy ? "Inspecting…" : "Inspect storage"}
            </button>
          </div>
        </div>
        {storage && (
          <>
            <small>
              {storage.filesystemScope} · {formatBytes(storage.availableBytes)} free{" "}
              {storage.availableReason}
            </small>
            <p>These categories can overlap. Shared and unverified resources are retained.</p>
            {storage.engineScope && (
              <small>Docker storage is a daemon-wide estimate for the approved local engine.</small>
            )}
            <div className="resource-metrics">
              {storage.categories.map((item) => (
                <div className="resource-detail" key={item.id}>
                  <strong>
                    {item.id} · {formatBytes(item.bytes)}
                  </strong>
                  <small>
                    {item.measurement} · {item.retention} · {item.reason}
                  </small>
                </div>
              ))}
            </div>
          </>
        )}
      </section>
      <section className="resource-section" aria-label="Service resource settings">
        <div className="resource-section-head">
          <div>
            <h2>Service resources</h2>
            <small>Usage and peaks are for the current generation.</small>
          </div>
          {!!policy?.services.length && (
            <input
              type="search"
              aria-label="Filter services"
              value={serviceFilter}
              onChange={(event) => setServiceFilter(event.target.value)}
              placeholder={`Filter services (${policy.services.length})`}
            />
          )}
        </div>
        {stagedCount > 0 && (
          <div className="resource-batch">
            <strong>
              {stagedCount} staged {stagedCount === 1 ? "change" : "changes"}
              {hiddenChanges > 0 ? ` · ${hiddenChanges} hidden by filter` : ""}
            </strong>
            {stale && (
              <small role="status">
                {canRefreshDraft
                  ? "Resource policy changed. Keep the draft and review its impact again."
                  : "Definitions or session changed. Discard this batch and review the current policy."}
              </small>
            )}
            {stale && canRefreshDraft && (
              <button
                type="button"
                disabled={busy || !!review}
                onClick={() => {
                  setBase(policy);
                  setError("");
                }}
              >
                Review against latest policy
              </button>
            )}
            <button type="button" onClick={discard}>
              Discard batch
            </button>
            <button
              type="button"
              className="primary"
              disabled={busy || stale}
              onClick={() => void preview()}
            >
              Preview batch ({stagedCount})
            </button>
          </div>
        )}
        {!!policy?.services.length && visibleServices?.length === 0 && (
          <p className="resource-empty">No services match this filter.</p>
        )}
        {policy?.services.length === 0 && (
          <p className="resource-empty">No service resources to configure in this lab.</p>
        )}
        {visibleServices?.map((service) => {
          const observed = usage.find((item) => item.serviceId === service.serviceId);
          const current = observed && runtime.get(observed.instanceId);
          const measured =
            current?.generationId && current.generationId === observed?.generationId
              ? observed
              : undefined;
          return (
            <div className="resource-detail resource-service" key={service.serviceId}>
              <div>
                <strong>{name(service.serviceId)}</strong>
                <small>{profiles[service.source]}</small>
              </div>
              <div>
                <small>
                  Request · {formatCpu(service.request.cpuMillis)} CPU ·{" "}
                  {formatBytes(service.request.memoryBytes)} memory
                </small>
                <small>
                  Additional disk {formatBytes(service.request.diskBytes)}
                  {service.request.gpu &&
                    ` · ${formatBytes(service.request.gpu.vramBytes)} VRAM on ${service.request.gpu.deviceId}`}
                </small>
                {service.limits && (
                  <small>
                    Requested limits {formatCpu(service.limits.cpuMillis)} CPU ·{" "}
                    {formatBytes(service.limits.memoryBytes)} memory ·{" "}
                    {limitNames[service.limitState]}
                  </small>
                )}
                {service.appliedLimits && (
                  <small>
                    Applied limits {formatCpu(service.appliedLimits.cpuMillis)} CPU ·{" "}
                    {formatBytes(service.appliedLimits.memoryBytes)} memory
                  </small>
                )}
              </div>
              <div>
                {measured && (
                  <small>
                    {measured.coverage} · CPU {formatCpu(measured.cpuMillicores)} (peak{" "}
                    {formatCpu(measured.peakCpuMillicores)}) · Memory{" "}
                    {formatBytes(measured.memoryBytes)} (peak{" "}
                    {formatBytes(measured.peakMemoryBytes)}){" "}
                    {measured.sampledAt ? `· ${sampleAge(measured.sampledAt)}` : ""}
                    {measured.unavailableReason && ` · ${measured.unavailableReason}`}
                  </small>
                )}
                {!measured && <small>No verified usage sample for this generation.</small>}
              </div>
              <button type="button" onClick={() => setEdit(service)}>
                Edit resources
              </button>
            </div>
          );
        })}
      </section>
      {edit &&
        policy &&
        (edit === "reserve" ? (
          <ReserveEditor
            reserve={reserve ?? policy.reserve}
            onClose={() => setEdit(undefined)}
            onStage={(value) => {
              setBase(base ?? policy);
              setReserve(value);
              setEdit(undefined);
            }}
          />
        ) : (
          <ServiceBudgetEditor
            service={edit}
            staged={draft.filter((change) => change.serviceId === edit.serviceId).slice(-1)[0]}
            name={name(edit.serviceId)}
            devices={status?.host.gpus.map((gpu) => ({ id: gpu.deviceId, name: gpu.name })) ?? []}
            onClose={() => setEdit(undefined)}
            onStage={(change) => {
              setBase(base ?? policy);
              setDraft((items) => [
                ...items.filter(
                  (item) => item.serviceId !== change.serviceId || item.scope !== change.scope,
                ),
                change,
              ]);
              setEdit(undefined);
            }}
          />
        ))}
      {review && (
        <Modal
          title="Review resource policy"
          subtitle={`Lab ${labId} · policy revision ${review.preview.policyRevision}`}
          onClose={() => {
            if (!busy) setReview(undefined);
          }}
        >
          <form onSubmit={apply}>
            {error && <p role="alert">{error}</p>}
            {stale && <p role="status">The policy or definitions changed.</p>}
            {review.preview.changes.map((change) => (
              <div className="resource-detail" key={`${change.serviceId}:${change.scope}`}>
                <strong>
                  {name(change.serviceId)} ·{" "}
                  {change.scope === "lab" ? "Lab override" : "Service default"}
                </strong>
                <small>Before: {settingLabel(change.before)}</small>
                <small>After: {settingLabel(change.after)}</small>
              </div>
            ))}
            {reserve && (
              <div className="resource-detail">
                <strong>System reserve</strong>
                <small>
                  Before: {review.preview.reserveBefore.cpuPercent}% CPU ·{" "}
                  {review.preview.reserveBefore.memoryPercent}% memory ·{" "}
                  {formatBytes(review.preview.reserveBefore.diskBytes)} disk
                </small>
                <small>
                  After: {review.preview.reserveAfter.cpuPercent}% CPU ·{" "}
                  {review.preview.reserveAfter.memoryPercent}% memory ·{" "}
                  {formatBytes(review.preview.reserveAfter.diskBytes)} disk
                </small>
              </div>
            )}
            <div className="modal-actions">
              <button type="button" disabled={busy} onClick={() => setReview(undefined)}>
                Back to batch
              </button>
              <button
                type="submit"
                className="primary"
                disabled={busy || (stale && !review.attempted)}
              >
                {busy ? "Saving…" : review.attempted ? "Retry save" : "Apply batch"}
              </button>
            </div>
          </form>
        </Modal>
      )}
    </section>
  );
}
