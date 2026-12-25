import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { Modal, CancelButton } from "../../components/ui";
import { formatError } from "../../lib/runtime";
import type { Config, ExecutionBinding } from "../../types";
import type { ReadinessPolicy } from "../readiness/types";

interface PortBinding {
  variable: string;
  request: { name: string; address: string; port: number; transport: "tcp" | "udp" };
}

interface DependencyPortBinding {
  serviceId: string;
  portName: string;
  hostVariable: string;
  portVariable: string;
}

interface ProcessBinding {
  worktreeBindingId: string;
  dataVariable: string;
  ports: PortBinding[];
  dependencyPorts?: DependencyPortBinding[];
}

interface ProcessSettings {
  manifestRevision: number;
  binding?: ProcessBinding | null;
}

const emptyBinding: ProcessBinding = { worktreeBindingId: "", dataVariable: "", ports: [] };
const emptyPort: PortBinding = {
  variable: "",
  request: { name: "", address: "127.0.0.1", port: 0, transport: "tcp" },
};

interface Props {
  labId: string;
  serviceId: string;
  serviceName: string;
  sessionId: string;
  configRevision: number;
  commands: Config["commands"];
  worktrees: ExecutionBinding[];
  onClose: () => void;
}

export function LabProcessSettings(props: Props) {
  const [loaded, setLoaded] = useState<{
    settings: ProcessSettings;
    dependencies: string[];
    configRevision: number;
  }>();
  const [error, setError] = useState("");
  const { labId, serviceId } = props;
  useEffect(() => {
    let disposed = false;
    void Promise.all([
      invoke<ProcessSettings>("get_lab_process_settings", { labId, serviceId }),
      invoke<{ policy: ReadinessPolicy; configRevision: number }>("get_readiness_settings", {
        serviceId,
      }),
    ]).then(
      ([settings, { policy, configRevision }]) => {
        if (!disposed)
          setLoaded({
            settings,
            dependencies: policy.dependencies.map((dependency) => dependency.serviceId),
            configRevision,
          });
      },
      (cause: unknown) => {
        if (!disposed) setError(formatError(cause));
      },
    );
    return () => {
      disposed = true;
    };
  }, [labId, serviceId]);

  if (loaded) return <LabProcessForm {...props} loaded={loaded} />;
  return (
    <Modal title="Lab process resources" subtitle={props.serviceName} onClose={props.onClose}>
      <form className="service-editor">
        {error ? <p role="alert">{error}</p> : <p role="status">Loading lab process settings…</p>}
      </form>
    </Modal>
  );
}

