import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { api } from "../../api";
import { Modal } from "../../components/ui";
import { formatError } from "../../lib/runtime";
import type { ExecutionBinding } from "../../types";
import type { LabRecord } from "../labs/types";
import { ConnectivityDetails, formatConnectivityError } from "./connectivity";
import type { ConfiguredArtifact, ConnectivityView, ContainerBinding, PeerSetting } from "./types";

const dnsAlias = /^(?!(?:localhost|host|gateway|none)$)[a-z](?:[a-z0-9-]{0,61}[a-z0-9])?$/;
const peerVariable = /^(?:[A-Z][A-Z_0-9]*_HOST|HANDY_PEER_[A-Z_0-9]*)$/;

export function ContainerSetup({
  labId,
  labName,
  labs,
  connectivity,
  serviceId,
  serviceName,
  configRevision,
  onClose,
}: {
  labId: string;
  labName: string;
  labs: LabRecord[];
  connectivity?: ConnectivityView;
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
        labId={labId}
        labName={labName}
        labs={labs}
        connectivity={connectivity}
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
      <form className="service-editor">
        {error ? <p role="alert">{error}</p> : <p role="status">Loading local Docker settings…</p>}
      </form>
    </Modal>
  );
}

function ContainerForm({
  labId,
  labName,
  labs,
  connectivity,
  binding,
  serviceId,
  serviceName,
  revision,
  worktrees,
  configRevision,
  onClose,
}: {
  labId: string;
  labName: string;
  labs: LabRecord[];
  connectivity?: ConnectivityView;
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
  const approvedLabId = binding?.connectivity?.labId;
  const lockedToOtherLab = approvedLabId != null && approvedLabId !== labId;
  const approvedLabName = labs.find((lab) => lab.labId === approvedLabId)?.name ?? approvedLabId;
  const [connected, setConnected] = useState(binding?.connectivity?.labId === labId);
  const [alias, setAlias] = useState(connected ? (binding?.connectivity?.alias ?? "") : "");
  const [peers, setPeers] = useState<(PeerSetting & { id: string })[]>(() =>
    (connected ? (binding?.connectivity?.peers ?? []) : []).map((peer) => ({
      ...peer,
      id: crypto.randomUUID(),
    })),
  );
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
    const peerSettings = peers.map((peer) => ({
      variable: peer.variable.trim(),
      alias: peer.alias.trim(),
    }));
    if (connected && !dnsAlias.test(alias.trim())) {
      setError("Enter a unique DNS alias starting with a lowercase letter, such as api or db.");
      return;
    }
    if (
      connected &&
      (peerSettings.some(
        (peer) => !peerVariable.test(peer.variable) || !dnsAlias.test(peer.alias),
      ) ||
        new Set(peerSettings.map((peer) => peer.variable)).size !== peerSettings.length)
    ) {
      setError(
        "Use a unique environment variable name such as API_HOST and an approved peer DNS alias.",
      );
      return;
    }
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
      connectivity: lockedToOtherLab
        ? binding?.connectivity
        : connected
          ? { labId, alias: alias.trim(), peers: peerSettings }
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
      setError(formatConnectivityError(cause));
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
      <form className="service-editor" onSubmit={submit}>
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
              Use a self-contained Compose JSON file with an immutable image. Connected services
              omit <code>network_mode</code> and <code>networks</code>. An explicit
              <code> network_mode: none</code> keeps the service detached. Configure dependencies in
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
        {connectivity && <ConnectivityDetails connectivity={connectivity} labName={labName} />}
        <div className="form-section-head">
          <div>
            <strong>Connectivity</strong>
            <small>Lab {labName}</small>
          </div>
        </div>
        {lockedToOtherLab ? (
          <p>Open lab {approvedLabName} to change its network approval.</p>
        ) : (
          <>
            <button
              type="button"
              role="switch"
              aria-label="Allow approved peers in this lab"
              aria-checked={connected}
              onClick={() => setConnected(!connected)}
            >
              Allow approved peers in this lab · {connected ? "On" : "Off"}
            </button>
            {connected && (
              <>
                <small>
                  Services explicitly approved for the same lab and local Docker engine can reach
                  this service on its internal ports. Configure authentication in the service
                  itself. Stop the service before changing its network approval.
                </small>
                <label>
                  DNS alias
                  <input
                    required
                    maxLength={63}
                    value={alias}
                    onChange={(event) => setAlias(event.target.value)}
                  />
                </label>
                <small>
                  Choose a unique lowercase alias in this lab, such as api or db. Approve a peer in
                  its own container settings before referencing its alias here.
                </small>
                {peers.map((peer) => (
                  <div className="operation-row input-mapping" key={peer.id}>
                    <label>
                      Peer environment variable
                      <input
                        required
                        maxLength={64}
                        placeholder="DB_HOST"
                        value={peer.variable}
                        onChange={(event) => {
                          const variable = event.target.value;
                          setPeers((items) =>
                            items.map((item) =>
                              item.id === peer.id ? { ...item, variable } : item,
                            ),
                          );
                        }}
                      />
                    </label>
                    <label>
                      Approved peer alias
                      <input
                        required
                        maxLength={63}
                        placeholder="db"
                        value={peer.alias}
                        onChange={(event) => {
                          const peerAlias = event.target.value;
                          setPeers((items) =>
                            items.map((item) =>
                              item.id === peer.id ? { ...item, alias: peerAlias } : item,
                            ),
                          );
                        }}
                      />
                    </label>
                    <button
                      type="button"
                      onClick={() =>
                        setPeers((items) => items.filter((item) => item.id !== peer.id))
                      }
                    >
                      Remove peer setting
                    </button>
                  </div>
                ))}
                <button
                  type="button"
                  disabled={peers.length >= 32}
                  onClick={() => {
                    const id = crypto.randomUUID();
                    setPeers((items) => [...items, { id, variable: "", alias: "" }]);
                  }}
                >
                  Add peer setting
                </button>
              </>
            )}
          </>
        )}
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
