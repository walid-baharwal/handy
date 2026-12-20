import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { api } from "../../api";
import { Modal } from "../../components/ui";
import { formatError } from "../../lib/runtime";
import type { ExecutionBinding } from "../../types";
import type { ConfiguredArtifact, ContainerBinding } from "./types";

export function ContainerSetup({
  labId,
  serviceId,
  serviceName,
  configRevision,
  onClose,
}: {
  labId: string;
  serviceId: string;
  serviceName: string;
  configRevision: number;
  onClose: () => void;
}) {
  const [settings, setSettings] = useState<{
    binding: ContainerBinding | null;
    configRevision: number;
    worktrees: ExecutionBinding[];
  }>();
  const [error, setError] = useState("");
  useEffect(() => {
    let disposed = false;
    void Promise.all([
      invoke<{ binding: ContainerBinding | null; configRevision: number }>(
        "get_desktop_container_binding",
        { serviceId },
      ),
      api.executionBindings(labId, serviceId),
    ]).then(
      ([result, worktrees]) => {
        if (!disposed) setSettings({ ...result, worktrees });
      },
      (cause: unknown) => {
        if (!disposed) setError(formatError(cause));
      },
    );
    return () => {
      disposed = true;
    };
  }, [labId, serviceId]);

  if (settings) {
    return (
      <ContainerForm
        binding={settings.binding}
        revision={settings.configRevision}
        worktrees={settings.worktrees}
        serviceId={serviceId}
        serviceName={serviceName}
        configRevision={configRevision}
        onClose={onClose}
      />
    );
  }
  return (
    <Modal title="Container source" subtitle={serviceName} onClose={onClose}>
      <form>
        {error ? <p role="alert">{error}</p> : <p role="status">Loading local Docker settings…</p>}
      </form>
    </Modal>
  );
}

