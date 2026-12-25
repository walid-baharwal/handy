import { useEffect, useState } from "react";
import { api } from "../../api";
import { Modal, CancelButton } from "../../components/ui";
import { DEFAULT_LAB_ID, formatError } from "../../lib/runtime";
import type {
  BindingDraft,
  BindingSwitchPreview,
  Config,
  ExecutionBinding,
  Group,
  HandyCommand,
  RuntimeEntry,
} from "../../types";
import { DefinitionReview, EditConflict, useDefinitionReview } from "../definitions/review";
import { LabProcessSettings } from "../labs/process";

interface SwitchRequest {
  preview: BindingSwitchPreview;
  bindingId?: string;
  requestId: string;
  attempted: boolean;
}

export function BindingPicker({
  command,
  commands,
  labId,
  runtime,
  recipes,
  configRevision,
  sessionId,
  onClose,
}: {
  command: HandyCommand;
  commands: Config["commands"];
  labId: string;
  runtime?: RuntimeEntry;
  recipes: Group[];
  configRevision: number;
  sessionId: string;
  onClose: () => void;
}) {
  const [bindings, setBindings] = useState<ExecutionBinding[]>();
  const [error, setError] = useState("");
  const [editing, setEditing] = useState(false);
  const [labProcess, setLabProcess] = useState(false);
  const [busy, setBusy] = useState(false);
  const [switchRequest, setSwitchRequest] = useState<SwitchRequest>();
  const canSwitch =
    runtime?.managed && runtime.status === "running" && Boolean(runtime.generationId);

  useEffect(() => {
    let disposed = false;
    void api.executionBindings(labId, command.id).then(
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
  }, [labId, command.id, configRevision]);

  async function preview(bindingId?: string) {
    if (!runtime || !canSwitch || busy) return;
    setError("");
    setBusy(true);
    try {
      const preview = await api.previewBindingSwitch(runtime.instanceId, bindingId);
      setSwitchRequest({ preview, bindingId, requestId: crypto.randomUUID(), attempted: false });
    } catch (cause) {
      setError(formatError(cause));
    } finally {
      setBusy(false);
    }
  }

  const stale =
    switchRequest &&
    (switchRequest.preview.sessionId !== sessionId ||
      switchRequest.preview.configRevision !== configRevision ||
      switchRequest.preview.generationId !== runtime?.generationId);

  async function apply() {
    if (!switchRequest || busy || (stale && !switchRequest.attempted)) return;
    setBusy(true);
    setError("");
    setSwitchRequest({ ...switchRequest, attempted: true });
    try {
      await api.applyBindingSwitch(
        switchRequest.preview,
        switchRequest.requestId,
        switchRequest.bindingId,
      );
      onClose();
    } catch (cause) {
      setError(formatError(cause));
    } finally {
      setBusy(false);
    }
  }

  if (labProcess) {
    return (
      <LabProcessSettings
        labId={labId}
        serviceId={command.id}
        serviceName={command.name}
        sessionId={sessionId}
        configRevision={configRevision}
        commands={commands}
        worktrees={bindings ?? []}
        onClose={() => setLabProcess(false)}
      />
    );
  }
  if (editing) {
    return (
      <BindingEditor
        command={command}
        recipes={recipes}
        configRevision={configRevision}
        sessionId={sessionId}
        onClose={() => setEditing(false)}
      />
    );
  }

  return (
    <Modal
      title="Execution bindings"
      subtitle={command.name}
      onClose={() => {
        if (!busy) onClose();
      }}
      wide
    >
      <form
        className="service-editor"
        onSubmit={(event) => {
          event.preventDefault();
          void apply();
        }}
      >
        {error && (
          <div className="error-banner" role="alert">
            <span>{error}</span>
          </div>
        )}
        {runtime?.worktree && (
          <div className="operation-row">
            <strong>Running worktree</strong>
            <small>
              Binding {runtime.worktree.bindingId} · {runtime.worktree.dirty ? "dirty" : "clean"}
            </small>
            <code className="connection-path">{runtime.worktree.revision}</code>
          </div>
        )}
        {switchRequest ? (
          <>
            <div className="form-section-head">
              <div>
                <strong>
                  {switchRequest.bindingId ? "Preview binding switch" : "Preview restart"}
                </strong>
                <small>
                  Instance {switchRequest.preview.instanceId} · {runtime?.health ?? "unknown"}{" "}
                  health
                </small>
              </div>
            </div>
            {stale && (
              <p role="status">
                The running generation or configuration changed. Review a fresh preview.
                {canSwitch && !switchRequest.attempted && (
                  <button
                    type="button"
                    disabled={busy}
                    onClick={() => preview(switchRequest.bindingId)}
                  >
                    Refresh preview
                  </button>
                )}
              </p>
            )}
            <div className="operation-row">
              <strong>Current binding</strong>
              <BindingDetails binding={switchRequest.preview.current} />
            </div>
            <div className="operation-row">
              <strong>Replacement binding</strong>
              <BindingDetails binding={switchRequest.preview.replacement} />
            </div>
            {switchRequest.preview.blockers.length > 0 && (
              <div className="error-banner" role="status">
                <ul>
                  {switchRequest.preview.blockers.map((blocker) => (
                    <li key={blocker}>{blocker}</li>
                  ))}
                </ul>
              </div>
            )}
            <div className="modal-actions">
              <button
                type="button"
                disabled={busy}
                onClick={() => {
                  setSwitchRequest(undefined);
                  setError("");
                }}
              >
                Back to bindings
              </button>
              <button
                className="primary"
                type="submit"
                disabled={
                  busy ||
                  switchRequest.preview.blockers.length > 0 ||
                  (stale && !switchRequest.attempted)
                }
              >
                {busy
                  ? "Submitting…"
                  : switchRequest.attempted
                    ? "Retry request"
                    : switchRequest.bindingId
                      ? "Switch binding"
                      : "Restart instance"}
              </button>
            </div>
          </>
        ) : (
          <>
            <div className="form-section-head">
              <div>
                <strong>Worktree bindings</strong>
                <small>Lab {labId}</small>
              </div>
              <button type="button" onClick={() => setEditing(true)} disabled={busy}>
                Add worktree binding
              </button>
            </div>
            {!bindings && !error && <p role="status">Loading bindings…</p>}
            {bindings?.length === 0 && <p>No worktree bindings are available for this service.</p>}
            {labId !== DEFAULT_LAB_ID && (
              <button
                type="button"
                disabled={busy || !bindings}
                onClick={() => setLabProcess(true)}
              >
                Configure lab process
              </button>
            )}
            {bindings?.map((binding) => (
              <div className="activation-row" key={binding.id}>
                <div>
                  <BindingDetails binding={binding} />
                </div>
                <button
                  type="button"
                  disabled={!canSwitch || busy}
                  onClick={() => void preview(binding.id)}
                >
                  Preview switch
                </button>
              </div>
            ))}
            <div className="modal-actions">
              <CancelButton label="Close" disabled={busy} />
              <button type="button" onClick={() => void preview()} disabled={!canSwitch || busy}>
                Preview restart
              </button>
            </div>
          </>
        )}
      </form>
    </Modal>
  );
}

function BindingDetails({ binding }: { binding: ExecutionBinding | null }) {
  if (!binding) return <small>Default execution settings</small>;
  return (
    <>
      <strong>{binding.name}</strong>
      <small>
        {binding.kind} · slot {binding.slot}
      </small>
      {binding.root && <code className="connection-path">{binding.root}</code>}
      {binding.checkout && <small>Expected revision {binding.checkout}</small>}
      {binding.environmentKeys.length > 0 && (
        <small>Environment keys {binding.environmentKeys.join(", ")}</small>
      )}
    </>
  );
}

function BindingEditor({
  command,
  recipes,
  configRevision,
  sessionId,
  onClose,
}: {
  command: HandyCommand;
  recipes: Group[];
  configRevision: number;
  sessionId: string;
  onClose: () => void;
}) {
  const [initialRevision] = useState(configRevision);
  const [name, setName] = useState("");
  const [slot, setSlot] = useState(command.projectId);
  const [root, setRoot] = useState("");
  const [git, setGit] = useState("");
  const [expectedHead, setExpectedHead] = useState("");
  const [selection, setSelection] = useState("");
  const [environment, setEnvironment] = useState("");
  const [inputError, setInputError] = useState("");
  const flow = useDefinitionReview(
    { initialRevision, configRevision, sessionId, onApplied: onClose },
    api.previewBindingChange,
    JSON.stringify([name, slot, root, git, expectedHead, selection, environment]),
  );

  function submit(event: React.FormEvent) {
    event.preventDefault();
    const references = environment
      .split(/\r?\n/)
      .map((line) => line.trim())
      .filter(Boolean);
    const pairs = references.map((line) => line.split("="));
    if (
      pairs.some(
        (pair) => pair.length !== 2 || pair.some((field) => !/^[A-Za-z_]\w*$/.test(field.trim())),
      )
    ) {
      setInputError("Use one KEY=LOCAL_REFERENCE pair per line.");
      return;
    }
    setInputError("");
    const draft: BindingDraft = {
      name: name.trim(),
      slot: slot.trim(),
      root: root.trim(),
      git: git.trim(),
      expectedHead: expectedHead.trim() || undefined,
      environment: pairs.map(([key, credentialRef]) => ({
        key: key.trim(),
        credentialRef: credentialRef.trim(),
      })),
      serviceId: selection === "service" ? command.id : undefined,
      recipeId: selection.startsWith("recipe:") ? selection.slice("recipe:".length) : undefined,
    };
    void flow.preview(draft);
  }

  return (
    <Modal
      title="Add worktree binding"
      subtitle={command.name}
      dirty={
        !!(
          name ||
          slot !== command.projectId ||
          root ||
          git ||
          expectedHead ||
          selection ||
          environment
        )
      }
      busy={flow.applying}
      onClose={() => {
        if (!flow.applying) onClose();
      }}
    >
      {flow.review ? (
        <DefinitionReview
          review={flow.review}
          stale={flow.stale}
          applying={flow.applying}
          error={flow.error}
          onBack={flow.back}
          onApply={flow.apply}
        />
      ) : (
        <form className="service-editor" onSubmit={submit}>
          {flow.stale && (
            <EditConflict revision={configRevision} onReviewLatest={flow.useLatestRevision} />
          )}
          {(inputError || flow.error) && (
            <div className="error-banner" role="alert">
              <span>{inputError || flow.error}</span>
            </div>
          )}
          <label>
            Binding name
            <input required value={name} onChange={(event) => setName(event.target.value)} />
          </label>
          <label>
            Binding slot
            <input required value={slot} onChange={(event) => setSlot(event.target.value)} />
          </label>
          <label>
            Git worktree path
            <input required value={root} onChange={(event) => setRoot(event.target.value)} />
          </label>
          <label>
            Git executable path
            <input required value={git} onChange={(event) => setGit(event.target.value)} />
          </label>
          <label>
            Expected commit
            <input value={expectedHead} onChange={(event) => setExpectedHead(event.target.value)} />
          </label>
          <label>
            Selection
            <select value={selection} onChange={(event) => setSelection(event.target.value)}>
              <option value="">Manual selection only</option>
              <option value="service">Service default</option>
              {recipes.map((recipe) => (
                <option key={recipe.id} value={`recipe:${recipe.id}`}>
                  {recipe.name}
                </option>
              ))}
            </select>
          </label>
          <label>
            Environment references (one KEY=LOCAL_REFERENCE per line)
            <textarea
              className="mono-input"
              value={environment}
              onChange={(event) => setEnvironment(event.target.value)}
            />
          </label>
          <div className="modal-actions">
            <CancelButton label="Back to bindings" />
            <button type="submit" className="primary" disabled={flow.previewing || flow.stale}>
              {flow.previewing ? "Loading preview…" : "Preview binding"}
            </button>
          </div>
        </form>
      )}
    </Modal>
  );
}
