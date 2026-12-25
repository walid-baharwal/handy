import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { api } from "../../api";
import { Modal } from "../../components/ui";
import { formatError } from "../../lib/runtime";
import type { ExecutionBinding } from "../../types";
import type { ImageScope } from "../images/types";
import type { BuildApplyRequest, BuildPreview, BuildRequest } from "./types";

interface Review {
  preview: BuildPreview;
  request: BuildApplyRequest;
  attempted: boolean;
  approved: boolean;
}

export function LocalBuild({
  scope,
  serviceName,
  sessionId,
  onClose,
}: {
  scope: ImageScope;
  serviceName: string;
  sessionId: string;
  onClose: () => void;
}) {
  const { labId, serviceId } = scope;
  const [bindings, setBindings] = useState<ExecutionBinding[]>([]);
  const [bindingId, setBindingId] = useState("");
  const [commit, setCommit] = useState("");
  const [context, setContext] = useState(".");
  const [dockerfile, setDockerfile] = useState("Dockerfile");
  const [platform, setPlatform] = useState("linux/amd64");
  const [args, setArgs] = useState("{}");
  const [memory, setMemory] = useState("512");
  const [cpuCount, setCpuCount] = useState("1");
  const [useCache, setUseCache] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [review, setReview] = useState<Review>();
  const stale = review && review.request.expectedSessionId !== sessionId;

  useEffect(() => {
    let disposed = false;
    void api.executionBindings(labId, serviceId).then(
      (items) => {
        if (!disposed) setBindings(items);
      },
      (cause: unknown) => {
        if (!disposed) setError(formatError(cause));
      },
    );
    return () => {
      disposed = true;
    };
  }, [labId, serviceId]);

  async function preview(event: React.FormEvent) {
    event.preventDefault();
    if (busy || !bindingId) return;
    setError("");
    let argumentsValue: Record<string, string>;
    try {
      const parsed: unknown = JSON.parse(args);
      if (
        !parsed ||
        typeof parsed !== "object" ||
        Array.isArray(parsed) ||
        Object.values(parsed).some((value) => typeof value !== "string")
      ) {
        throw Error("Build arguments must be a JSON object with string values.");
      }
      argumentsValue = parsed as Record<string, string>;
    } catch (cause) {
      setError(formatError(cause));
      return;
    }
    const request: BuildRequest = {
      ...scope,
      bindingId,
      expectedSessionId: sessionId,
      recipe: {
        commit: commit.trim(),
        context: context.trim(),
        dockerfile: dockerfile.trim(),
        platform: platform.trim(),
        arguments: argumentsValue,
        network: "none",
        memoryBytes: Number(memory) * 1024 * 1024,
        cpuCount: Number(cpuCount),
        useCache,
        credentialRefs: [],
      },
    };
    setBusy(true);
    try {
      const preview = await invoke<BuildPreview>("preview_local_image_build", { request });
      setReview({
        preview,
        request: {
          previewId: preview.previewId,
          recipeDigest: preview.recipeDigest,
          expectedSessionId: sessionId,
          requestId: crypto.randomUUID(),
        },
        attempted: false,
        approved: false,
      });
    } catch (cause) {
      setError(formatError(cause));
    } finally {
      setBusy(false);
    }
  }

  async function apply(event: React.FormEvent) {
    event.preventDefault();
    if (!review || busy || (stale && !review.attempted)) return;
    setError("");
    setBusy(true);
    setReview({ ...review, attempted: true });
    try {
      if (!review.approved) {
        const { previewId, recipeDigest, expectedSessionId } = review.request;
        await invoke("approve_local_image_build", {
          request: { previewId, recipeDigest, expectedSessionId },
        });
        setReview({ ...review, attempted: true, approved: true });
      }
      await invoke("apply_local_image_build", { request: review.request });
      onClose();
    } catch (cause) {
      setError(formatError(cause));
    } finally {
      setBusy(false);
    }
  }

  const recipe = review?.preview.recipe;
  return (
    <Modal
      title="Build local image"
      subtitle={serviceName}
      onClose={() => {
        if (!busy) onClose();
      }}
      wide
    >
      {recipe && review ? (
        <form className="service-editor" onSubmit={apply}>
          {error && (
            <div className="error-banner" role="alert">
              <span>{error}</span>
            </div>
          )}
          {stale && <p role="status">The runtime session changed. Preview the build again.</p>}
          <dl>
            <dt>Commit</dt>
            <dd>
              <code>{recipe.commit}</code>
            </dd>
            <dt>Reviewed recipe digest</dt>
            <dd>
              <code>{review.preview.recipeDigest}</code>
            </dd>
            <dt>Source archive</dt>
            <dd>
              <code>{review.preview.archiveDigest}</code> · {review.preview.archiveBytes} bytes
            </dd>
            <dt>Context</dt>
            <dd>
              <code>{recipe.context}</code>
            </dd>
            <dt>Dockerfile</dt>
            <dd>
              <code>{recipe.dockerfile}</code>
            </dd>
            <dt>Platform</dt>
            <dd>{recipe.platform}</dd>
            <dt>Build arguments</dt>
            <dd>
              <code>{JSON.stringify(recipe.arguments)}</code>
            </dd>
            <dt>Network</dt>
            <dd>{recipe.network}</dd>
            <dt>Resource limits</dt>
            <dd>
              {recipe.cpuCount} CPUs · {recipe.memoryBytes / (1024 * 1024)} MiB
            </dd>
            <dt>Build cache</dt>
            <dd>{recipe.useCache ? "Allowed" : "Disabled"}</dd>
            <dt>Credential references</dt>
            <dd>{recipe.credentialRefs.join(", ") || "None"}</dd>
            <dt>Local base images</dt>
            <dd>{review.preview.localBaseImages.join(", ") || "None"}</dd>
          </dl>
          <div className="modal-actions">
            <button
              type="button"
              disabled={busy}
              onClick={() => {
                setReview(undefined);
                setError("");
              }}
            >
              Back to recipe
            </button>
            <button
              type="submit"
              className="primary"
              disabled={busy || (stale && !review.attempted)}
            >
              {busy
                ? "Submitting…"
                : review.attempted
                  ? "Retry build request"
                  : "Approve and build image"}
            </button>
          </div>
        </form>
      ) : (
        <form className="service-editor" onSubmit={preview}>
          {error && (
            <div className="error-banner" role="alert">
              <span>{error}</span>
            </div>
          )}
          <small>
            Use a clean worktree at the exact commit. Every Dockerfile stage must start with
            <code> FROM scratch</code>. Build with files from the committed context or earlier
            stages. Network access and build credentials are unavailable.
          </small>
          <label>
            Approved worktree
            <select
              required
              value={bindingId}
              onChange={(event) => setBindingId(event.target.value)}
            >
              <option value="">Select a worktree</option>
              {bindings.map((binding) => (
                <option key={binding.id} value={binding.id}>
                  {binding.name}
                </option>
              ))}
            </select>
          </label>
          {bindings.length === 0 && (
            <small>Add an approved worktree in Bindings to preview a build.</small>
          )}
          <label>
            Exact Git commit
            <input
              required
              className="mono-input"
              pattern="([0-9a-f]{40}|[0-9a-f]{64})"
              title="Full lowercase Git commit ID"
              value={commit}
              onChange={(event) => setCommit(event.target.value)}
            />
          </label>
          <div className="split-fields">
            <label>
              Context within worktree
              <input
                required
                value={context}
                onChange={(event) => setContext(event.target.value)}
              />
            </label>
            <label>
              Dockerfile within context
              <input
                required
                value={dockerfile}
                onChange={(event) => setDockerfile(event.target.value)}
              />
            </label>
          </div>
          <label>
            Platform
            <input
              required
              value={platform}
              onChange={(event) => setPlatform(event.target.value)}
            />
          </label>
          <label>
            Public build arguments as JSON
            <textarea
              className="mono-input"
              value={args}
              onChange={(event) => setArgs(event.target.value)}
            />
          </label>
          <div className="split-fields">
            <label>
              Memory limit in MiB
              <input
                required
                type="number"
                min="16"
                max="4096"
                step="1"
                value={memory}
                onChange={(event) => setMemory(event.target.value)}
              />
            </label>
            <label>
              CPU limit
              <input
                required
                type="number"
                min="1"
                max="16"
                step="1"
                value={cpuCount}
                onChange={(event) => setCpuCount(event.target.value)}
              />
            </label>
          </div>
          <button
            type="button"
            role="switch"
            aria-checked={useCache}
            onClick={() => setUseCache(!useCache)}
          >
            Allow build cache · {useCache ? "On" : "Off"}
          </button>
          <div className="modal-actions">
            <button type="button" disabled={busy} onClick={onClose}>
              Cancel
            </button>
            <button type="submit" className="primary" disabled={busy || !bindingId}>
              {busy ? "Loading preview…" : "Preview build"}
            </button>
          </div>
        </form>
      )}
    </Modal>
  );
}
