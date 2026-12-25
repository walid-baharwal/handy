import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { api } from "../../api";
import { formatError } from "../../lib/runtime";
import type { DefinitionPreview } from "../../types";

export interface DefinitionEditorProps {
  initialRevision: number;
  configRevision: number;
  sessionId: string;
  onApplied: () => void;
}

interface Review<T = DefinitionPreview> {
  preview: T;
  requestId: string;
  attempted: boolean;
}

export function useDefinitionReview<
  T,
  P extends Pick<
    DefinitionPreview,
    "previewId" | "sessionId" | "configRevision"
  > = DefinitionPreview,
>(
  editor: DefinitionEditorProps,
  previewChange: (draft: T, revision: number) => Promise<P>,
  draftKey: string,
) {
  const currentDraft = useRef(draftKey);
  useLayoutEffect(() => {
    currentDraft.current = draftKey;
  }, [draftKey]);
  const [base, setBase] = useState({
    revision: editor.initialRevision,
    sessionId: editor.sessionId,
  });
  const [review, setReview] = useState<Review<P>>();
  const [previewing, setPreviewing] = useState(false);
  const [applying, setApplying] = useState(false);
  const [error, setError] = useState("");

  async function preview(draft: T) {
    if (
      previewing ||
      base.revision !== editor.configRevision ||
      base.sessionId !== editor.sessionId
    )
      return;
    setError("");
    setPreviewing(true);
    try {
      const preview = await previewChange(draft, base.revision);
      if (currentDraft.current !== draftKey) {
        setError("The draft changed while the preview was loading. Preview the latest changes.");
        return;
      }
      setReview({ preview, requestId: crypto.randomUUID(), attempted: false });
    } catch (cause) {
      setError(formatError(cause));
    } finally {
      setPreviewing(false);
    }
  }

  async function apply() {
    if (!review || applying) return;
    setError("");
    setApplying(true);
    setReview({ ...review, attempted: true });
    try {
      await api.applyDefinition({
        previewId: review.preview.previewId,
        expectedSessionId: review.preview.sessionId,
        expectedConfigRevision: review.preview.configRevision,
        requestId: review.requestId,
      });
      editor.onApplied();
    } catch (cause) {
      setError(formatError(cause));
    } finally {
      setApplying(false);
    }
  }

  const stale = review
    ? review.preview.sessionId !== editor.sessionId ||
      review.preview.configRevision !== editor.configRevision
    : base.revision !== editor.configRevision || base.sessionId !== editor.sessionId;
  return {
    preview,
    previewing,
    applying,
    error,
    stale,
    review,
    apply,
    back: () => {
      setReview(undefined);
      setError("");
    },
    useLatestRevision: () => {
      setBase({ revision: editor.configRevision, sessionId: editor.sessionId });
      setError("");
    },
  };
}

export function EditConflict({
  revision,
  onReviewLatest,
}: {
  revision: number;
  onReviewLatest: () => void;
}) {
  return (
    <div className="error-banner" role="status">
      <span>A newer configuration is available. Your draft is still open.</span>
      <button type="button" onClick={onReviewLatest}>
        Use revision {revision} for preview
      </button>
    </div>
  );
}

export function DefinitionReview({
  review,
  stale,
  applying,
  error,
  onBack,
  onApply,
}: {
  review: Review;
  stale: boolean;
  applying: boolean;
  error: string;
  onBack: () => void;
  onApply: () => Promise<void>;
}) {
  const heading = useRef<HTMLHeadingElement>(null);
  useEffect(() => heading.current?.focus(), []);
  const { preview } = review;

  return (
    <form
      className="service-editor"
      onSubmit={(event) => {
        event.preventDefault();
        void onApply();
      }}
    >
      <div className="form-section-head">
        <div>
          <h3 ref={heading} tabIndex={-1}>
            Preview changes
          </h3>
          <small>Configuration revision {preview.configRevision}</small>
        </div>
      </div>
      {stale && (
        <div className="error-banner" role="status">
          <span>This preview is stale. Return to the draft to review the latest revision.</span>
        </div>
      )}
      {error && (
        <div className="error-banner" role="alert">
          <span>{error}</span>
        </div>
      )}
      <div>
        {preview.diff.length === 0 && <p>No definition changes.</p>}
        {preview.diff.map(({ field, before, after }) => (
          <div className="operation-row" key={field}>
            <strong>{field}</strong>
            <small>Before</small>
            <code className="connection-path">{JSON.stringify(before) ?? "—"}</code>
            <small>After</small>
            <code className="connection-path">{JSON.stringify(after) ?? "—"}</code>
          </div>
        ))}
      </div>
      {preview.missingBindings.length > 0 && (
        <div>
          <strong>Missing bindings</strong>
          <ul>
            {preview.missingBindings.map((binding) => (
              <li key={binding}>{binding}</li>
            ))}
          </ul>
        </div>
      )}
      {preview.affectedActiveInstances.length > 0 && (
        <div>
          <strong>Affected running instances</strong>
          <ul>
            {preview.affectedActiveInstances.map((id) => (
              <li key={id}>{id}</li>
            ))}
          </ul>
        </div>
      )}
      {preview.trustChanges.length > 0 && (
        <div>
          <strong>Execution approval</strong>
          <ul>
            {preview.trustChanges.map((change) => (
              <li key={change.serviceId}>
                {change.serviceId} · revision {change.executionRevision} ·{" "}
                {change.approved ? "approved" : "review required"}
              </li>
            ))}
          </ul>
        </div>
      )}
      <div className="modal-actions">
        <button type="button" disabled={applying} onClick={onBack}>
          Back to draft
        </button>
        <button
          className="primary"
          type="submit"
          disabled={applying || (stale && !review.attempted)}
        >
          {applying ? "Applying…" : review.attempted ? "Retry apply" : "Apply changes"}
        </button>
      </div>
    </form>
  );
}
