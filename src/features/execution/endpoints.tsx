import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { Modal, CancelButton } from "../../components/ui";
import { formatError } from "../../lib/runtime";
import type { EndpointApproval, EndpointObservation, EndpointView } from "./types";

const emptyEndpoint: EndpointApproval = {
  name: "",
  scheme: "https",
  host: "",
  port: 443,
  path: "/",
};

export function EndpointSettings({
  configRevision,
  onClose,
}: {
  configRevision: number;
  onClose: () => void;
}) {
  const [endpoints, setEndpoints] = useState<EndpointView[]>();
  const [observed, setObserved] = useState<Record<string, EndpointObservation>>({});
  const [initial, setInitial] = useState("");
  const [editing, setEditing] = useState<{ endpoint: EndpointApproval; revision: number }>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const stale = editing && editing.revision !== configRevision;

  useEffect(() => {
    let disposed = false;
    void invoke<EndpointView[]>("list_approved_endpoints").then(
      (items) => {
        if (!disposed) setEndpoints(items);
      },
      (cause: unknown) => {
        if (!disposed) setError(formatError(cause));
      },
    );
    return () => {
      disposed = true;
    };
  }, [configRevision]);

  function edit(endpoint: EndpointApproval) {
    setError("");
    setInitial(JSON.stringify(endpoint));
    setEditing({ endpoint, revision: configRevision });
  }

  function update(patch: Partial<EndpointApproval>) {
    setEditing((draft) => draft && { ...draft, endpoint: { ...draft.endpoint, ...patch } });
  }

  async function save(event: React.FormEvent) {
    event.preventDefault();
    if (!editing || busy || stale) return;
    setBusy(true);
    setError("");
    try {
      const endpoint = await invoke<EndpointView>("save_approved_endpoint", {
        request: { endpoint: editing.endpoint, expectedConfigRevision: editing.revision },
      });
      setEndpoints((items) => [
        ...(items ?? []).filter((item) => item.id !== endpoint.id),
        endpoint,
      ]);
      setObserved((items) =>
        Object.fromEntries(Object.entries(items).filter(([id]) => id !== endpoint.id)),
      );
      setEditing(undefined);
    } catch (cause) {
      setError(formatError(cause));
    } finally {
      setBusy(false);
    }
  }

  async function observe(id: string) {
    if (busy) return;
    setBusy(true);
    setError("");
    try {
      const result = await invoke<EndpointObservation>("observe_approved_endpoint", { id });
      setObserved((items) => ({ ...items, [id]: result }));
    } catch (cause) {
      setError(formatError(cause));
    } finally {
      setBusy(false);
    }
  }

  async function remove(endpoint: EndpointView) {
    if (busy || !window.confirm(`Remove approval for ${endpoint.name}?`)) return;
    setBusy(true);
    setError("");
    try {
      await invoke("remove_approved_endpoint", {
        request: { id: endpoint.id, expectedConfigRevision: configRevision },
      });
      setEndpoints((items) => items?.filter((item) => item.id !== endpoint.id));
      setObserved((items) =>
        Object.fromEntries(Object.entries(items).filter(([id]) => id !== endpoint.id)),
      );
    } catch (cause) {
      setError(formatError(cause));
    } finally {
      setBusy(false);
    }
  }

  return (
    <Modal
      dirty={!!editing && initial !== JSON.stringify(editing.endpoint)}
      busy={busy}
      title="Remote dependencies"
      subtitle="Approved endpoints for read-only observation."
      onClose={() => {
        if (busy) return;
        if (editing) {
          setEditing(undefined);
          setError("");
        } else onClose();
      }}
      wide
    >
      {editing ? (
        <form className="service-editor" onSubmit={save}>
          {error && (
            <div className="error-banner" role="alert">
              <span>{error}</span>
            </div>
          )}
          {stale && (
            <p role="status">
              Configuration changed. Return to the list before editing this approval.
            </p>
          )}
          <label>
            Endpoint name
            <input
              required
              value={editing.endpoint.name}
              onChange={(event) => update({ name: event.target.value })}
            />
          </label>
          <div className="split-fields">
            <label>
              Scheme
              <select
                value={editing.endpoint.scheme}
                onChange={(event) => {
                  const scheme = event.target.value === "http" ? "http" : "https";
                  update({ scheme, port: scheme === "http" ? 80 : 443 });
                }}
              >
                <option value="https">HTTPS</option>
                <option value="http">HTTP</option>
              </select>
            </label>
            <label>
              Host
              <input
                required
                value={editing.endpoint.host}
                onChange={(event) => update({ host: event.target.value })}
              />
            </label>
          </div>
          <div className="split-fields">
            <label>
              Port
              <input
                required
                type="number"
                min="1"
                max="65535"
                value={editing.endpoint.port || ""}
                onChange={(event) => update({ port: Number(event.target.value) })}
              />
            </label>
            <label>
              Observation path
              <input
                required
                value={editing.endpoint.path}
                onChange={(event) => update({ path: event.target.value })}
              />
            </label>
          </div>
          <div className="modal-actions">
            <CancelButton label="Back to endpoints" disabled={busy} />
            <button type="submit" className="primary" disabled={busy || stale}>
              {busy ? "Saving…" : "Save endpoint approval"}
            </button>
          </div>
        </form>
      ) : (
        <form className="service-editor" onSubmit={(event) => event.preventDefault()}>
          {error && (
            <div className="error-banner" role="alert">
              <span>{error}</span>
            </div>
          )}
          {!endpoints && !error && <p role="status">Loading approved endpoints…</p>}
          {endpoints?.length === 0 && <p>No remote endpoints are approved.</p>}
          {endpoints?.map((endpoint) => {
            const result = observed[endpoint.id];
            return (
              <div key={endpoint.id} className="activation-row">
                <div>
                  <strong>{endpoint.name}</strong>
                  <code className="connection-path">
                    {endpoint.scheme}://{endpoint.host}:{endpoint.port}
                    {endpoint.path}
                  </code>
                  {result && (
                    <small role="status">
                      HTTP {result.statusCode} · {result.elapsedMs} ms ·{" "}
                      {new Date(result.observedAt).toLocaleString()}
                    </small>
                  )}
                </div>
                <div className="manage-actions">
                  <button type="button" disabled={busy} onClick={() => void observe(endpoint.id)}>
                    Observe
                  </button>
                  <button type="button" disabled={busy} onClick={() => edit(endpoint)}>
                    Configure
                  </button>
                  <button type="button" disabled={busy} onClick={() => void remove(endpoint)}>
                    Remove approval
                  </button>
                </div>
              </div>
            );
          })}
          <div className="modal-actions">
            <button type="button" disabled={busy} onClick={onClose}>
              Close
            </button>
            <button
              type="button"
              className="primary"
              disabled={busy}
              onClick={() => edit(emptyEndpoint)}
            >
              Approve endpoint
            </button>
          </div>
        </form>
      )}
    </Modal>
  );
}
