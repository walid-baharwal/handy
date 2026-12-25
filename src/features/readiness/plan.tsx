import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { Modal } from "../../components/ui";
import { formatError } from "../../lib/runtime";
import type { Config, Group } from "../../types";
import type { GraphPlan, PlannedAcquisition, ReadinessNodeResult } from "./types";

const acquisitionLabels: Record<PlannedAcquisition["action"], string> = {
  launch: "Launch a new generation",
  checkStatus: "Status unknown · check the service before running",
  checkExisting: "Check the existing instance for reuse",
  waitForAdmission: "Wait for an earlier admission",
  observeRemote: "Observe the approved remote endpoint",
  cleanupRequired: "Release outstanding cleanup before launching",
};

export function LaunchPlan({
  recipe,
  config,
  labId,
  onClose,
}: {
  recipe: Group;
  config: Config;
  labId: string;
  onClose: () => void;
}) {
  const [plan, setPlan] = useState<GraphPlan>();
  const [error, setError] = useState("");
  useEffect(() => {
    let disposed = false;
    void invoke<GraphPlan>("preview_launch_plan", {
      labId,
      target: { kind: "group", id: recipe.id },
    }).then(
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
  }, [recipe.id, labId]);

  const serviceName = (id: string) => config.commands[id]?.name ?? id;
  const acquisitions = new Map(plan?.acquisitions?.map((item) => [item.serviceId, item] as const));
  return (
    <Modal
      title="Recipe launch plan"
      subtitle={`${recipe.name} · Lab ${labId}`}
      onClose={onClose}
      wide
    >
      <form className="service-editor decision-review" onSubmit={(event) => event.preventDefault()}>
        {error && (
          <div className="error-banner" role="alert">
            <span>{error}</span>
          </div>
        )}
        {!plan && !error && <p role="status">Resolving dependencies…</p>}
        {plan && (
          <div className="review-columns">
            <section className="review-section" aria-labelledby="plan-acquisition-order">
              <h3 id="plan-acquisition-order">Acquisition order</h3>
              <ol>
                {plan.startOrder.map((id) => {
                  const node = plan.nodes[id];
                  const acquisition = acquisitions.get(id);
                  return (
                    <li key={id} className="operation-row">
                      <strong>{serviceName(id)}</strong>
                      {node && (
                        <small>
                          {node.kind} · instance {node.instanceId}
                        </small>
                      )}
                      {acquisition && <small>{acquisitionLabels[acquisition.action]}</small>}
                      {acquisition?.current && (
                        <small>Current generation {acquisition.current.generationId}</small>
                      )}
                      {plan.edges
                        .filter((edge) => edge.serviceId === id)
                        .map((edge) => (
                          <small key={edge.prerequisite}>
                            Waits for {serviceName(edge.prerequisite)} · {edge.condition}
                          </small>
                        ))}
                    </li>
                  );
                })}
              </ol>
            </section>
            <section className="review-section" aria-labelledby="plan-release-order">
              <h3 id="plan-release-order">Release order</h3>
              <ol>
                {plan.releaseOrder.map((id) => (
                  <li key={id}>{serviceName(id)}</li>
                ))}
              </ol>
            </section>
          </div>
        )}
        <div className="modal-actions">
          <button type="button" onClick={onClose}>
            Close
          </button>
        </div>
      </form>
    </Modal>
  );
}

export function ReadinessResults({
  results,
  onLogs,
  config,
}: {
  results: ReadinessNodeResult[];
  onLogs?: (id: string) => void;
  config: Config;
}) {
  const firstFailed = results.find((result) => result.phase === "failed");
  const name = (id: string) => config.commands[id]?.name ?? id;
  return (
    <details className="operation-history" open={Boolean(firstFailed)}>
      <summary>
        {firstFailed
          ? `First failed dependency · ${name(firstFailed.serviceId)}`
          : "Dependency readiness"}
      </summary>
      {results.map((result) => (
        <div className="operation-row" key={result.instanceId}>
          <strong>
            {name(result.serviceId)} · {result.phase}
          </strong>
          <small>
            {result.elapsedMs} ms · instance {result.instanceId}
          </small>
          {result.cause && (
            <small>
              {result.cause.code}
              {result.cause.prerequisite
                ? ` · prerequisite ${name(result.cause.prerequisite)}`
                : ""}
            </small>
          )}
          {onLogs && (result.phase === "failed" || result.phase === "blocked") && (
            <div>
              <button onClick={() => onLogs(result.cause?.prerequisite || result.serviceId)}>
                View logs for {name(result.cause?.prerequisite || result.serviceId)}
              </button>
              <small>Check the dependency before retrying this launch.</small>
            </div>
          )}
          {result.evidence && (
            <>
              <small>Generation {result.evidence.generationId}</small>
              {result.evidence.worktreeRevision && (
                <small>Worktree revision {result.evidence.worktreeRevision}</small>
              )}
              {result.evidence.imageId && <small>Image {result.evidence.imageId}</small>}
            </>
          )}
        </div>
      ))}
    </details>
  );
}
