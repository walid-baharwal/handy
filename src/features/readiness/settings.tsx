import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { CancelButton, Modal } from "../../components/ui";
import { formatError } from "../../lib/runtime";
import type { Config, DefinitionPreview, HandyCommand } from "../../types";
import { DefinitionReview, EditConflict, useDefinitionReview } from "../definitions/review";
import type { EndpointView } from "../execution/types";
import type { DependencyCondition, ReadinessPolicy, ReadinessProbe } from "./types";

interface StoredReadiness {
  policy: ReadinessPolicy;
  configRevision: number;
}

const conditions: DependencyCondition[] = ["started", "ready", "completed"];
const conditionLabels: Record<DependencyCondition, string> = {
  started: "Started · launch acknowledged",
  ready: "Ready · probe passed",
  completed: "Completed · one-shot succeeded",
};

export function ReadinessSettings(props: {
  command: HandyCommand;
  config: Config;
  configRevision: number;
  sessionId: string;
  onClose: () => void;
}) {
  const { command, onClose } = props;
  const [stored, setStored] = useState<StoredReadiness>();
  const [endpoints, setEndpoints] = useState<EndpointView[]>([]);
  const [attempt, retry] = useState(0);
  const [error, setError] = useState("");
  useEffect(() => {
    let disposed = false;
    void Promise.all([
      invoke<StoredReadiness>("get_readiness_settings", { serviceId: command.id }),
      invoke<EndpointView[]>("list_approved_endpoints"),
    ]).then(
      ([settings, approvals]) => {
        if (disposed) return;
        setStored(settings);
        setEndpoints(approvals);
      },
      (cause: unknown) => {
        if (!disposed) setError(formatError(cause));
      },
    );
    return () => {
      disposed = true;
    };
  }, [command.id, attempt]);

  if (stored) return <ReadinessForm {...props} stored={stored} endpoints={endpoints} />;
  return (
    <Modal title="Service readiness" subtitle={command.name} onClose={onClose}>
      <form className="service-editor">
        {error ? (
          <p role="alert">
            {error}{" "}
            <button
              type="button"
              onClick={() => {
                setError("");
                retry(attempt + 1);
              }}
            >
              Retry
            </button>
          </p>
        ) : (
          <p role="status">Loading readiness settings…</p>
        )}
      </form>
    </Modal>
  );
}

