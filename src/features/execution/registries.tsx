import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { Modal } from "../../components/ui";
import { formatError } from "../../lib/runtime";
import type { ImageCandidate, ImageScope } from "../images/types";
import type { ImageDiscoveryPage, ImageDiscoverRequest, RegistrySource } from "./types";

const emptySource: RegistrySource = {
  id: "",
  repository: "",
  platform: "linux/amd64",
  curlExecutable: "",
};

export function RegistrySettings({
  scope,
  serviceName,
  configRevision,
  onClose,
  onPreviewCandidate,
}: {
  scope: ImageScope;
  serviceName: string;
  configRevision: number;
  onClose: () => void;
  onPreviewCandidate?: (candidate: ImageCandidate) => Promise<void>;
}) {
  const { labId, serviceId } = scope;
  const [sources, setSources] = useState<RegistrySource[]>([]);
  const [draft, setDraft] = useState<{ source: RegistrySource; revision: number }>();
  const [sourceId, setSourceId] = useState("");
  const [commit, setCommit] = useState("");
  const [pullRequest, setPullRequest] = useState("");
  const [tag, setTag] = useState("");
  const [discovery, setDiscovery] = useState<{
    request: ImageDiscoverRequest;
    nextTag?: string;
    candidates: ImageCandidate[];
  }>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const stale = draft && draft.revision !== configRevision;

  useEffect(() => {
    let disposed = false;
    void invoke<RegistrySource[]>("list_image_registry_sources", {
      scope: { labId, serviceId },
    }).then(
      (items) => {
        if (!disposed) setSources(items);
      },
      (cause: unknown) => {
        if (!disposed) setError(formatError(cause));
      },
    );
    return () => {
      disposed = true;
    };
  }, [labId, serviceId, configRevision]);

  function update(patch: Partial<RegistrySource>) {
    setDraft((current) => current && { ...current, source: { ...current.source, ...patch } });
  }

  async function save(event: React.FormEvent) {
    event.preventDefault();
    if (!draft || busy || stale) return;
    const source = {
      ...draft.source,
      tagPrefix: draft.source.tagPrefix?.trim() || undefined,
      pullRequestAnnotation: draft.source.pullRequestAnnotation?.trim() || undefined,
      tokenOrigin: draft.source.tokenOrigin?.trim() || undefined,
      blobRedirectOrigin: draft.source.blobRedirectOrigin?.trim() || undefined,
    };
    setBusy(true);
    setError("");
    try {
      await invoke("save_image_registry_source", {
        request: { scope, source, expectedConfigRevision: draft.revision },
      });
      setSources((items) => [...items.filter((item) => item.id !== source.id), source]);
      setSourceId(source.id);
      setDiscovery(undefined);
      setDraft(undefined);
    } catch (cause) {
      setError(formatError(cause));
    } finally {
      setBusy(false);
    }
  }

  async function discover(request: ImageDiscoverRequest, append = false) {
    if (busy) return;
    setBusy(true);
    setError("");
    try {
      const result = await invoke<ImageDiscoveryPage>("discover_image_candidates", { request });
      setDiscovery((previous) => ({
        request,
        nextTag: result.nextTag,
        candidates:
          append && previous
            ? Array.from(
                new Map(
                  [...previous.candidates, ...result.page.candidates].map((item) => [
                    item.candidateId,
                    item,
                  ]),
                ).values(),
              )
            : result.page.candidates,
      }));
    } catch (cause) {
      setError(formatError(cause));
    } finally {
      setBusy(false);
    }
  }

  async function previewCandidate(candidate: ImageCandidate) {
    if (!onPreviewCandidate || busy) return;
    setBusy(true);
    setError("");
    try {
      await onPreviewCandidate(candidate);
    } catch (cause) {
      setError(formatError(cause));
    } finally {
      setBusy(false);
    }
  }

  function runDiscovery(event: React.FormEvent) {
    event.preventDefault();
    const pr = pullRequest.trim();
    if (pr && (!/^[0-9]+$/.test(pr) || !Number.isSafeInteger(Number(pr)) || Number(pr) <= 0)) {
      setError("Use a positive pull request number.");
      return;
    }
    if (pr && !sources.find((source) => source.id === sourceId)?.pullRequestAnnotation) {
      setError("Configure the registry’s pull request annotation or search by commit or tag.");
      return;
    }
    if (!commit.trim() && !pr && !tag.trim()) {
      setError("Enter a commit, pull request, or tag to discover.");
      return;
    }
    void discover({
      ...scope,
      sourceId,
      commit: commit.trim() || undefined,
      pullRequest: pr ? Number(pr) : undefined,
      tag: tag.trim() || undefined,
    });
  }

  return (
    <Modal
      title="Image registries"
      subtitle={serviceName}
      onClose={() => {
        if (!busy) onClose();
      }}
      wide
    >
      {draft ? (
        <form className="service-editor" onSubmit={save}>
          {error && (
            <div className="error-banner" role="alert">
              <span>{error}</span>
            </div>
          )}
          {stale && (
            <p role="status">Configuration changed. Return to the source list before saving.</p>
          )}
          <small>Discovery uses HTTPS and supports public registries with anonymous access.</small>
          <label>
            Source ID
            <input
              required
              value={draft.source.id}
              onChange={(event) => update({ id: event.target.value })}
            />
          </label>
          <label>
            Registry repository
            <input
              required
              value={draft.source.repository}
              onChange={(event) => update({ repository: event.target.value })}
            />
          </label>
          <label>
            Platform
            <input
              required
              value={draft.source.platform}
              onChange={(event) => update({ platform: event.target.value })}
            />
          </label>
          <label>
            curl executable path
            <input
              required
              value={draft.source.curlExecutable}
              onChange={(event) => update({ curlExecutable: event.target.value })}
            />
          </label>
          <label>
            Anonymous token HTTPS origin
            <input
              type="url"
              value={draft.source.tokenOrigin ?? ""}
              onChange={(event) => update({ tokenOrigin: event.target.value })}
            />
          </label>
          <label>
            Approved blob redirect HTTPS origin
            <input
              type="url"
              value={draft.source.blobRedirectOrigin ?? ""}
              onChange={(event) => update({ blobRedirectOrigin: event.target.value })}
            />
            <small>
              Set this only if the registry serves image metadata from a separate HTTPS origin.
            </small>
          </label>
          <div className="split-fields">
            <label>
              Tag prefix
              <input
                value={draft.source.tagPrefix ?? ""}
                onChange={(event) => update({ tagPrefix: event.target.value })}
              />
            </label>
            <label>
              Pull request annotation
              <input
                value={draft.source.pullRequestAnnotation ?? ""}
                onChange={(event) => update({ pullRequestAnnotation: event.target.value })}
              />
            </label>
          </div>
          <div className="modal-actions">
            <button
              type="button"
              disabled={busy}
              onClick={() => {
                setDraft(undefined);
                setError("");
              }}
            >
              Back to registries
            </button>
            <button type="submit" className="primary" disabled={busy || stale}>
              {busy ? "Saving…" : "Save approved source"}
            </button>
          </div>
        </form>
      ) : (
        <form className="service-editor" onSubmit={runDiscovery}>
          {error && (
            <div className="error-banner" role="alert">
              <span>{error}</span>
            </div>
          )}
          <div className="form-section-head">
            <div>
              <strong>Configured registries</strong>
              <small>Lab {labId}</small>
            </div>
            <button
              type="button"
              disabled={busy}
              onClick={() => {
                setError("");
                setDraft({ source: emptySource, revision: configRevision });
              }}
            >
              Add approved source
            </button>
          </div>
          {sources.map((source) => (
            <div className="activation-row" key={source.id}>
              <div>
                <strong>{source.id}</strong>
                <small>
                  {source.repository} · {source.platform}
                </small>
              </div>
              <button
                type="button"
                disabled={busy}
                onClick={() => {
                  setError("");
                  setDraft({ source, revision: configRevision });
                }}
              >
                Configure
              </button>
            </div>
          ))}
          {sources.length > 0 && (
            <>
              <label>
                Registry to query
                <select
                  required
                  value={sourceId}
                  onChange={(event) => setSourceId(event.target.value)}
                >
                  <option value="">Select a registry</option>
                  {sources.map((source) => (
                    <option value={source.id} key={source.id}>
                      {source.id}
                    </option>
                  ))}
                </select>
              </label>
              <div className="split-fields">
                <label>
                  Exact commit
                  <input
                    className="mono-input"
                    value={commit}
                    onChange={(event) => setCommit(event.target.value)}
                    pattern="([0-9a-f]{40}|[0-9a-f]{64})"
                    title="Full lowercase Git commit ID"
                  />
                </label>
                <label>
                  Pull request
                  <input
                    inputMode="numeric"
                    value={pullRequest}
                    onChange={(event) => setPullRequest(event.target.value)}
                  />
                </label>
              </div>
              <label>
                Tag
                <input value={tag} onChange={(event) => setTag(event.target.value)} />
              </label>
              <small>Add a tag to an exact commit lookup when you know which tag to inspect.</small>
              <button type="submit" className="primary" disabled={busy || !sourceId}>
                {busy ? "Looking up images…" : "Discover images"}
              </button>
            </>
          )}
          {discovery && (
            <div>
              {discovery.candidates.length === 0 && <p>No matching immutable images were found.</p>}
              {discovery.candidates.map((candidate) => (
                <div className="activation-row" key={candidate.candidateId}>
                  <div>
                    <strong>{candidate.candidateId}</strong>
                    <small>
                      {[
                        candidate.sourceId,
                        candidate.pullRequest && `PR #${candidate.pullRequest}`,
                        candidate.commit,
                        candidate.tag,
                      ]
                        .filter(Boolean)
                        .join(" · ")}
                    </small>
                    {candidate.artifact && (
                      <code className="connection-path">
                        {candidate.artifact.identity} · {candidate.artifact.platform}
                      </code>
                    )}
                  </div>
                  {candidate.availability === "selectable" && (
                    <button
                      type="button"
                      disabled={busy || !onPreviewCandidate}
                      onClick={() => void previewCandidate(candidate)}
                    >
                      Preview switch
                    </button>
                  )}
                </div>
              ))}
              {discovery.nextTag && (
                <button
                  type="button"
                  disabled={busy}
                  onClick={() =>
                    void discover({ ...discovery.request, afterTag: discovery.nextTag }, true)
                  }
                >
                  Continue lookup
                </button>
              )}
            </div>
          )}
          <div className="modal-actions">
            <button type="button" disabled={busy} onClick={onClose}>
              Back to versions
            </button>
          </div>
        </form>
      )}
    </Modal>
  );
}