function ContainerForm({
  binding,
  serviceId,
  serviceName,
  revision,
  worktrees,
  configRevision,
  onClose,
}: {
  binding: ContainerBinding | null;
  serviceId: string;
  serviceName: string;
  revision: number;
  worktrees: ExecutionBinding[];
  configRevision: number;
  onClose: () => void;
}) {
  const [dockerExecutable, setExecutable] = useState(binding?.dockerExecutable ?? "");
  const [dockerConfig, setConfig] = useState(binding?.dockerConfig ?? "");
  const [dockerContext, setContext] = useState(binding?.dockerContext ?? "");
  const [platform, setPlatform] = useState(binding?.artifact.platform ?? "linux/amd64");
  const [kind, setKind] = useState<ConfiguredArtifact["kind"]>(
    binding?.artifact.kind ?? "published",
  );
  const [repository, setRepository] = useState(
    binding?.artifact.kind === "published" ? binding.artifact.repository : "",
  );
  const [digest, setDigest] = useState(
    binding?.artifact.kind === "published" ? binding.artifact.digest : "",
  );
  const [imageId, setImageId] = useState(
    binding?.artifact.kind === "local" ? binding.artifact.imageId : "",
  );
  const [listLocalImages, setListLocalImages] = useState(binding?.listLocalImages ?? false);
  const [compose, setCompose] = useState(binding?.compose != null);
  const [worktreeBindingId, setWorktreeBindingId] = useState(
    binding?.compose?.worktreeBindingId ?? "",
  );
  const [composePath, setComposePath] = useState(binding?.compose?.composePath ?? "");
  const [composeService, setComposeService] = useState(binding?.compose?.serviceId ?? "");
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState("");
  const stale = revision !== configRevision;

  async function submit(event: React.FormEvent) {
    event.preventDefault();
    if (
      saving ||
      stale ||
      (compose && (!worktreeBindingId || !composePath.trim() || !composeService.trim()))
    )
      return;
    const artifact: ConfiguredArtifact =
      kind === "published"
        ? { kind, repository: repository.trim(), digest: digest.trim(), platform: platform.trim() }
        : {
            kind,
            imageId: imageId.trim(),
            platform: platform.trim(),
            exactBuild:
              binding?.artifact.kind === "local" &&
              binding.artifact.imageId === imageId.trim() &&
              binding.artifact.platform === platform.trim()
                ? binding.artifact.exactBuild
                : undefined,
          };
    const next: ContainerBinding = {
      dockerExecutable: dockerExecutable.trim(),
      dockerConfig: dockerConfig.trim(),
      dockerContext: dockerContext.trim(),
      artifact,
      candidates: binding?.candidates ?? [],
      listLocalImages,
      compose: compose
        ? { worktreeBindingId, composePath: composePath.trim(), serviceId: composeService.trim() }
        : undefined,
    };
    setSaving(true);
    setError("");
    try {
      await invoke("save_desktop_container_binding", {
        serviceId,
        binding: next,
        expectedConfigRevision: revision,
      });
      onClose();
    } catch (cause) {
      setError(formatError(cause));
    } finally {
      setSaving(false);
    }
  }

  return (
    <Modal
      title="Container source"
      subtitle={serviceName}
      onClose={() => {
        if (!saving) onClose();
      }}
    >
      <form onSubmit={submit}>
        {stale && <p role="status">Configuration changed. Reopen this editor before saving.</p>}
        {error && (
          <div className="error-banner" role="alert">
            <span>{error}</span>
          </div>
        )}
        <label>
          Docker executable path
          <input
            required
            value={dockerExecutable}
            onChange={(event) => setExecutable(event.target.value)}
          />
        </label>
        <label>
          Docker configuration directory
          <input
            required
            value={dockerConfig}
            onChange={(event) => setConfig(event.target.value)}
          />
        </label>
        <label>
          Local Docker context
          <input
            required
            value={dockerContext}
            onChange={(event) => setContext(event.target.value)}
          />
        </label>
        <label>
          Launch type
          <select
            value={compose ? "compose" : "container"}
            onChange={(event) => setCompose(event.target.value === "compose")}
          >
            <option value="container">Single container</option>
            <option value="compose">Selected Compose service</option>
          </select>
        </label>
        {compose && (
          <>
            <small>
              Use a self-contained Compose JSON file. The selected service needs
              <code> network_mode: none</code> and an immutable image. Set dependencies in
              Readiness. Compose port and volume mappings are unsupported.
            </small>
            <label>
              Approved worktree
              <select
                required
                value={worktreeBindingId}
                onChange={(event) => setWorktreeBindingId(event.target.value)}
              >
                <option value="">Choose a worktree</option>
                {worktrees.map((worktree) => (
                  <option key={worktree.id} value={worktree.id}>
                    {worktree.name}
                  </option>
                ))}
              </select>
            </label>
            <label>
              Compose JSON path in the worktree
              <input
                required
                value={composePath}
                onChange={(event) => setComposePath(event.target.value)}
                placeholder="deploy/compose.json"
              />
            </label>
            <label>
              Selected Compose service
              <input
                required
                value={composeService}
                onChange={(event) => setComposeService(event.target.value)}
              />
            </label>
            <small>Choose the immutable image used by the reviewed Compose service.</small>
          </>
        )}
        <label>
          Image source
          <select
            value={kind}
            onChange={(event) => setKind(event.target.value === "local" ? "local" : "published")}
          >
            <option value="published">Published digest</option>
            <option value="local">Existing local image ID</option>
          </select>
        </label>
        {kind === "published" ? (
          <>
            <label>
              Registry repository
              <input
                required
                value={repository}
                onChange={(event) => setRepository(event.target.value)}
              />
            </label>
            <label>
              Image digest
              <input
                required
                className="mono-input"
                value={digest}
                onChange={(event) => setDigest(event.target.value)}
                placeholder="sha256:…"
              />
            </label>
          </>
        ) : (
          <label>
            Immutable image ID
            <input
              required
              className="mono-input"
              value={imageId}
              onChange={(event) => setImageId(event.target.value)}
              placeholder="sha256:…"
            />
          </label>
        )}
        <label>
          Platform
          <input required value={platform} onChange={(event) => setPlatform(event.target.value)} />
        </label>
        <button
          type="button"
          role="switch"
          aria-checked={listLocalImages}
          onClick={() => setListLocalImages(!listLocalImages)}
        >
          List verified local images · {listLocalImages ? "On" : "Off"}
        </button>
        <div className="modal-actions">
          <button type="button" disabled={saving} onClick={onClose}>
            Cancel
          </button>
          <button type="submit" className="primary" disabled={saving || stale}>
            {saving ? "Saving…" : "Save container source"}
          </button>
        </div>
      </form>
    </Modal>
  );
}
