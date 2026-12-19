import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { Modal } from "../../components/ui";
import { formatError } from "../../lib/runtime";
import type { ExecutionBinding } from "../../types";

interface PortBinding {
  variable: string;
  request: { name: string; address: string; port: number; transport: "tcp" | "udp" };
}

interface ProcessBinding {
  worktreeBindingId: string;
  dataVariable: string;
  ports: PortBinding[];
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
  worktrees: ExecutionBinding[];
  onClose: () => void;
}

export function LabProcessSettings(props: Props) {
  const [settings, setSettings] = useState<ProcessSettings>();
  const [error, setError] = useState("");
  const { labId, serviceId } = props;
  useEffect(() => {
    let disposed = false;
    void invoke<ProcessSettings>("get_lab_process_settings", { labId, serviceId }).then(
      (result) => {
        if (!disposed) setSettings(result);
      },
      (cause: unknown) => {
        if (!disposed) setError(formatError(cause));
      },
    );
    return () => {
      disposed = true;
    };
  }, [labId, serviceId]);

  if (settings) return <LabProcessForm {...props} settings={settings} />;
  return (
    <Modal title="Lab process resources" subtitle={props.serviceName} onClose={props.onClose}>
      <form>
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
  worktrees,
  onClose,
  settings,
}: Props & { settings: ProcessSettings }) {
  const [binding, setBinding] = useState(settings.binding ?? emptyBinding);
  const [initialSession] = useState(sessionId);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const stale = initialSession !== sessionId;

  function updatePort(index: number, patch: Partial<PortBinding>) {
    setBinding((current) => ({
      ...current,
      ports: current.ports.map((port, i) => (i === index ? { ...port, ...patch } : port)),
    }));
  }

  async function submit(event: React.FormEvent) {
    event.preventDefault();
    if (busy || stale || !binding.worktreeBindingId) return;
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
      title="Lab process resources"
      subtitle={`${serviceName} · Lab ${labId}`}
      onClose={() => {
        if (!busy) onClose();
      }}
      wide
    >
      <form onSubmit={submit}>
        {error && (
          <div className="error-banner" role="alert">
            <span>{error}</span>
          </div>
        )}
        {stale && <p role="status">The runtime session changed. Reopen these lab settings.</p>}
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
        <div className="modal-actions">
          <button type="button" onClick={onClose} disabled={busy}>
            Back to bindings
          </button>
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