function LabProcessForm({
  labId,
  serviceId,
  serviceName,
  sessionId,
  configRevision,
  commands,
  worktrees,
  onClose,
  loaded,
}: Props & {
  loaded: { settings: ProcessSettings; dependencies: string[]; configRevision: number };
}) {
  const { settings, dependencies } = loaded;
  const [binding, setBinding] = useState(settings.binding ?? emptyBinding);
  const [initialSession] = useState(sessionId);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const stale = initialSession !== sessionId || loaded.configRevision !== configRevision;
  const dependencyPorts = binding.dependencyPorts ?? [];

  function updatePort(index: number, patch: Partial<PortBinding>) {
    setBinding((current) => ({
      ...current,
      ports: current.ports.map((port, i) => (i === index ? { ...port, ...patch } : port)),
    }));
  }

  function updateDependencyPort(index: number, patch: Partial<DependencyPortBinding>) {
    setBinding((current) => ({
      ...current,
      dependencyPorts: (current.dependencyPorts ?? []).map((port, i) =>
        i === index ? { ...port, ...patch } : port,
      ),
    }));
  }

  async function submit(event: React.FormEvent) {
    event.preventDefault();
    if (busy || stale || !binding.worktreeBindingId) return;
    if (dependencyPorts.some((port) => !dependencies.includes(port.serviceId))) {
      setError("Choose a declared dependency for every dependency port.");
      return;
    }
    setError("");
    setBusy(true);
    try {
      await invoke("configure_lab_process", {
        request: {
          labId,
          serviceId,
          expectedSessionId: initialSession,
          expectedManifestRevision: settings.manifestRevision,
          binding,
        },
      });
      onClose();
    } catch (cause) {
      setError(formatError(cause));
    } finally {
      setBusy(false);
    }
  }

  return (
    <Modal
      dirty={JSON.stringify(binding) !== JSON.stringify(settings.binding ?? emptyBinding)}
      busy={busy}
      title="Lab process resources"
      subtitle={`${serviceName} · Lab ${labId}`}
      onClose={() => {
        if (!busy) onClose();
      }}
      wide
    >
      <form className="service-editor" onSubmit={submit}>
        {error && (
          <div className="error-banner" role="alert">
            <span>{error}</span>
          </div>
        )}
        {stale && (
          <p role="status">
            The runtime session or definitions changed. Reopen these lab settings.
          </p>
        )}
        <label>
          Lab worktree
          <select
            required
            value={binding.worktreeBindingId}
            onChange={(event) => setBinding({ ...binding, worktreeBindingId: event.target.value })}
          >
            <option value="">Choose a worktree</option>
            {worktrees.map((worktree) => (
              <option value={worktree.id} key={worktree.id}>
                {worktree.name}
              </option>
            ))}
          </select>
        </label>
        {worktrees.length === 0 && (
          <p>Add a compatible worktree before configuring this process.</p>
        )}
        <label>
          Private data directory variable
          <input
            required
            pattern="[A-Za-z_][A-Za-z0-9_]*"
            value={binding.dataVariable}
            onChange={(event) => setBinding({ ...binding, dataVariable: event.target.value })}
            placeholder="DATA_DIR"
          />
        </label>
        <div className="form-section-head">
          <div>
            <strong>Host ports</strong>
            <small>Use port 0 to allocate an available port at launch.</small>
          </div>
          <button
            type="button"
            disabled={binding.ports.length >= 16}
            onClick={() => setBinding({ ...binding, ports: [...binding.ports, emptyPort] })}
          >
            Add port
          </button>
        </div>
        {binding.ports.map((port, index) => (
          <div className="command-editor" key={index}>
            <div className="fields">
              <div className="split-fields">
                <label>
                  Port name
                  <input
                    required
                    value={port.request.name}
                    onChange={(event) =>
                      updatePort(index, { request: { ...port.request, name: event.target.value } })
                    }
                  />
                </label>
                <label>
                  Port variable
                  <input
                    required
                    pattern="[A-Za-z_][A-Za-z0-9_]*"
                    value={port.variable}
                    onChange={(event) => updatePort(index, { variable: event.target.value })}
                    placeholder="PORT"
                  />
                </label>
              </div>
              <div className="split-fields">
                <label>
                  Bind address
                  <input
                    required
                    value={port.request.address}
                    onChange={(event) =>
                      updatePort(index, {
                        request: { ...port.request, address: event.target.value },
                      })
                    }
                  />
                </label>
                <label>
                  Host port
                  <input
                    required
                    type="number"
                    min="0"
                    max="65535"
                    value={port.request.port}
                    onChange={(event) =>
                      updatePort(index, {
                        request: { ...port.request, port: Number(event.target.value) },
                      })
                    }
                  />
                </label>
              </div>
              <label>
                Transport
                <select
                  value={port.request.transport}
                  onChange={(event) =>
                    updatePort(index, {
                      request: {
                        ...port.request,
                        transport: event.target.value === "udp" ? "udp" : "tcp",
                      },
                    })
                  }
                >
                  <option value="tcp">TCP</option>
                  <option value="udp">UDP</option>
                </select>
              </label>
            </div>
            <button
              type="button"
              className="icon-danger"
              aria-label={`Remove port ${index + 1}`}
              onClick={() =>
                setBinding({ ...binding, ports: binding.ports.filter((_, i) => i !== index) })
              }
            >
              ×
            </button>
          </div>
        ))}
        <div className="form-section-head">
          <div>
            <strong>Dependency ports</strong>
            <small>
              Handy supplies the selected dependency’s host and allocated port in these variables.
            </small>
          </div>
          <button
            type="button"
            disabled={dependencies.length === 0 || dependencyPorts.length >= 32}
            onClick={() =>
              setBinding({
                ...binding,
                dependencyPorts: [
                  ...dependencyPorts,
                  { serviceId: "", portName: "", hostVariable: "", portVariable: "" },
                ],
              })
            }
          >
            Add dependency port
          </button>
        </div>
        {dependencies.length === 0 && (
          <p>Declare service dependencies in Readiness to map their ports here.</p>
        )}
        {dependencyPorts.map((port, index) => (
          <div className="command-editor" key={index}>
            <div className="fields">
              <div className="split-fields">
                <label>
                  Provider service
                  <select
                    required
                    value={dependencies.includes(port.serviceId) ? port.serviceId : ""}
                    onChange={(event) =>
                      updateDependencyPort(index, { serviceId: event.target.value, portName: "" })
                    }
                  >
                    <option value="">Choose a declared dependency</option>
                    {dependencies.map((id) => (
                      <option key={id} value={id}>
                        {commands[id]?.name ?? id}
                      </option>
                    ))}
                  </select>
                </label>
                <label>
                  Provider port name
                  <input
                    required
                    value={port.portName}
                    onChange={(event) =>
                      updateDependencyPort(index, { portName: event.target.value })
                    }
                  />
                </label>
              </div>
              <div className="split-fields">
                <label>
                  Provider host variable
                  <input
                    required
                    pattern="[A-Z_][A-Z0-9_]*"
                    value={port.hostVariable}
                    onChange={(event) =>
                      updateDependencyPort(index, { hostVariable: event.target.value })
                    }
                    placeholder="DB_HOST"
                  />
                </label>
                <label>
                  Provider port variable
                  <input
                    required
                    pattern="[A-Z_][A-Z0-9_]*"
                    value={port.portVariable}
                    onChange={(event) =>
                      updateDependencyPort(index, { portVariable: event.target.value })
                    }
                    placeholder="DB_PORT"
                  />
                </label>
              </div>
            </div>
            <button
              type="button"
              className="icon-danger"
              aria-label={`Remove dependency port ${index + 1}`}
              onClick={() =>
                setBinding({
                  ...binding,
                  dependencyPorts: dependencyPorts.filter((_, i) => i !== index),
                })
              }
            >
              ×
            </button>
          </div>
        ))}
        <div className="modal-actions">
          <CancelButton label="Back to bindings" disabled={busy} />
          <button
            className="primary"
            type="submit"
            disabled={busy || stale || !binding.worktreeBindingId}
          >
            {busy ? "Saving…" : "Save lab process settings"}
          </button>
        </div>
      </form>
    </Modal>
  );
}
