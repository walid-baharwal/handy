import { invoke } from "@tauri-apps/api/core";
import { useEffect, useRef, useState } from "react";
import { Modal } from "../../components/ui";
import { formatBytes, formatCpu } from "../../lib/resources";
import { formatError } from "../../lib/runtime";
import type { HandyCommand, Operation, RuntimeEntry } from "../../types";
import { LocalBuild } from "../execution/build";
import {
  ConnectivityDetails,
  formatConnectivityError,
  getContainerConnectivity,
} from "../execution/connectivity";
import { ContainerSetup } from "../execution/container";
import { ContainerInputScope, LocalContainerSettings } from "../execution/localSettings";
import type { ContainerSettingsSummary, LocalImageApproval } from "../execution/localSettingsTypes";
import { RegistrySettings } from "../execution/registries";
import type { ConnectivityView } from "../execution/types";
import type { LabRecord } from "../labs/types";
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
  configRevision: number;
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
  labs,
  runtime,
  sessionId,
  configRevision,
  initialSetup,
  onClose,
}: {
  command: HandyCommand;
  labId: string;
  labs: LabRecord[];
  runtime?: RuntimeEntry;
  sessionId: string;
  configRevision: number;
  initialSetup?: "localSettings";
  onClose: () => void;
}) {
  const serviceId = command.id;
  const labName = labs.find((lab) => lab.labId === labId)?.name ?? labId;
  const scope: ImageScope = { labId, serviceId };
  const [page, setPage] = useState<ImagePage>();
  const [appliedFilter, setAppliedFilter] = useState<ImageFilter>({});
  const [source, setSource] = useState("");
  const [pullRequest, setPullRequest] = useState("");
  const [commit, setCommit] = useState("");
  const [busy, setBusy] = useState(true);
  const [error, setError] = useState("");
  const [review, setReview] = useState<SwitchReview>();
  const [setup, setSetup] = useState<
    "container" | "registries" | "build" | "localSettings" | undefined
  >(initialSetup);
  const [imageApproval, setImageApproval] = useState<LocalImageApproval>();
  const [notice, setNotice] = useState("");
  const [connectivity, setConnectivity] = useState<ConnectivityView>();
  const [connectivityError, setConnectivityError] = useState("");
  const [serviceSettings, setServiceSettings] = useState<ContainerSettingsSummary>();
  const canSwitch =
    runtime?.managed &&
    runtime.status === "running" &&
    Boolean(runtime.generationId) &&
    runtime.container?.verified === true;
  const stale =
    review &&
    (review.request.expectedSessionId !== sessionId ||
      review.preview.generationId !== runtime?.generationId ||
      review.configRevision !== configRevision);
  const limits = review?.preview.appliedLimits;
  const reviewHeading = useRef<HTMLElement>(null);
  const previewId = review?.preview.previewId;
  useEffect(() => {
    if (previewId) reviewHeading.current?.focus();
  }, [previewId]);

  // biome-ignore lint/correctness/useExhaustiveDependencies: Refresh live settings after edits, replacements, restarts and reconnection.
  useEffect(() => {
    let disposed = false;
    void getContainerConnectivity(labId, serviceId).then(
      (view) => {
        if (disposed) return;
        setConnectivity(view);
        setConnectivityError("");
      },
      (cause: unknown) => {
        if (disposed) return;
        setConnectivity(undefined);
        const noSource =
          cause &&
          typeof cause === "object" &&
          "code" in cause &&
          cause.code === "TARGET_NOT_FOUND";
        setConnectivityError(noSource ? "" : formatConnectivityError(cause));
      },
    );
    void invoke<ContainerSettingsSummary>("get_container_settings_summary", {
      labId,
      serviceId,
    }).then(
      (summary) => {
        if (!disposed) setServiceSettings(summary);
      },
      () => {
        if (!disposed) setServiceSettings(undefined);
      },
    );
    return () => {
      disposed = true;
    };
  }, [labId, serviceId, configRevision, sessionId, runtime?.generationId, runtime?.status]);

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
    setNotice("");
    setImageApproval(undefined);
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
        configRevision,
      });
      if (fromDiscovery) setSetup(undefined);
    } catch (cause) {
      if (
        cause &&
        typeof cause === "object" &&
        "code" in cause &&
        (cause.code === "LOCAL_INPUT_APPROVAL_REQUIRED" || cause.code === "LOCAL_INPUT_CHANGED")
      ) {
        setImageApproval(candidate ? { candidateId: candidate.candidateId } : { restore: true });
        setError(
          cause.code === "LOCAL_INPUT_CHANGED"
            ? "An approved local input changed. Review the current settings and this image’s access."
            : "Review and approve this exact image’s access to the lab service settings.",
        );
        if (fromDiscovery) setSetup(undefined);
        return;
      }
      if (fromDiscovery) throw cause;
      setError(formatConnectivityError(cause));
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
      const sameScope =
        preview.generationId === review.preview.generationId &&
        preview.readinessDeadlineMs === review.preview.readinessDeadlineMs &&
        artifact?.identity === previousArtifact?.identity &&
        artifact?.kind === previousArtifact?.kind &&
        artifact?.platform === previousArtifact?.platform &&
        artifact?.provenance === previousArtifact?.provenance &&
        JSON.stringify(preview.connectivity) === JSON.stringify(review.preview.connectivity) &&
        preview.appliedLimits?.cpuMillicores === review.preview.appliedLimits?.cpuMillicores &&
        preview.appliedLimits?.memoryBytes === review.preview.appliedLimits?.memoryBytes &&
        preview.serviceSettings?.revision === review.preview.serviceSettings?.revision;
      setReview({
        preview,
        request: { ...review.request, previewId: preview.previewId },
        attempted: false,
        pullAccepted: sameScope,
        configRevision,
      });
      if (!sameScope) setError("The replacement details changed. Review the new preview.");
    } catch (cause) {
      setError(formatConnectivityError(cause));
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
      setError(formatConnectivityError(cause));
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

  if (setup === "localSettings") {
    return (
      <LocalContainerSettings
        labId={labId}
        labName={labName}
        serviceId={serviceId}
        serviceName={command.name}
        sessionId={sessionId}
        configRevision={configRevision}
        approval={imageApproval}
        onClose={backToVersions}
        onApplied={() => {
          setNotice(
            imageApproval
              ? "Image access approved. Request a fresh switch or restore preview."
              : "Lab service settings saved.",
          );
          setImageApproval(undefined);
          backToVersions();
        }}
      />
    );
  }

  if (setup === "container") {
    return (
      <ContainerSetup
        labId={labId}
        labName={labName}
        labs={labs}
        connectivity={connectivity}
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
        <form className="service-editor" onSubmit={apply}>
          <div className="form-section-head">
            <div>
              <strong ref={reviewHeading} tabIndex={-1}>
                {review.preview.restoring ? "Preview restore" : "Preview version switch"}
              </strong>
              <small>
                {labName} · Health · {runtime?.health ?? "unknown"}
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
              The running generation or configuration changed. Return to the list for a fresh
              preview.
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
          {review.preview.connectivity && (
            <ConnectivityDetails connectivity={review.preview.connectivity} labName={labName} />
          )}
          {review.preview.serviceSettings && (
            <ContainerInputScope settings={review.preview.serviceSettings} />
          )}
          <div className="operation-row">
            <strong>Replacement scope</strong>
            <small>
              Only this service is replaced.{" "}
              {review.preview.readinessDeadlineMs
                ? `Handy waits up to ${review.preview.readinessDeadlineMs / 1000} s after launch for readiness. If the check times out, review logs or choose Preview restore.`
                : "No readiness probe is configured. Success confirms launch only."}
            </small>
            <small>Restoring an image does not restore database contents.</small>
            {limits ? (
              <small>
                Preserved limits ·{" "}
                {limits.cpuMillicores == null
                  ? "CPU unset"
                  : `${formatCpu(limits.cpuMillicores)} CPU`}{" "}
                ·{" "}
                {limits.memoryBytes == null
                  ? "memory unset"
                  : `${formatBytes(limits.memoryBytes)} memory`}
              </small>
            ) : (
              <small>No CPU or memory limits reported in the preview.</small>
            )}
            {review.preview.connectivity?.mode === "internalBridge" && (
              <small>
                Open connections to this service can drop briefly. Peers can reconnect using the
                same DNS alias.
              </small>
            )}
            <small>
              If cleanup is pending, select Manage beside Run environment and inspect retained
              resources before retrying.
            </small>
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
        <form className="service-editor" onSubmit={filter}>
          {notice && <p role="status">{notice}</p>}
          {error && (
            <div className="error-banner" role="alert">
              <span>{error}</span>
            </div>
          )}
          {imageApproval && (
            <button type="button" disabled={busy} onClick={() => setSetup("localSettings")}>
              Review required image access
            </button>
          )}
          <div className="form-section-head">
            <div>
              <strong>Image candidates</strong>
              <small>Lab {labName}</small>
            </div>
            <button
              type="button"
              disabled={busy}
              onClick={() => void load(appliedFilter, undefined, true)}
            >
              Refresh local images
            </button>
          </div>
          <div className="manage-actions image-setup-actions">
            <button type="button" disabled={busy} onClick={() => setSetup("container")}>
              Container source
            </button>
            <button
              type="button"
              disabled={busy}
              onClick={() => {
                setImageApproval(undefined);
                setSetup("localSettings");
              }}
            >
              Lab service settings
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
            <strong>Health · {runtime?.health ?? "unknown"}</strong>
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
                {!connectivity && runtime.container.networkAlias && (
                  <small>Verified DNS alias {runtime.container.networkAlias}</small>
                )}
                {runtime.container.gatewayPort != null && (
                  <small>Verified host listener · 127.0.0.1:{runtime.container.gatewayPort}</small>
                )}
              </>
            ) : (
              <small>No running image evidence</small>
            )}
          </div>
          {connectivity && <ConnectivityDetails connectivity={connectivity} labName={labName} />}
          {connectivityError && (
            <p role="status">Network status unavailable · {connectivityError}</p>
          )}
          {serviceSettings?.revision != null && <ContainerInputScope settings={serviceSettings} />}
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
