import { useEffect, useState } from "react";
import { Modal } from "../../components/ui";
import { formatBytes, formatCpu } from "../../lib/resources";
import { formatError } from "../../lib/runtime";
import type { Config, TargetRef } from "../../types";
import { resources } from "./api";
import type { Dimension, ResourcePlan } from "./types";
import "../workspace/review.css";

export const planLabels = {
  fits: "Estimated to fit",
  insufficient: "Resource shortfall",
  unknown: "Capacity is unknown",
};

const names = {
  cpu: "CPU",
  memory: "Memory",
  disk: "Storage",
  swap: "Swap",
  vram: "Dedicated VRAM",
};
const acquisitionLabels: Record<string, string> = {
  launch: "New launch",
  existing: "Already running · no additional demand",
  unresolved: "Pending or unconfirmed",
  observeRemote: "Remote observation · no local allocation",
};
export function formatCapacity(dimension: Dimension, amount: number | null | undefined) {
  return (dimension.dimension === "cpu" ? formatCpu : formatBytes)(amount);
}

export function Estimate({
  plan,
  config,
  compact = false,
  stale = false,
}: {
  plan: ResourcePlan;
  config: Config;
  compact?: boolean;
  stale?: boolean;
}) {
  return (
    <div className="estimate-summary" aria-live="polite">
      <strong className="estimate-status" data-status={plan.status}>
        {planLabels[plan.status]}
        {stale ? " · refresh for current data" : ""}
      </strong>
      <div className="estimate-metrics">
        {plan.dimensions.map((item) => (
          <div className="operation-row" key={`${item.dimension}:${item.deviceId ?? ""}`}>
            <strong>
              {names[item.dimension]} {item.deviceId}
            </strong>
            <small>
              {formatCapacity(item, item.additional)} additional ·{" "}
              {formatCapacity(item, item.usable)} usable
            </small>
            {item.shortfall != null && item.shortfall > 0 ? (
              <small>Short by {formatCapacity(item, item.shortfall)}</small>
            ) : (
              item.remaining != null && <small>{formatCapacity(item, item.remaining)} left</small>
            )}
          </div>
        ))}
      </div>
      {plan.blocker != null && <p role="status">Launch preflight: {plan.blocker.message}</p>}
      {plan.unresolvedServiceIds?.length > 0 && (
        <p>
          Pending or unconfirmed:{" "}
          {plan.unresolvedServiceIds.map((id) => config.commands[id]?.name ?? id).join(", ")}
        </p>
      )}
      {!compact &&
        plan.contributors.map((item) => (
          <div className="operation-row" key={item.instanceId}>
            <strong>{config.commands[item.serviceId]?.name ?? item.serviceId}</strong>
            <small>
              {acquisitionLabels[item.action] ?? item.action}{" "}
              {item.action === "launch" &&
                item.request &&
                `· ${formatCpu(item.request.cpuMillis)} CPU · ${formatBytes(item.request.memoryBytes)} memory`}
            </small>
          </div>
        ))}
      {plan.optionalUnknowns?.length ? (
        <small>
          Unmeasured:{" "}
          {plan.optionalUnknowns
            .map((item) => (item === "additionalDisk" ? "additional disk use" : item))
            .join(", ")}
        </small>
      ) : null}
    </div>
  );
}

export function LaunchEstimate({
  target,
  labId,
  config,
  configRevision,
  runtimeRevision,
  onClose,
}: {
  target: TargetRef;
  labId: string;
  config: Config;
  configRevision: number;
  runtimeRevision: number;
  onClose: () => void;
}) {
  const [plan, setPlan] = useState<ResourcePlan>();
  const [error, setError] = useState("");
  const [refresh, setRefresh] = useState(0);
  const { id, kind } = target;
  useEffect(() => {
    let disposed = false;
    setError("");
    void resources.plan(labId, { id, kind }).then(
      (result) => {
        if (!disposed) setPlan(result);
      },
      (cause: unknown) => {
        if (!disposed) setError(formatError(cause));
      },
    );
    return () => {
      disposed = true;
    };
  }, [labId, id, kind, refresh]);
  const name =
    (kind === "command"
      ? config.commands[id]
      : kind === "group"
        ? config.groups[id]
        : config.projects[id]
    )?.name ?? id;
  return (
    <Modal title="Launch estimate" subtitle={`${name} · Lab ${labId}`} onClose={onClose}>
      <form
        className="decision-review"
        onSubmit={(event) => {
          event.preventDefault();
          setRefresh((count) => count + 1);
        }}
      >
        {error && <p role="alert">{error}</p>}
        {!error && !plan && <p role="status">Estimating additional demand…</p>}
        {plan && (
          <Estimate
            plan={plan}
            config={config}
            compact
            stale={
              plan.configRevision !== configRevision || plan.runtimeRevision !== runtimeRevision
            }
          />
        )}
        <div className="modal-actions">
          <button type="button" onClick={onClose}>
            Close
          </button>
          <button type="submit">Refresh estimate</button>
        </div>
      </form>
    </Modal>
  );
}
