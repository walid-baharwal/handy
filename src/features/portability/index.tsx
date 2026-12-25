import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { open, save } from "@tauri-apps/plugin-dialog";
import { Modal, CancelButton } from "../../components/ui";
import { formatError } from "../../lib/runtime";
import "./portable.css";
import type { Config } from "../../types";
import type {
  ExportPreview,
  ImportApplied,
  ImportPreview,
  MissingPortableBinding,
  PortableNotice,
  PortableTarget,
} from "./types";

const fileTypes = [{ name: "Handy portable recipe", extensions: ["json"] }];

export function ExportPortable({
  target,
  targetName,
  sessionId,
  configRevision,
  onClose,
}: {
  target: PortableTarget;
  targetName: string;
  sessionId: string;
  configRevision: number;
  onClose: () => void;
}) {
  const [attempt, retry] = useState(0);
  const [preview, setPreview] = useState<ExportPreview>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const { kind, id } = target;
  const stale =
    preview && (preview.sessionId !== sessionId || preview.configRevision !== configRevision);

  useEffect(() => {
    let disposed = false;
    void invoke<ExportPreview>("preview_portable_export", {
      target: { kind, id },
    }).then(
      (result) => {
        if (!disposed) setPreview(result);
      },
      (cause: unknown) => {
        if (!disposed) setError(formatError(cause));
      },
    );
    return () => {
      disposed = true;
    };
  }, [kind, id, attempt]);

  async function saveBundle(event: React.FormEvent) {
    event.preventDefault();
    if (!preview || busy || stale) return;
    setError("");
    setBusy(true);
    try {
      const path = await save({ filters: fileTypes, defaultPath: "handy-recipe.json" });
      if (!path) return;
      await invoke("save_portable_export", {
        path,
        target,
        expectedSessionId: preview.sessionId,
        expectedConfigRevision: preview.configRevision,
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
      title="Export portable recipe"
      subtitle={targetName}
      onClose={() => {
        if (!busy) onClose();
      }}
      wide
    >
      <form className="decision-review portable-review" onSubmit={saveBundle}>
        {error && (
          <div className="error-banner" role="alert">
            <span>{error}</span>
          </div>
        )}
        {stale && <p role="status">Configuration changed. Review the latest definitions.</p>}
        {(stale || error) && (
          <button
            type="button"
            disabled={busy}
            onClick={() => {
              setError("");
              setPreview(undefined);
              retry(attempt + 1);
            }}
          >
            Refresh preview
          </button>
        )}
        {!preview && !error && <p role="status">Preparing the portable bundle…</p>}
        {preview && (
          <>
            <NoticeList title="Omitted from the bundle" notices={preview.omissions} />
            <BindingList items={preview.missingBindings} />
            <details className="operation-history review-section">
              <summary>Portable JSON</summary>
              <pre className="portable-json" role="region" tabIndex={0} aria-label="Portable JSON">
                <code>{JSON.stringify(preview.bundle, null, 2)}</code>
              </pre>
            </details>
          </>
        )}
        <div className="modal-actions">
          <CancelButton label="Cancel" disabled={busy} />
          <button type="submit" className="primary" disabled={!preview || busy || stale}>
            {busy ? "Saving…" : "Save portable bundle"}
          </button>
        </div>
      </form>
    </Modal>
  );
}

interface ImportReview {
  preview: ImportPreview;
  requestId: string;
  attempted: boolean;
}

export function ImportPortable({
  config,
  sessionId,
  configRevision,
  onClose,
  onReviewStacks,
}: {
  config: Config;
  sessionId: string;
  configRevision: number;
  onClose: () => void;
  onReviewStacks: () => void;
}) {
  const [path, setPath] = useState("");
  const [applied, setApplied] = useState<ImportApplied>();
  const [review, setReview] = useState<ImportReview>();
  const [mapping, setMapping] = useState<Record<string, string>>({});
  const [mappingChanged, setMappingChanged] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const stale =
    review &&
    (review.preview.sessionId !== sessionId || review.preview.configRevision !== configRevision);

  async function previewFile(input: string, reuse: Record<string, string>) {
    const preview = await invoke<ImportPreview>("preview_portable_import_file", {
      path: input,
      reuse: Object.entries(reuse).map(([bundleId, localId]) => ({ bundleId, localId })),
    });
    setReview({ preview, requestId: crypto.randomUUID(), attempted: false });
    setMappingChanged(false);
  }

  async function chooseFile() {
    if (busy) return;
    setBusy(true);
    setError("");
    try {
      const selected = await open({ filters: fileTypes, multiple: false });
      if (!selected) return;
      setPath(selected);
      setReview(undefined);
      setMapping({});
      await previewFile(selected, {});
    } catch (cause) {
      setError(formatError(cause));
    } finally {
      setBusy(false);
    }
  }

  async function revise() {
    if (!path || busy) return;
    setBusy(true);
    setError("");
    try {
      await previewFile(path, Object.fromEntries(Object.entries(mapping).filter(([, id]) => id)));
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
      mappingChanged ||
      (stale && !review.attempted) ||
      Boolean(review.preview.conflicts?.length)
    )
      return;
    setError("");
    setBusy(true);
    setReview({ ...review, attempted: true });
    try {
      const result = await invoke<ImportApplied>("apply_portable_import", {
        request: {
          previewId: review.preview.previewId,
          expectedSessionId: review.preview.sessionId,
          expectedConfigRevision: review.preview.configRevision,
          requestId: review.requestId,
        },
      });
      setApplied(result);
    } catch (cause) {
      setError(formatError(cause));
    } finally {
      setBusy(false);
    }
  }

  if (applied && review) {
    return (
      <Modal
        title="Recipe imported"
        subtitle="Connect the recipient’s local resources before running."
        onClose={onClose}
        wide
      >
        <form
          className="decision-review portable-review"
          onSubmit={(event) => event.preventDefault()}
        >
          <section className="review-section">
            <h3>Imported definitions</h3>
            {[...review.preview.additions, ...review.preview.reused].map((definition) => (
              <div className="operation-row" key={definition.bundleId}>
                <strong>
                  {definition.name} · {definition.kind}
                </strong>
                <small>Local ID {applied.mapping[definition.bundleId]}</small>
              </div>
            ))}
          </section>
          <BindingList items={review.preview.missingBindings} />
          <p>
            Use Stacks to choose local folders, set executables, and review execution. Image and
            worktree settings are in Versions and Bindings.
          </p>
          <div className="modal-actions">
            <button type="button" onClick={onClose}>
              Done
            </button>
            <button type="button" className="primary" onClick={onReviewStacks}>
              Open imported stacks
            </button>
          </div>
        </form>
      </Modal>
    );
  }

  return (
    <Modal
      dirty={mappingChanged || Object.values(mapping).some(Boolean)}
      busy={busy}
      title="Import portable recipe"
      subtitle="Review local mappings before applying."
      onClose={() => {
        if (!busy) onClose();
      }}
      wide
    >
      <form className="decision-review portable-review" onSubmit={apply}>
        {error && (
          <div className="error-banner" role="alert">
            <span>{error}</span>
          </div>
        )}
        {stale && <p role="status">Configuration changed. Preview the selected bundle again.</p>}
        <section className="review-section portable-source">
          <button type="button" disabled={busy} onClick={() => void chooseFile()}>
            Choose JSON bundle…
          </button>
          {path && <code className="connection-path">{path}</code>}
        </section>
        {review && (
          <>
            <section className="review-section">
              <h3>Local definitions</h3>
              {[...review.preview.additions, ...review.preview.reused].map((definition) => {
                if (definition.kind === "binding") {
                  return (
                    <div className="operation-row" key={definition.bundleId}>
                      <strong>{definition.name}</strong>
                      <small>Local binding</small>
                    </div>
                  );
                }
                const existing =
                  definition.kind === "service"
                    ? config.commands
                    : definition.kind === "recipe"
                      ? config.groups
                      : config.projects;
                return (
                  <label key={definition.bundleId}>
                    {definition.name} · {definition.kind}
                    <select
                      disabled={busy}
                      value={
                        mapping[definition.bundleId] ??
                        (review.preview.reused.some((item) => item.bundleId === definition.bundleId)
                          ? definition.localId
                          : "")
                      }
                      onChange={(event) => {
                        const id = event.target.value;
                        setMapping((previous) => ({ ...previous, [definition.bundleId]: id }));
                        setMappingChanged(true);
                      }}
                    >
                      <option value="">Create a new local definition</option>
                      {Object.values(existing).map((item) => (
                        <option value={item.id} key={item.id}>
                          {item.name}
                        </option>
                      ))}
                    </select>
                  </label>
                );
              })}
            </section>
            <NoticeList title="Conflicts" notices={review.preview.conflicts ?? []} />
            <NoticeList title="Omitted fields" notices={review.preview.omissions ?? []} />
            <BindingList items={review.preview.missingBindings} />
          </>
        )}
        <div className="modal-actions">
          <CancelButton label="Cancel" disabled={busy} />
          {review && (mappingChanged || stale) && (
            <button type="button" disabled={busy} onClick={() => void revise()}>
              Preview mappings again
            </button>
          )}
          <button
            type="submit"
            className="primary"
            disabled={
              busy ||
              !review ||
              mappingChanged ||
              (stale && !review.attempted) ||
              Boolean(review.preview.conflicts?.length)
            }
          >
            {busy ? "Working…" : review?.attempted ? "Retry import" : "Apply import"}
          </button>
        </div>
      </form>
    </Modal>
  );
}

function NoticeList({ title, notices }: { title: string; notices: PortableNotice[] }) {
  return notices.length > 0 ? (
    <section className="review-section">
      <h3>{title}</h3>
      <ul>
        {notices.map((notice) => (
          <li key={`${notice.kind}:${notice.id}:${notice.message}`}>{notice.message}</li>
        ))}
      </ul>
    </section>
  ) : null;
}

function BindingList({ items }: { items: MissingPortableBinding[] }) {
  return items.length > 0 ? (
    <section className="review-section">
      <h3>Local bindings required</h3>
      <ul>
        {items.map((binding) => (
          <li key={binding.id}>
            {binding.name} · {binding.kind}
          </li>
        ))}
      </ul>
    </section>
  ) : null;
}
