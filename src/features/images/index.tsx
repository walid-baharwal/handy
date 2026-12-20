import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { Modal } from "../../components/ui";
import { formatError } from "../../lib/runtime";
import type { HandyCommand, Operation, RuntimeEntry } from "../../types";
import { LocalBuild } from "../execution/build";
import { ContainerSetup } from "../execution/container";
import { RegistrySettings } from "../execution/registries";
import type {
  ImageArtifact,
  ImageCandidate,
  ImageCatalogRequest,
  ImageFilter,
  ImagePage,
  ImagePreview,
  ImagePreviewRequest,
  ImageScope,
  ImageSwitchRequest,
} from "./types";

interface SwitchReview {
  preview: ImagePreview;
  request: ImageSwitchRequest;
  attempted: boolean;
  pullAccepted: boolean;
}

const availabilityLabels = {
  selectable: "Verified candidate",
  archived: "Archived · import and verify before use",
  checkedOnly: "CI tested · no published image",
};

const evidenceLabels = {
  publishedDigest: "Published digest verified",
  inspectedLocalImage: "Local image inspected",
  exactLocalBuild: "Exact local build recorded",
  archivedBlob: "Archive recorded",
  checkedCommit: "Commit checked by CI",
};

const provenanceLabels = {
  configuredRegistry: "Configured registry",
  configuredLocal: "Configured local image",
  exactLocalBuild: "Exact local build",
};

function imageList(request: ImageCatalogRequest) {
  return invoke<ImagePage>("list_image_candidates", { request });
}

