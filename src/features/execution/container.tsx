import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { Modal } from "../../components/ui";
import { formatError } from "../../lib/runtime";
import type { ConfiguredArtifact, ContainerBinding } from "./types";

export function ContainerSetup({
  serviceId,
  serviceName,
  configRevision,
  onClose,
}: {
  serviceId: string;
  serviceName: string;
  configRevision: number;
  onClose: () => void;
}) {
  const [settings, setSettings] = useState<{
    binding: ContainerBinding | null;
    configRevision: number;
  }>();
  const [error, setError] = useState("");
  useEffect(() => {
    let disposed = false;
    void invoke<{ binding: ContainerBinding | null; configRevision: number }>(
      "get_desktop_container_binding",
      { serviceId },
    ).then(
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
  }, [serviceId]);

  if (settings) {
    return (
      <ContainerForm
        binding={settings.binding}
        revision={settings.configRevision}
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
  configRevision,
  onClose,
}: {
  binding: ContainerBinding | null;
  serviceId: string;
  serviceName: string;
  revision: number;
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
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState("");
  const stale = revision !== configRevision;

  async function submit(event: React.FormEvent) {
    event.preventDefault();
    if (saving || stale) return;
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
