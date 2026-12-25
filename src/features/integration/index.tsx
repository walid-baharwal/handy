import { useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { Modal, CancelButton } from "../../components/ui";
import { formatError } from "../../lib/runtime";
import { ReceiptDetails, ScenarioReview } from "./review";
import type { IntegrationPreview, IntegrationReceipt } from "./types";

const SCENARIO_BYTES = 128 * 1024;

interface DraftReview {
  preview: IntegrationPreview;
  requestId: string;
  attempted: boolean;
}

export function IntegrationSettings({
  labId,
  sessionId,
  configRevision,
  onClose,
}: {
  labId: string;
  sessionId: string;
  configRevision: number;
  onClose: () => void;
}) {
  const [text, setText] = useState("");
  const [lookupId, setLookupId] = useState("");
  const [token, setToken] = useState("");
  const [review, setReview] = useState<DraftReview>();
  const [receipt, setReceipt] = useState<IntegrationReceipt>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const stale =
    review &&
    (review.preview.configRevision !== configRevision ||
      review.preview.sessionId !== sessionId ||
      review.preview.review.scenario.labId !== labId);

  async function perform(action: () => Promise<void>) {
    if (busy) return;
    setError("");
    setBusy(true);
    try {
      await action();
    } catch (cause) {
      setError(formatError(cause));
    } finally {
      setBusy(false);
    }
  }

  function preview(event: React.FormEvent) {
    event.preventDefault();
    void perform(async () => {
      if (new TextEncoder().encode(text).length > SCENARIO_BYTES) {
        throw Error("Scenario JSON exceeds 128 KiB.");
      }
      const scenario: unknown = JSON.parse(text);
      if (
        !scenario ||
        typeof scenario !== "object" ||
        Array.isArray(scenario) ||
        !("labId" in scenario)
      ) {
        throw Error("Provide a scenario JSON object with the selected lab ID.");
      }
      if (scenario.labId !== labId) {
        throw Error(`Use the selected lab ID ${labId} in this scenario.`);
      }
      const preview = await invoke<IntegrationPreview>("preview_integration_check", { scenario });
      setReview({ preview, requestId: crypto.randomUUID(), attempted: false });
      setToken("");
    });
  }

  function apply(event: React.FormEvent) {
    event.preventDefault();
    if (
      busy ||
      !review ||
      !token ||
      review.preview.review.blockers.length > 0 ||
      (stale && !review.attempted)
    )
      return;
    const syntheticBearer = token;
    setToken("");
    setReview({ ...review, attempted: true });
    void perform(async () => {
      const result = await invoke<IntegrationReceipt>("apply_integration_check", {
        request: {
          previewId: review.preview.previewId,
          expectedSessionId: review.preview.sessionId,
          expectedConfigRevision: review.preview.configRevision,
          requestId: review.requestId,
          syntheticBearer,
        },
      });
      setReceipt(result);
    });
  }

  function lookup(requestId: string) {
    const id = requestId.trim();
    if (!id) return;
    void perform(async () => {
      const result = await invoke<IntegrationReceipt>("get_integration_receipt", { requestId: id });
      setReceipt(result);
    });
  }

  return (
    <Modal
      dirty={!receipt && !!text.trim()}
      busy={busy}
      title="Integration verification"
      subtitle={`Lab ${receipt?.review.scenario.labId ?? labId}`}
      onClose={() => {
        if (!busy) onClose();
      }}
      wide
    >
      {receipt ? (
        <form onSubmit={(event) => event.preventDefault()}>
          {error && (
            <div className="error-banner" role="alert">
              <span>{error}</span>
            </div>
          )}
          <ReceiptDetails receipt={receipt} />
          <div className="modal-actions">
            {receipt.state === "running" && (
              <button type="button" disabled={busy} onClick={() => lookup(receipt.requestId)}>
                Refresh receipt
              </button>
            )}
            <button type="button" disabled={busy} onClick={onClose}>
              Done
            </button>
          </div>
        </form>
      ) : review ? (
        <form onSubmit={apply}>
          {error && (
            <div className="error-banner" role="alert">
              <span>{error}</span>
            </div>
          )}
          {stale && (
            <p role="status">
              The lab, session, or configuration changed. Use a fresh preview before starting a new
              check.
            </p>
          )}
          <ScenarioReview review={review.preview.review} />
          {review.attempted && <code className="connection-path">Request {review.requestId}</code>}
          {review.preview.review.blockers.length === 0 && (
            <label>
              Synthetic fixture bearer
              <input
                type="password"
                autoComplete="off"
                spellCheck={false}
                required
                minLength={16}
                maxLength={128}
                value={token}
                onChange={(event) => setToken(event.target.value)}
              />
            </label>
          )}
          <div className="modal-actions">
            <button
              type="button"
              disabled={busy}
              onClick={() => {
                setReview(undefined);
                setToken("");
                setError("");
              }}
            >
              Back to scenario
            </button>
            {review.attempted && (
              <button type="button" disabled={busy} onClick={() => lookup(review.requestId)}>
                Retrieve receipt
              </button>
            )}
            <button
              className="primary"
              type="submit"
              disabled={
                busy ||
                !token ||
                review.preview.review.blockers.length > 0 ||
                (stale && !review.attempted)
              }
            >
              {busy
                ? "Checking…"
                : review.attempted
                  ? "Retry check request"
                  : "Approve and run read-only checks"}
            </button>
          </div>
        </form>
      ) : (
        <form onSubmit={preview}>
          {error && (
            <div className="error-banner" role="alert">
              <span>{error}</span>
            </div>
          )}
          <label>
            Scenario JSON
            <textarea
              className="mono-input"
              rows={12}
              required
              spellCheck={false}
              maxLength={SCENARIO_BYTES}
              value={text}
              onChange={(event) => setText(event.target.value)}
            />
          </label>
          <div className="split-fields">
            <label>
              Existing receipt request ID
              <input value={lookupId} onChange={(event) => setLookupId(event.target.value)} />
            </label>
            <button
              type="button"
              disabled={busy || !lookupId.trim()}
              onClick={() => lookup(lookupId)}
            >
              Retrieve receipt
            </button>
          </div>
          <div className="modal-actions">
            <CancelButton label="Close" disabled={busy} />
            <button type="submit" className="primary" disabled={busy}>
              {busy ? "Loading…" : "Preview verification"}
            </button>
          </div>
        </form>
      )}
    </Modal>
  );
}