export function VersionPicker({
  command,
  labId,
  runtime,
  sessionId,
  configRevision,
  onClose,
}: {
  command: HandyCommand;
  labId: string;
  runtime?: RuntimeEntry;
  sessionId: string;
  configRevision: number;
  onClose: () => void;
}) {
  const serviceId = command.id;
  const scope: ImageScope = { labId, serviceId };
  const [page, setPage] = useState<ImagePage>();
  const [appliedFilter, setAppliedFilter] = useState<ImageFilter>({});
  const [source, setSource] = useState("");
  const [pullRequest, setPullRequest] = useState("");
  const [commit, setCommit] = useState("");
  const [busy, setBusy] = useState(true);
  const [error, setError] = useState("");
  const [review, setReview] = useState<SwitchReview>();
  const [setup, setSetup] = useState<"container" | "registries" | "build">();
  const canSwitch =
    runtime?.managed &&
    runtime.status === "running" &&
    Boolean(runtime.generationId) &&
    runtime.container?.verified === true;
  const stale =
    review &&
    (review.request.expectedSessionId !== sessionId ||
      review.preview.generationId !== runtime?.generationId);

  useEffect(() => {
    let disposed = false;
    setBusy(true);
    void imageList({ labId, serviceId, limit: 50 })
      .then(
        (data) => {
          if (!disposed) setPage(data);
        },
        (cause: unknown) => {
          if (!disposed) setError(formatError(cause));
        },
      )
      .finally(() => {
        if (!disposed) setBusy(false);
      });
    return () => {
      disposed = true;
    };
  }, [labId, serviceId]);

  async function load(filter: ImageFilter, cursor?: string, refresh = false) {
    if (busy) return;
    setBusy(true);
    setError("");
    try {
      const request = {
        ...scope,
        ...filter,
        cursor,
        limit: 50,
      };
      const result = refresh
        ? await invoke<ImagePage>("refresh_image_candidates", { request })
        : await imageList(request);
      setAppliedFilter(filter);
      setPage((prior) => ({
        ...result,
        candidates:
          cursor && prior ? [...prior.candidates, ...result.candidates] : result.candidates,
      }));
    } catch (cause) {
      setError(formatError(cause));
    } finally {
      setBusy(false);
    }
  }

  async function preview(candidate?: ImageCandidate, fromDiscovery = false) {
    if (!canSwitch || busy || (candidate && candidate.availability !== "selectable")) return;
    setBusy(true);
    setError("");
    try {
      const request: ImagePreviewRequest = {
        ...scope,
        candidateId: candidate?.candidateId,
        restore: !candidate,
        pullRequested: false,
        expectedSessionId: sessionId,
      };
      const preview = await invoke<ImagePreview>("preview_image_version", {
        request,
      });
      setReview({
        preview,
        request: {
          previewId: preview.previewId,
          expectedSessionId: sessionId,
          requestId: crypto.randomUUID(),
        },
        attempted: false,
        pullAccepted: false,
      });
      if (fromDiscovery) setSetup(undefined);
    } catch (cause) {
      if (fromDiscovery) throw cause;
      setError(formatError(cause));
    } finally {
      setBusy(false);
    }
  }

  async function approvePull() {
    if (!review || busy || stale || !review.preview.pullRequired) return;
    setError("");
    setBusy(true);
    try {
      const request: ImagePreviewRequest = {
        ...scope,
        candidateId: review.preview.restoring ? undefined : review.preview.candidate.candidateId,
        restore: review.preview.restoring,
        pullRequested: true,
        expectedSessionId: review.request.expectedSessionId,
      };
      const preview = await invoke<ImagePreview>("preview_image_version", { request });
      const previousArtifact = review.preview.candidate.artifact;
      const artifact = preview.candidate.artifact;
      const sameArtifact =
        preview.generationId === review.preview.generationId &&
        artifact?.identity === previousArtifact?.identity &&
        artifact?.kind === previousArtifact?.kind &&
        artifact?.platform === previousArtifact?.platform &&
        artifact?.provenance === previousArtifact?.provenance;
      setReview({
        preview,
        request: { ...review.request, previewId: preview.previewId },
        attempted: false,
        pullAccepted: sameArtifact,
      });
      if (!sameArtifact)
        setError("The selected image or running generation changed. Review the new preview.");
    } catch (cause) {
      setError(formatError(cause));
    } finally {
      setBusy(false);
    }
  }

  async function apply(event: React.FormEvent) {
    event.preventDefault();
    if (
      !review ||
      busy ||
      (stale && !review.attempted) ||
      (review.preview.pullRequired && !review.pullAccepted)
    )
      return;
    setError("");
    setBusy(true);
    setReview({ ...review, attempted: true });
    try {
      await invoke<Operation>("apply_image_version", {
        request: review.request,
        restoring: review.preview.restoring,
      });
      onClose();
    } catch (cause) {
      setError(formatError(cause));
    } finally {
      setBusy(false);
    }
  }

  function filter(event: React.FormEvent) {
    event.preventDefault();
    const pr = pullRequest.trim();
    if (pr && (!Number.isSafeInteger(Number(pr)) || Number(pr) <= 0)) {
      setError("Use a positive pull request number.");
      return;
    }
    void load({
      sourceId: source.trim() || undefined,
      pullRequest: pr ? Number(pr) : undefined,
      commit: commit.trim() || undefined,
    });
  }

  function backToVersions() {
    setSetup(undefined);
    void load(appliedFilter);
  }

  if (setup === "container") {
    return (
      <ContainerSetup
        labId={labId}
        serviceId={serviceId}
        serviceName={command.name}
        configRevision={configRevision}
        onClose={backToVersions}
      />
    );
  }
  if (setup === "registries") {
    return (
      <RegistrySettings
        scope={scope}
        serviceName={command.name}
        configRevision={configRevision}
        onClose={backToVersions}
        onPreviewCandidate={canSwitch ? (candidate) => preview(candidate, true) : undefined}
      />
    );
  }
  if (setup === "build") {
    return (
      <LocalBuild
        scope={scope}
        serviceName={command.name}
        sessionId={sessionId}
        onClose={backToVersions}
      />
    );
  }

  return (
    <Modal
      title="Service versions"
      subtitle={command.name}
      onClose={() => {
        if (!busy) onClose();
      }}
      wide
    >
      {review ? (
        <form onSubmit={apply}>
          <div className="form-section-head">
            <div>
              <strong>
                {review.preview.restoring ? "Preview restore" : "Preview version switch"}
              </strong>
              <small>
                Lab {labId} · instance {runtime?.instanceId} · {runtime?.health ?? "unknown"} health
              </small>
            </div>
          </div>
          {error && (
            <div className="error-banner" role="alert">
              <span>{error}</span>
            </div>
          )}
          {stale && (
            <p role="status">
              The running generation changed. Return to the list for a fresh preview.
            </p>
          )}
          <div className="operation-row">
            <strong>Current image</strong>
            <ArtifactDetails artifact={review.preview.current} />
          </div>
          <div className="operation-row">
            <strong>Replacement image</strong>
            <small>
              {review.preview.candidate.candidateId} · {review.preview.candidate.sourceId}
            </small>
            <ArtifactDetails artifact={review.preview.candidate.artifact} />
          </div>
          {review.preview.pullRequired && (
            <p>
              Handy will pull the displayed digest and verify it before stopping the running
              instance.
            </p>
          )}
          <div className="modal-actions">
            <button
              type="button"
              disabled={busy}
              onClick={() => {
                setReview(undefined);
                setError("");
              }}
            >
              Back to versions
            </button>
            {review.preview.pullRequired && !review.pullAccepted && (
              <button type="button" onClick={() => void approvePull()} disabled={busy || stale}>
                Approve disclosed pull
              </button>
            )}
            <button
              type="submit"
              className="primary"
              disabled={
                busy ||
                (stale && !review.attempted) ||
                (review.preview.pullRequired && !review.pullAccepted)
              }
            >
              {busy
                ? "Submitting…"
                : review.attempted
                  ? "Retry request"
                  : review.preview.restoring
                    ? "Restore previous image"
                    : "Switch version"}
            </button>
          </div>
        </form>
      ) : (
        <form onSubmit={filter}>
          {error && (
            <div className="error-banner" role="alert">
              <span>{error}</span>
            </div>
          )}
          <div className="form-section-head">
            <div>
              <strong>Image candidates</strong>
              <small>Lab {labId}</small>
            </div>
            <button
              type="button"
              disabled={busy}
              onClick={() => void load(appliedFilter, undefined, true)}
            >
              Refresh local images
            </button>
          </div>
          <div className="manage-actions">
            <button type="button" disabled={busy} onClick={() => setSetup("container")}>
              Container source
            </button>
            <button type="button" disabled={busy} onClick={() => setSetup("registries")}>
              Configure registries
            </button>
            <button type="button" disabled={busy} onClick={() => setSetup("build")}>
              Build local image
            </button>
          </div>
          <div className="operation-row">
            <strong>Current image selection</strong>
            <ArtifactDetails artifact={page?.current} />
          </div>
          <div className="operation-row">
            <strong>Runtime · {runtime?.health ?? "unknown"} health</strong>
            {runtime?.container ? (
              <>
                <code className="connection-path">{runtime.container.imageId}</code>
                <small>
                  {runtime.container.platform} ·{" "}
                  {runtime.container.verified ? "image verified" : "verification pending"} ·{" "}
                  {runtime.managed ? "Handy owned" : "external"}
                </small>
                {runtime.container.runtimeId && (
                  <small>Container {runtime.container.runtimeId}</small>
                )}
              </>
            ) : (
              <small>No running image evidence</small>
            )}
          </div>
          {page?.previous && (
            <div className="activation-row">
              <div>
                <strong>Previous image</strong>
                <ArtifactDetails artifact={page.previous} />
              </div>
              <button type="button" disabled={busy || !canSwitch} onClick={() => void preview()}>
                Preview restore
              </button>
            </div>
          )}
          <div className="split-fields">
            <label>
              Source ID
              <input value={source} onChange={(event) => setSource(event.target.value)} />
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
            Commit
            <input value={commit} onChange={(event) => setCommit(event.target.value)} />
          </label>
          <button type="submit" disabled={busy}>
            Filter candidates
          </button>
          {busy && !page && <p role="status">Loading image candidates…</p>}
          {!busy && page?.candidates.length === 0 && <p>No image candidates match.</p>}
          {page?.candidates.map((candidate) => (
            <div key={candidate.candidateId} className="activation-row">
              <div>
                <strong>{candidate.candidateId}</strong>
                <small>
                  {availabilityLabels[candidate.availability]} · {candidate.sourceId}
                </small>
                <small>
                  {[
                    candidate.pullRequest && `PR #${candidate.pullRequest}`,
                    candidate.commit,
                    candidate.tag,
                    candidate.recordedAt > 0 && new Date(candidate.recordedAt).toLocaleDateString(),
                  ]
                    .filter(Boolean)
                    .join(" · ")}
                </small>
                <small>{evidenceLabels[candidate.evidence]}</small>
                {candidate.artifact && <ArtifactDetails artifact={candidate.artifact} />}
              </div>
              {candidate.availability === "selectable" && (
                <button
                  type="button"
                  disabled={busy || !canSwitch}
                  onClick={() => void preview(candidate)}
                >
                  Preview switch
                </button>
              )}
            </div>
          ))}
          <div className="modal-actions">
            {page?.nextCursor && (
              <button
                type="button"
                disabled={busy}
                onClick={() => void load(appliedFilter, page.nextCursor ?? undefined)}
              >
                Load more
              </button>
            )}
            <button type="button" disabled={busy} onClick={onClose}>
              Close
            </button>
          </div>
        </form>
      )}
    </Modal>
  );
}

function ArtifactDetails({ artifact }: { artifact?: ImageArtifact | null }) {
  return artifact ? (
    <>
      <code className="connection-path">{artifact.identity}</code>
      <small>
        {artifact.kind === "published" ? "Published digest" : "Local immutable image"} ·{" "}
        {artifact.platform} · {provenanceLabels[artifact.provenance]}
      </small>
    </>
  ) : (
    <small>No image selected</small>
  );
}
