import { invoke } from "@tauri-apps/api/core";
import { open, save } from "@tauri-apps/plugin-dialog";
import { useEffect, useRef, useState } from "react";
import { CancelButton, Modal } from "../../components/ui";
import { formatError } from "../../lib/runtime";
import type {
  LabCleanupPreview,
  LabCleanupResult,
  LabDetail,
  LabRecord,
  LabResource,
  LabRestorePreview,
  RecoveryReview,
} from "./types";

const json = [{ name: "Handy lab snapshot", extensions: ["json"] }];

type Review =
  | { kind: "cleanup"; preview: LabCleanupPreview; sessionId: string }
  | { kind: "restore"; preview: LabRestorePreview; sessionId: string };

export function LabSettings({
  labs,
  labId,
  sessionId,
  onSelect,
  onCreated,
  onClose,
}: {
  labs: LabRecord[];
  labId: string;
  sessionId: string;
  onSelect: (id: string) => void;
  onCreated: (lab: LabRecord) => void;
  onClose: () => void;
}) {
  const [name, setName] = useState("");
  const [createIntent, setCreateIntent] = useState<{
    name: string;
    requestId: string;
    expectedSessionId: string;
  }>();
  const [review, setReview] = useState<Review>();
  const [durableLabId, setDurableLabId] = useState<string>();
  const [restorePath, setRestorePath] = useState("");
  const [selectedServices, setSelectedServices] = useState<string[]>([]);
  const [selectionChanged, setSelectionChanged] = useState(false);
  const [detail, setDetail] = useState<LabDetail>();
  const [busy, setBusy] = useState(false);
  const [status, setStatus] = useState("");
  const [cleanup, setCleanup] = useState<LabCleanupResult>();
  const [error, setError] = useState("");
  const selected = labs.find((lab) => lab.labId === labId);
  const includeDurableData = durableLabId === labId;
  const reviewHeading = useRef<HTMLElement>(null);
  const previewId = review?.preview.previewId;
  useEffect(() => {
    if (previewId) reviewHeading.current?.focus();
  }, [previewId]);

  async function perform(action: () => Promise<void>) {
    if (busy) return;
    setBusy(true);
    setError("");
    setStatus("");
    try {
      await action();
    } catch (cause) {
      setError(formatError(cause));
    } finally {
      setBusy(false);
    }
  }

  function create(event: React.FormEvent) {
    event.preventDefault();
    const nextName = name.trim();
    if (!nextName) return;
    const intent =
      createIntent?.name === nextName
        ? createIntent
        : { name: nextName, requestId: crypto.randomUUID(), expectedSessionId: sessionId };
    setCreateIntent(intent);
    void perform(async () => {
      const lab = await invoke<LabRecord>("create_lab", {
        request: intent,
      });
      onCreated(lab);
      onSelect(lab.labId);
      setDurableLabId(undefined);
      setCreateIntent(undefined);
      setName("");
      setDetail(undefined);
      setStatus(`Created ${lab.name}`);
    });
  }

  function inspect() {
    void perform(async () => setDetail(await invoke<LabDetail>("inspect_lab", { labId })));
  }

  function previewCleanup() {
    void perform(async () => {
      const preview = await invoke<LabCleanupPreview>("preview_lab_cleanup", {
        request: { labId, expectedSessionId: sessionId, includeDurableData },
      });
      setReview({ kind: "cleanup", preview, sessionId });
    });
  }

  function exportSnapshot() {
    void perform(async () => {
      const path = await save({ filters: json, defaultPath: "handy-lab.json" });
      if (!path) return;
      await invoke("save_lab_snapshot", { labId, path });
      setStatus("Lab snapshot saved.");
    });
  }

  function previewRestore() {
    void perform(async () => {
      const path = await open({ filters: json, multiple: false });
      if (!path) return;
      setRestorePath(path);
      await loadRestore(path);
    });
  }

  async function loadRestore(path: string, serviceIds?: string[]) {
    const preview = await invoke<LabRestorePreview>("preview_lab_restore_file", {
      labId,
      path,
      selectedServiceIds: serviceIds,
      expectedSessionId: sessionId,
    });
    setSelectedServices(serviceIds ?? preview.changes.map((change) => change.serviceId));
    setSelectionChanged(false);
    setReview({ kind: "restore", preview, sessionId });
  }

  function apply(event: React.FormEvent) {
    event.preventDefault();
    if (!review || blocked(review) || (review.kind === "restore" && selectionChanged)) return;
    void perform(async () => {
      const { preview } = review;
      if (review.kind === "cleanup") {
        const result = await invoke<LabCleanupResult>("apply_lab_cleanup", {
          request: {
            previewId: preview.previewId,
            labId: preview.labId,
            expectedSessionId: review.sessionId,
            durableDataConfirmed: review.preview.includesDurableData,
          },
        });
        setCleanup(result);
      } else {
        await invoke("apply_lab_restore", {
          request: {
            previewId: preview.previewId,
            labId: preview.labId,
            expectedSessionId: review.sessionId,
          },
        });
      }
      setReview(undefined);
      setDetail(undefined);
      setStatus(
        review.kind === "cleanup" ? "Reviewed lab cleanup finished." : "Lab selections restored.",
      );
    });
  }

  return (
    <Modal
      title="Run environments"
      dirty={Boolean(name.trim())}
      busy={busy}
      subtitle={selected?.name ?? labId}
      onClose={() => {
        if (!busy) onClose();
      }}
      wide
    >
      {review ? (
        <form onSubmit={apply}>
          {error && (
            <div className="error-banner" role="alert">
              <span>{error}</span>
            </div>
          )}
          {review.kind === "cleanup" ? (
            <>
              <strong ref={reviewHeading} tabIndex={-1}>
                Review lab cleanup
              </strong>
              {review.preview.includesDurableData && (
                <p role="alert">This cleanup permanently removes durable lab data.</p>
              )}
              <div>
                <strong>Remove</strong>
                {review.preview.targets.map((item) => (
                  <div className="operation-row" key={item.resourceId}>
                    <strong>
                      {item.identity.kind} · {item.lifetime}
                    </strong>
                    <code className="connection-path">
                      {item.identity.name} · {item.identity.backendId}
                    </code>
                  </div>
                ))}
              </div>
              <Messages title="Retained resources" items={review.preview.retainedResourceIds} />
            </>
          ) : (
            <>
              <strong ref={reviewHeading} tabIndex={-1}>
                Restore lab selections
              </strong>
              <Messages
                title="Restore blockers"
                items={review.preview.blockers.map(
                  ({ kind, reference }) =>
                    `${kind} · ${typeof reference === "string" ? reference : JSON.stringify(reference)}`,
                )}
              />
              <Messages
                title="Preserved resource slots"
                items={review.preview.preservedResourceSlots}
              />
              {review.preview.changes.map((change) => (
                <div key={change.serviceId} className="operation-row">
                  <button
                    type="button"
                    role="switch"
                    aria-checked={selectedServices.includes(change.serviceId)}
                    onClick={() => {
                      setSelectedServices((ids) =>
                        ids.includes(change.serviceId)
                          ? ids.filter((id) => id !== change.serviceId)
                          : [...ids, change.serviceId],
                      );
                      setSelectionChanged(true);
                    }}
                  >
                    {change.serviceId} ·{" "}
                    {selectedServices.includes(change.serviceId) ? "Selected" : "Excluded"}
                  </button>
                  <small>Current</small>
                  <code>{JSON.stringify(change.current)}</code>
                  <small>Snapshot selection</small>
                  <code>{JSON.stringify(change.selected)}</code>
                </div>
              ))}
            </>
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
              Back to labs
            </button>
            {review.kind === "restore" && selectionChanged && (
              <button
                type="button"
                disabled={busy || selectedServices.length === 0}
                onClick={() => void perform(() => loadRestore(restorePath, selectedServices))}
              >
                Preview selected services
              </button>
            )}
            <button
              className="primary"
              type="submit"
              disabled={busy || blocked(review) || (review.kind === "restore" && selectionChanged)}
            >
              {busy
                ? "Submitting…"
                : review.kind === "cleanup"
                  ? "Confirm lab cleanup"
                  : "Restore selections"}
            </button>
          </div>
        </form>
      ) : (
        <form className="environment-manager" onSubmit={create}>
          <p className="lab-scope-help" id="lab-scope-help">
            Stacks and recipes are shared across labs. Each lab has its own runs and logs. Switching
            labs leaves running services alone.
          </p>
          {error && (
            <div className="error-banner" role="alert">
              <span>{error}</span>
            </div>
          )}
          {status && <p role="status">{status}</p>}
          {cleanup && cleanup.labId === labId && (
            <Messages
              title="Cleanup results"
              items={cleanup.outcomes.map(
                ([id, result]) =>
                  `${id} · ${result.state}${result.reason ? ` · ${result.reason}` : ""}`,
              )}
            />
          )}
          <div className="environment-section">
            <div className="environment-actions">
              <label>
                Selected run environment
                <select
                  aria-describedby="lab-scope-help"
                  value={labId}
                  disabled={busy}
                  onChange={(event) => {
                    onSelect(event.target.value);
                    setDurableLabId(undefined);
                    setDetail(undefined);
                    setError("");
                    setStatus("");
                  }}
                >
                  {labs.map((lab) => (
                    <option key={lab.labId} value={lab.labId}>
                      {lab.name}
                    </option>
                  ))}
                </select>
              </label>
              <button type="button" disabled={busy} onClick={inspect}>
                Inspect resources
              </button>
            </div>
            {selected && (
              <small>
                Namespace {selected.namespace} · ID {selected.labId}
              </small>
            )}
            <div className="environment-actions">
              <button type="button" disabled={busy} onClick={exportSnapshot}>
                Export lab snapshot
              </button>
              <button type="button" disabled={busy} onClick={previewRestore}>
                Preview snapshot restore
              </button>
            </div>
          </div>
          <div className="environment-cleanup">
            <button
              type="button"
              role="switch"
              aria-checked={includeDurableData}
              disabled={busy}
              onClick={() => setDurableLabId(includeDurableData ? undefined : labId)}
            >
              Include durable data in cleanup preview · {includeDurableData ? "On" : "Off"}
            </button>
            <button type="button" disabled={busy} onClick={previewCleanup}>
              Preview cleanup
            </button>
          </div>
          {detail?.recovery?.length ? (
            <Recovery
              key={labId}
              findings={detail.recovery}
              busy={busy}
              onConfirm={(resourceId) => {
                void perform(async () => {
                  await invoke("confirm_process_stopped", {
                    labId,
                    resourceId,
                    expectedSessionId: sessionId,
                    expectedManifestRevision: detail.manifest.revision,
                  });
                  setDetail(await invoke<LabDetail>("inspect_lab", { labId }));
                  setStatus("Process review cleared. No command was run.");
                });
              }}
            />
          ) : null}
          {detail && (
            <Resources
              title={`Manifest revision ${detail.manifest.revision}`}
              items={Object.values(detail.manifest.resources)}
            />
          )}
          <div className="environment-create">
            <label>
              New lab name
              <input required value={name} onChange={(event) => setName(event.target.value)} />
            </label>
            <button className="primary" type="submit" disabled={busy || !name.trim()}>
              Create lab
            </button>
          </div>
          <div className="modal-actions">
            <CancelButton label="Close" disabled={busy} />
          </div>
        </form>
      )}
    </Modal>
  );
}

function blocked(review: Review) {
  return review.kind === "cleanup"
    ? review.preview.targets.length === 0
    : review.preview.blockers.length > 0;
}

function Resources({ title, items }: { title: string; items: LabResource[] }) {
  if (!items.length) return null;
  return (
    <div>
      <strong>{title}</strong>
      {items.length ? (
        items.map((resource) => (
          <div className="operation-row" key={resource.id}>
            <strong>
              {resource.kind} · {resource.lifetime} · {resource.state.state}
            </strong>
            <code>{resource.state.identity?.backendId ?? resource.intendedName}</code>
          </div>
        ))
      ) : (
        <p>None</p>
      )}
    </div>
  );
}

function Messages({ title, items }: { title: string; items: string[] }) {
  if (!items.length) return null;
  return (
    <div>
      <strong>{title}</strong>
      <ul>
        {items.map((message) => (
          <li key={message}>{message}</li>
        ))}
      </ul>
    </div>
  );
}

const recoveryLabels: Record<RecoveryReview["observation"], string> = {
  checking: "Checking Docker",
  exactRunning: "Running at startup",
  exactStopped: "Stopped at startup",
  missing: "Missing at startup",
  changed: "Identity mismatch",
  mountsUnverified: "Unverified mounts",
  unknownIdentity: "Unknown container",
  processUnknown: "Check local process",
  unavailable: "Docker unavailable",
};

function Recovery({
  findings,
  busy,
  onConfirm,
}: {
  findings: RecoveryReview[];
  busy: boolean;
  onConfirm: (resourceId: string) => void;
}) {
  const [verified, setVerified] = useState<string>();
  return (
    <section aria-label="Recovery review">
      <strong>Review interrupted runs</strong>
      <p className="lab-scope-help">
        Handy checked these records at startup. It did not take control of any containers or replay
        commands. Cleanup checks ownership again before removing anything.
      </p>
      {findings.map((finding) => (
        <div className="operation-row" key={finding.resourceId}>
          <strong>
            {finding.serviceId ?? "Unidentified service"} · {recoveryLabels[finding.observation]}
          </strong>
          <span>{finding.nextStep}</span>
          <code>{finding.resourceId}</code>
          {finding.observation === "processUnknown" && (
            <div className="manage-actions">
              <button
                type="button"
                role="switch"
                aria-checked={verified === finding.resourceId}
                disabled={busy}
                onClick={() =>
                  setVerified(verified === finding.resourceId ? undefined : finding.resourceId)
                }
              >
                I verified {finding.serviceId ?? "this process"} has stopped ·{" "}
                {verified === finding.resourceId ? "On" : "Off"}
              </button>
              <button
                type="button"
                disabled={busy || verified !== finding.resourceId}
                onClick={() => onConfirm(finding.resourceId)}
              >
                Clear process review
              </button>
            </div>
          )}
        </div>
      ))}
    </section>
  );
}