function ReadinessForm({
  command,
  config,
  configRevision,
  sessionId,
  onClose,
  stored,
  endpoints,
}: {
  command: HandyCommand;
  config: Config;
  configRevision: number;
  sessionId: string;
  onClose: () => void;
  stored: StoredReadiness;
  endpoints: EndpointView[];
}) {
  const [policy, setPolicy] = useState(stored.policy);
  const choices = Object.values(config.commands).filter((service) => service.id !== command.id);
  const flow = useDefinitionReview(
    { initialRevision: stored.configRevision, configRevision, sessionId, onApplied: onClose },
    (draft: ReadinessPolicy, expectedConfigRevision) =>
      invoke<DefinitionPreview>("preview_readiness_settings", {
        serviceId: command.id,
        policy: draft,
        expectedConfigRevision,
      }),
    JSON.stringify(policy),
  );

  function selectProbe(kind: string) {
    if (kind === "tcp") setPolicy({ ...policy, probe: { kind, host: "127.0.0.1", port: 0 } });
    else if (kind === "http" || kind === "remote")
      setPolicy({ ...policy, probe: { kind, endpointId: "" } });
    else if (kind === "command") setPolicy({ ...policy, probe: { kind } });
    else setPolicy({ ...policy, probe: null });
  }

  function updateProbe(probe: ReadinessProbe) {
    setPolicy({ ...policy, probe });
  }

  return (
    <Modal
      title="Service readiness"
      subtitle={command.name}
      dirty={JSON.stringify(policy) !== JSON.stringify(stored.policy)}
      busy={flow.applying}
      onClose={() => {
        if (!flow.applying) onClose();
      }}
      wide
    >
      {flow.review ? (
        <DefinitionReview
          review={flow.review}
          stale={flow.stale}
          applying={flow.applying}
          error={flow.error}
          onBack={flow.back}
          onApply={flow.apply}
        />
      ) : (
        <form
          className="service-editor"
          onSubmit={(event) => {
            event.preventDefault();
            void flow.preview(policy);
          }}
        >
          {flow.stale && (
            <EditConflict revision={configRevision} onReviewLatest={flow.useLatestRevision} />
          )}
          {flow.error && (
            <div className="error-banner" role="alert">
              <span>{flow.error}</span>
            </div>
          )}
          <div className="form-section-head">
            <div>
              <strong>Dependencies</strong>
              <small>Prerequisites for this service</small>
            </div>
          </div>
          {choices.length ? (
            <div className="dependency-fields">
              {choices.map((service) => {
                const dependency = policy.dependencies.find(
                  (edge) => edge.serviceId === service.id,
                );
                return (
                  <label key={service.id}>
                    {service.name}
                    <select
                      value={dependency?.condition ?? ""}
                      onChange={(event) => {
                        const condition = conditions.find(
                          (choice) => choice === event.target.value,
                        );
                        const dependencies = policy.dependencies.filter(
                          (edge) => edge.serviceId !== service.id,
                        );
                        if (condition) dependencies.push({ serviceId: service.id, condition });
                        setPolicy({ ...policy, dependencies });
                      }}
                    >
                      <option value="">No dependency</option>
                      {conditions.map((condition) => (
                        <option key={condition} value={condition}>
                          {conditionLabels[condition]}
                        </option>
                      ))}
                    </select>
                  </label>
                );
              })}
            </div>
          ) : (
            <small>No other services are available as prerequisites.</small>
          )}
          <button
            type="button"
            role="switch"
            aria-checked={policy.oneShot}
            onClick={() => setPolicy({ ...policy, oneShot: !policy.oneShot })}
          >
            One-shot task · {policy.oneShot ? "On" : "Off"}
          </button>
          {policy.oneShot && (
            <small>
              A one-shot task must exit successfully before a Completed dependency can proceed.
            </small>
          )}
          <label>
            Readiness probe
            <select
              value={policy.probe?.kind ?? ""}
              onChange={(event) => selectProbe(event.target.value)}
            >
              <option value="">Launch acknowledgement</option>
              <option value="tcp">TCP connect</option>
              <option value="http">Approved HTTP endpoint</option>
              <option value="command">Approved status command</option>
              <option value="remote">Remote endpoint observation</option>
            </select>
          </label>
          {policy.probe?.kind === "tcp" && (
            <small>
              In an isolated lab, declare the service’s TCP port in Bindings under Lab process
              resources. If exactly one TCP port is allocated, Handy can use it even when the
              assigned port differs from the configured probe port.
            </small>
          )}
          {(policy.probe?.kind === "http" || policy.probe?.kind === "remote") &&
            endpoints.length === 0 && (
              <small>
                Approve an endpoint under Remote dependencies before selecting this probe.
              </small>
            )}
          {policy.probe?.kind === "tcp" && (
            <div className="split-fields">
              <label>
                IP address
                <input
                  required
                  value={policy.probe.host}
                  onChange={(event) => {
                    if (policy.probe?.kind === "tcp")
                      updateProbe({ ...policy.probe, host: event.target.value });
                  }}
                />
              </label>
              <label>
                Probe port
                <input
                  type="number"
                  min="1"
                  max="65535"
                  required
                  value={policy.probe.port || ""}
                  onChange={(event) => {
                    if (policy.probe?.kind === "tcp")
                      updateProbe({ ...policy.probe, port: Number(event.target.value) });
                  }}
                />
              </label>
            </div>
          )}
          {(policy.probe?.kind === "http" || policy.probe?.kind === "remote") && (
            <label>
              Approved endpoint
              <select
                required
                value={policy.probe.endpointId}
                onChange={(event) => {
                  if (policy.probe?.kind === "http" || policy.probe?.kind === "remote") {
                    updateProbe({ ...policy.probe, endpointId: event.target.value });
                  }
                }}
              >
                <option value="">Select endpoint</option>
                {endpoints.map((endpoint) => (
                  <option value={endpoint.id} key={endpoint.id}>
                    {endpoint.name}
                  </option>
                ))}
              </select>
            </label>
          )}
          {policy.probe && (
            <div className="split-fields">
              {(
                [
                  ["deadlineMs", "Readiness deadline in milliseconds"],
                  ["attemptMs", "Attempt limit in milliseconds"],
                  ["intervalMs", "Retry interval in milliseconds"],
                ] as const
              ).map(([key, label]) => (
                <label key={key}>
                  {label}
                  <input
                    required
                    type="number"
                    min="1"
                    max={key === "deadlineMs" ? 300000 : policy.timing.deadlineMs || 300000}
                    value={policy.timing[key] || ""}
                    onChange={(event) =>
                      setPolicy({
                        ...policy,
                        timing: { ...policy.timing, [key]: Number(event.target.value) },
                      })
                    }
                  />
                </label>
              ))}
            </div>
          )}
          <div className="form-section-head">
            <div>
              <strong>Declared ports</strong>
            </div>
            <button
              type="button"
              onClick={() =>
                setPolicy({
                  ...policy,
                  ports: [...policy.ports, { address: "127.0.0.1", port: 0, transport: "tcp" }],
                })
              }
            >
              Add port
            </button>
          </div>
          {policy.ports.map((port, index) => (
            <div className="split-fields port-fields" key={index}>
              <label>
                Bind address
                <input
                  required
                  value={port.address}
                  onChange={(event) => {
                    const address = event.target.value;
                    setPolicy({
                      ...policy,
                      ports: policy.ports.map((item, i) =>
                        i === index ? { ...item, address } : item,
                      ),
                    });
                  }}
                />
              </label>
              <label>
                Port
                <input
                  required
                  type="number"
                  min="1"
                  max="65535"
                  value={port.port || ""}
                  onChange={(event) => {
                    const number = Number(event.target.value);
                    setPolicy({
                      ...policy,
                      ports: policy.ports.map((item, i) =>
                        i === index ? { ...item, port: number } : item,
                      ),
                    });
                  }}
                />
              </label>
              <label>
                Transport
                <select
                  value={port.transport}
                  onChange={(event) => {
                    const transport = event.target.value === "udp" ? "udp" : "tcp";
                    setPolicy({
                      ...policy,
                      ports: policy.ports.map((item, i) =>
                        i === index ? { ...item, transport } : item,
                      ),
                    });
                  }}
                >
                  <option value="tcp">TCP</option>
                  <option value="udp">UDP</option>
                </select>
              </label>
              <button
                type="button"
                onClick={() =>
                  setPolicy({ ...policy, ports: policy.ports.filter((_, i) => i !== index) })
                }
              >
                Remove port
              </button>
            </div>
          ))}
          <div className="modal-actions">
            <CancelButton />
            <button className="primary" type="submit" disabled={flow.previewing || flow.stale}>
              {flow.previewing ? "Loading preview…" : "Preview readiness settings"}
            </button>
          </div>
        </form>
      )}
    </Modal>
  );
}
