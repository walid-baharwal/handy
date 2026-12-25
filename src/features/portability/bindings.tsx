import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { Modal, CancelButton } from "../../components/ui";
import { formatError } from "../../lib/runtime";
import type { DefinitionPreview, HandyCommand } from "../../types";
import { DefinitionReview, EditConflict, useDefinitionReview } from "../definitions/review";

type BindingSelection =
  | { kind: "root"; rootSlot: string }
  | { kind: "worktree"; bindingId: string }
  | { kind: "endpoint"; endpointId: string }
  | {
      kind: "port";
      serviceId: string;
      claim: { address: string; port: number; transport: "tcp" | "udp" };
    };

type LocalEditor =
  | "project"
  | "worktree"
  | "container"
  | "localSettings"
  | "endpoint"
  | "readiness";

interface Choice {
  selection: BindingSelection;
  label: string;
}

interface Requirement {
  slot: { id: string; name: string; kind: string };
  resolved: boolean;
  choices: Choice[];
}

interface BindingView {
  configRevision: number;
  requirements: Requirement[];
}

const editors: Record<string, { editor: LocalEditor; label: string }> = {
  projectRoot: { editor: "project", label: "Choose local folder" },
  labRoot: { editor: "worktree", label: "Configure isolated lab process" },
  worktree: { editor: "worktree", label: "Configure worktrees" },
  localLaunch: { editor: "project", label: "Configure local executable" },
  dockerEngine: { editor: "container", label: "Configure container source" },
  containerImage: { editor: "container", label: "Configure container source" },
  composeSource: { editor: "container", label: "Configure approved Compose service" },
  loopbackPort: { editor: "localSettings", label: "Configure loopback port" },
  persistentData: { editor: "localSettings", label: "Configure persistent data" },
  configFile: { editor: "localSettings", label: "Approve a read-only config file" },
  secretInput: { editor: "localSettings", label: "Bind a private secret reference" },
  containerEnvironment: { editor: "localSettings", label: "Configure non-sensitive environment" },
  localEndpoint: { editor: "localSettings", label: "Configure local test endpoint" },
  approvedEndpoint: { editor: "endpoint", label: "Approve remote endpoint" },
  tcpEndpoint: { editor: "readiness", label: "Configure readiness endpoint" },
  localProbe: { editor: "readiness", label: "Configure readiness probe" },
  environment: { editor: "worktree", label: "Configure local environment references" },
  port: { editor: "readiness", label: "Declare local port" },
};

interface Props {
  command: HandyCommand;
  labId: string;
  configRevision: number;
  sessionId: string;
  onClose: () => void;
  onConfigure: (editor: LocalEditor) => void;
}

export function PortableBindingSettings(props: Props) {
  const [view, setView] = useState<BindingView>();
  const [error, setError] = useState("");
  const [loaded, setLoaded] = useState(0);
  const { command, labId } = props;
  useEffect(() => {
    let disposed = false;
    void invoke<BindingView>("list_portable_binding_requirements", {
      serviceId: command.id,
      labId,
    }).then(
      (result) => {
        if (!disposed) setView(result);
      },
      (cause: unknown) => {
        if (!disposed) setError(formatError(cause));
      },
    );
    return () => {
      disposed = true;
    };
  }, [command.id, labId, loaded]);

  if (view) {
    return (
      <RequirementsForm
        key={loaded}
        {...props}
        view={view}
        onApplied={() => {
          setView(undefined);
          setError("");
          setLoaded((value) => value + 1);
        }}
      />
    );
  }
  return (
    <Modal title="Local binding requirements" subtitle={command.name} onClose={props.onClose}>
      <form>
        {error ? (
          <p role="alert">
            {error}{" "}
            <button
              type="button"
              onClick={() => {
                setError("");
                setLoaded((value) => value + 1);
              }}
            >
              Retry
            </button>
          </p>
        ) : (
          <p role="status">Loading local requirements…</p>
        )}
      </form>
    </Modal>
  );
}

function RequirementsForm({
  command,
  configRevision,
  sessionId,
  onClose,
  onConfigure,
  view,
  onApplied,
}: Props & { view: BindingView; onApplied: () => void }) {
  const [selection, setSelection] = useState<Record<string, string>>({});
  const flow = useDefinitionReview(
    { initialRevision: view.configRevision, configRevision, sessionId, onApplied },
    (draft: { slotId: string; selection: BindingSelection }, expectedConfigRevision) =>
      invoke<DefinitionPreview>("preview_portable_binding", {
        request: { serviceId: command.id, ...draft, expectedConfigRevision },
      }),
    JSON.stringify(selection),
  );

  return (
    <Modal
      title="Local binding requirements"
      subtitle={command.name}
      dirty={Object.values(selection).some(Boolean)}
      busy={flow.applying}
      onClose={() => {
        if (!flow.applying) onClose();
      }}
      wide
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
        <form onSubmit={(event) => event.preventDefault()}>
          {flow.stale && (
            <EditConflict revision={configRevision} onReviewLatest={flow.useLatestRevision} />
          )}
          {flow.error && (
            <div className="error-banner" role="alert">
              <span>{flow.error}</span>
            </div>
          )}
          {view.requirements.length === 0 && <p>No portable binding requirements remain.</p>}
          {view.requirements.map((requirement) => {
            const { slot } = requirement;
            const editor = editors[slot.kind];
            const selected = selection[slot.id] ?? "";
            const choice = selected ? requirement.choices[Number(selected)] : undefined;
            return (
              <div className="activation-row" key={slot.id}>
                <div>
                  <strong>{slot.name}</strong>
                  <small>
                    {slot.kind} · {requirement.resolved ? "Resolved" : "Local binding required"}
                  </small>
                  {requirement.choices.length > 0 && !requirement.resolved && (
                    <label>
                      Approved local setting
                      <select
                        value={selected}
                        onChange={(event) =>
                          setSelection({ ...selection, [slot.id]: event.target.value })
                        }
                      >
                        <option value="">Choose a local setting</option>
                        {requirement.choices.map((candidate, index) => (
                          <option value={index} key={JSON.stringify(candidate.selection)}>
                            {candidate.label}
                          </option>
                        ))}
                      </select>
                    </label>
                  )}
                </div>
                {!requirement.resolved &&
                  (requirement.choices.length > 0 ? (
                    <button
                      type="button"
                      disabled={!choice || flow.previewing || flow.stale}
                      onClick={() => {
                        if (choice)
                          void flow.preview({ slotId: slot.id, selection: choice.selection });
                      }}
                    >
                      Preview binding
                    </button>
                  ) : (
                    editor && (
                      <button type="button" onClick={() => onConfigure(editor.editor)}>
                        {editor.label}
                      </button>
                    )
                  ))}
              </div>
            );
          })}
          <div className="modal-actions">
            <CancelButton label="Close" />
          </div>
        </form>
      )}
    </Modal>
  );
}
