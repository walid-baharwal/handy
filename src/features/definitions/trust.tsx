import { useEffect, useState } from "react";
import { api } from "../../api";
import { Modal } from "../../components/ui";
import { formatError } from "../../lib/runtime";
import type { DefinitionTrustReview } from "../../types";

export function TrustReview({
  serviceId,
  serviceName,
  sessionId,
  configRevision,
  onClose,
}: {
  serviceId: string;
  serviceName: string;
  sessionId: string;
  configRevision: number;
  onClose: () => void;
}) {
  const [review, setReview] = useState<DefinitionTrustReview>();
  const [error, setError] = useState("");
  const [approving, setApproving] = useState(false);
  useEffect(() => {
    let disposed = false;
    void api.reviewDefinitionTrust(serviceId).then(
      (review) => {
        if (!disposed) setReview(review);
      },
      (cause: unknown) => {
        if (!disposed) setError(formatError(cause));
      },
    );
    return () => {
      disposed = true;
    };
  }, [serviceId]);

  const stale =
    review && (review.sessionId !== sessionId || review.configRevision !== configRevision);
  return (
    <Modal
      title="Review execution"
      subtitle={serviceName}
      onClose={() => {
        if (!approving) onClose();
      }}
    >
      <form
        className="service-editor"
        onSubmit={async (event) => {
          event.preventDefault();
          if (!review || stale || approving || review.approved) return;
          setApproving(true);
          setError("");
          try {
            await api.approveDefinitionTrust(review);
            onClose();
          } catch (cause) {
            setError(formatError(cause));
          } finally {
            setApproving(false);
          }
        }}
      >
        {error && (
          <div className="error-banner" role="alert">
            <span>{error}</span>
          </div>
        )}
        {stale && (
          <div className="error-banner" role="status">
            <span>
              The configuration changed. Reopen the review to check the current execution settings.
            </span>
          </div>
        )}
        {review ? (
          <div>
            <div className="operation-row">
              <strong>Execution revision {review.executionRevision}</strong>
              <small>{review.execution.kind}</small>
            </div>
            <ExecutionValue label="Working directory" value={review.workingDirectory} />
            <ExecutionValue label="Start" value={review.execution.start} />
            <ExecutionValue label="Status probe" value={review.execution.status} />
            <ExecutionValue label="Cleanup" value={review.execution.cleanup} />
          </div>
        ) : (
          !error && <p role="status">Loading execution settings…</p>
        )}
        <div className="modal-actions">
          <button type="button" onClick={onClose} disabled={approving}>
            Close
          </button>
          <button
            className="primary"
            type="submit"
            disabled={!review || stale || approving || review.approved}
          >
            {approving ? "Approving…" : "Approve execution"}
          </button>
        </div>
      </form>
    </Modal>
  );
}

function ExecutionValue({ label, value }: { label: string; value: unknown }) {
  return (
    <div className="operation-row">
      <strong>{label}</strong>
      <code className="connection-path">{JSON.stringify(value) ?? "—"}</code>
    </div>
  );
}
