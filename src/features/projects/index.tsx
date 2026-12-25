import "./editor.css";
import { formatError } from "../../lib/runtime";
import { useLayoutEffect, useRef, useState } from "react";
import { open } from "@tauri-apps/plugin-dialog";
import { api } from "../../api";
import { Empty, Glyph, CancelButton, Modal, PageHeader } from "../../components/ui";
import { Workspace, type WorkspaceProps, type ServiceActions } from "../workspace";
import type { CommandSuggestion, Config, HandyCommand, Project } from "../../types";
import { StructuredCommandFields } from "../definitions/process";
import {
  DefinitionReview,
  EditConflict,
  useDefinitionReview,
  type DefinitionEditorProps,
} from "../definitions/review";

export function ProjectsView(
  props: WorkspaceProps &
    ServiceActions & {
      onAdd: () => void;
      onEdit: (project: Project) => void;
      onDelete: (project: Project) => void;
      onExport: (project: Project) => void;
    },
) {
  const projects = Object.values(props.config.projects);
  return (
    <section className="page workspace-page">
      <PageHeader
        title="Stacks"
        action={
          projects.length > 0 && (
            <button className="primary" onClick={props.onAdd}>
              Add a stack <Glyph name="launch" />
            </button>
          )
        }
      />
      {projects.length === 0 ? (
        <Empty
          title="Make your first stack"
          text="Choose a folder and review its services. Run a service, open Logs to inspect output, and release your run when done."
          actionLabel="Add a stack"
          action={props.onAdd}
        />
      ) : (
        <Workspace
          data={props}
          service={props}
          actions={(id, busy) => {
            const project = props.config.projects[id];
            return (
              <>
                <button onClick={() => props.onEdit(project)}>Configure</button>
                <button onClick={() => props.onExport(project)}>Export stack</button>
                <button
                  className="danger-text"
                  disabled={busy}
                  onClick={() => props.onDelete(project)}
                >
                  Remove
                </button>
              </>
            );
          }}
        />
      )}
    </section>
  );
}

export function ProjectEditor({
  value,
  config,
  onClose,
  unresolvedServices,
  ...editor
}: {
  value?: Project;
  config: Config;
  onClose: () => void;
  unresolvedServices: ReadonlySet<string>;
} & DefinitionEditorProps) {
  const [name, setName] = useState(value?.name ?? "");
  const [baseDir, setBaseDir] = useState(value?.baseDir ?? "");
  const [commands, setCommands] = useState<HandyCommand[]>(
    value?.commandIds.map((id) => config.commands[id]).filter(Boolean) ?? [],
  );
  const [suggestions, setSuggestions] = useState<CommandSuggestion[]>([]);
  const [projectId] = useState(() => value?.id ?? crypto.randomUUID());
  const form = useRef<HTMLFormElement>(null);
  const addCommand = useRef<HTMLButtonElement>(null);
  const pendingCommandFocus = useRef<string | null>(null);
  const draft = JSON.stringify([name, baseDir, commands]);
  const editing = useDefinitionReview(
    editor,
    (draft: { project: Project; commands: HandyCommand[] }, revision) =>
      api.previewProject(draft.project, draft.commands, revision),
    draft,
  );
  useLayoutEffect(() => {
    const command = pendingCommandFocus.current;
    if (command === null) return;
    pendingCommandFocus.current = null;
    const field = form.current?.querySelector<HTMLInputElement>(
      `[data-command-name="${CSS.escape(command)}"]`,
    );
    (field ?? addCommand.current)?.focus();
  }, [commands]);

  const [initialDraft] = useState(draft);
  const folderKey = (path: string) => path.trim().replace(/[\\/]+$/, "");
  const match = Object.values(config.projects).find(
    (stack) =>
      stack.id !== projectId &&
      ((baseDir.trim() && folderKey(stack.baseDir) === folderKey(baseDir)) ||
        (name.trim() && stack.name.toLowerCase() === name.trim().toLowerCase())),
  );
  const detection = useRef(0);
  const [detectError, setDetectError] = useState("");
  const [detecting, setDetecting] = useState(false);
  function changeFolder(path: string) {
    detection.current++;
    setBaseDir(path);
    setSuggestions([]);
    setDetectError("");
    setDetecting(false);
  }
  async function chooseFolder() {
    let request = ++detection.current;
    setDetecting(false);
    try {
      const selected = await open({
        directory: true,
        multiple: false,
        title: "Choose a stack folder",
      });
      if (!selected || request !== detection.current) return;
      changeFolder(selected);
      request = detection.current;
      setName((current) => current || selected.split(/[\\/]/).filter(Boolean).at(-1) || "Stack");
      if (value && (!value.baseDir || value.commandIds.some((id) => unresolvedServices.has(id))))
        return;
      setDetecting(true);
      const results = await api.detect(selected);
      if (request === detection.current) setSuggestions(results);
    } catch (error) {
      if (request === detection.current) setDetectError(formatError(error));
    } finally {
      if (request === detection.current) setDetecting(false);
    }
  }

  function addSuggestion(suggestion: CommandSuggestion) {
    if (commands.some((command) => command.command === suggestion.command)) return;
    appendCommand({
      id: crypto.randomUUID(),
      projectId,
      name: suggestion.name,
      command: suggestion.command,
      cwd: suggestion.cwd,
      stopCommand: suggestion.stopCommand,
      statusCommand: suggestion.statusCommand,
    });
  }

  function addManual() {
    appendCommand({
      id: crypto.randomUUID(),
      projectId,
      name: "New command",
      command: "",
      cwd: ".",
      execution: { start: { executable: "", args: [] } },
    });
  }

  function appendCommand(command: HandyCommand) {
    pendingCommandFocus.current = command.id;
    setCommands((current) => [...current, command]);
  }

  function removeCommand(index: number) {
    pendingCommandFocus.current = (commands[index + 1] ?? commands[index - 1])?.id ?? "";
    setCommands((current) => current.filter((_, item) => item !== index));
  }

  function submit(event: React.FormEvent) {
    event.preventDefault();
    void editing.preview({
      project: {
        id: projectId,
        name: name.trim(),
        baseDir,
        commandIds: commands.map((command) => command.id),
      },
      commands,
    });
  }

  const modal = {
    title: value ? "Edit stack" : "Add stack",
    subtitle: "Stack definitions are shared across labs. Commands run locally in this folder.",
    wide: true,
    onClose,
    dirty: draft !== initialDraft,
    busy: editing.applying,
  };
  if (editing.review) {
    return (
      <Modal
        {...modal}
        onClose={() => {
          if (!editing.applying) onClose();
        }}
      >
        <DefinitionReview
          review={editing.review}
          stale={editing.stale}
          applying={editing.applying}
          error={editing.error}
          onBack={editing.back}
          onApply={editing.apply}
        />
      </Modal>
    );
  }

  return (
    <Modal {...modal}>
      <form className="service-editor stack-editor" ref={form} onSubmit={submit}>
        {editing.stale && (
          <EditConflict
            revision={editor.configRevision}
            onReviewLatest={editing.useLatestRevision}
          />
        )}
        {editing.error && (
          <div className="error-banner" role="alert">
            <span>{editing.error}</span>
          </div>
        )}
        <label>
          Stack folder
          <div className="folder-field">
            <input
              aria-label="Stack folder"
              required
              value={baseDir}
              onChange={(event) => changeFolder(event.target.value)}
              placeholder="/path/to/project"
            />
            <button type="button" onClick={() => void chooseFolder()}>
              Browse…
            </button>
          </div>
        </label>
        {detecting && <p role="status">Detecting commands…</p>}
        {detectError && (
          <p role="alert">
            {detectError}{" "}
            <button type="button" onClick={chooseFolder}>
              Retry folder selection
            </button>
          </p>
        )}
        {match && (
          <p role="status">
            Existing stack “{match.name}” matches this name or folder. Reuse it or continue with a
            separate stack.
          </p>
        )}
        <label>
          Stack name
          <input
            aria-label="Stack name"
            required
            value={name}
            onChange={(event) => setName(event.target.value)}
            placeholder="My application"
          />
        </label>
        {suggestions.length > 0 && (
          <div className="suggestions">
            <div>
              <strong>Detected commands</strong>
              <small>Review before adding. Nothing runs automatically.</small>
            </div>
            {suggestions.map((suggestion) => (
              <button
                type="button"
                key={`${suggestion.source}-${suggestion.command}`}
                onClick={() => addSuggestion(suggestion)}
                disabled={commands.some((command) => command.command === suggestion.command)}
              >
                <span aria-hidden="true">＋</span>
                <div>
                  <strong>{suggestion.name}</strong>
                  <code title={suggestion.command}>{suggestion.command}</code>
                </div>
                <small>{suggestion.source}</small>
              </button>
            ))}
          </div>
        )}
        <div className="form-section-head">
          <div>
            <strong>Commands</strong>
            <small>Each command gets its own status and logs.</small>
          </div>
          <button ref={addCommand} type="button" onClick={addManual}>
            ＋ Add manually
          </button>
        </div>
        <div className="command-editor-list">
          {commands.map((command, index) => (
            <div
              className="command-editor"
              key={command.id}
              role="group"
              aria-label={`Command ${index + 1}`}
            >
              <span className="drag-index" aria-hidden="true">
                {index + 1}
              </span>
              <div className="fields">
                <label>
                  Command name
                  <input
                    aria-label="Command name"
                    data-command-name={command.id}
                    required
                    value={command.name}
                    onChange={(event) =>
                      setCommands(updateAt(commands, index, { name: event.target.value }))
                    }
                    placeholder="Command name"
                  />
                </label>
                {command.execution ? (
                  <StructuredCommandFields
                    command={{ ...command, execution: command.execution }}
                    onChange={(patch) => setCommands(updateAt(commands, index, patch))}
                  />
                ) : unresolvedServices.has(command.id) ? (
                  <div>
                    <small>Local execution is missing.</small>
                    <button
                      type="button"
                      onClick={() =>
                        setCommands(
                          updateAt(commands, index, {
                            command: "",
                            execution: { start: { executable: "", args: [] } },
                          }),
                        )
                      }
                    >
                      Set local executable
                    </button>
                  </div>
                ) : (
                  <>
                    <label>
                      Shell command
                      <input
                        aria-label="Shell command"
                        required
                        className="mono-input"
                        value={command.command}
                        onChange={(event) =>
                          setCommands(
                            updateAt(commands, index, {
                              command: event.target.value,
                            }),
                          )
                        }
                        placeholder="pnpm dev"
                      />
                    </label>
                    <label>
                      Working directory
                      <input
                        aria-label="Working directory"
                        value={command.cwd}
                        onChange={(event) =>
                          setCommands(
                            updateAt(commands, index, {
                              cwd: event.target.value,
                            }),
                          )
                        }
                        placeholder="Relative directory (.)"
                      />
                    </label>
                    <details
                      className="command-advanced"
                      open={Boolean(command.stopCommand || command.statusCommand)}
                    >
                      <summary>Status and cleanup</summary>
                      <div className="split-fields">
                        <label>
                          Stop command (optional)
                          <input
                            aria-label="Optional stop command"
                            value={command.stopCommand ?? ""}
                            onChange={(event) =>
                              setCommands(
                                updateAt(commands, index, {
                                  stopCommand: event.target.value || undefined,
                                }),
                              )
                            }
                            placeholder="Optional stop command"
                          />
                        </label>
                        <label>
                          Status command (optional)
                          <input
                            aria-label="Optional status command"
                            className="mono-input"
                            value={command.statusCommand ?? ""}
                            onChange={(event) =>
                              setCommands(
                                updateAt(commands, index, {
                                  statusCommand: event.target.value || undefined,
                                }),
                              )
                            }
                            placeholder="Optional status command (exit 0 = running)"
                          />
                        </label>
                      </div>
                    </details>
                  </>
                )}
              </div>
              <button
                type="button"
                className="icon-danger"
                aria-label={`Remove ${command.name}`}
                onClick={() => removeCommand(index)}
              >
                ×
              </button>
            </div>
          ))}
        </div>
        <div className="modal-actions">
          {commands.length > 1 && (
            <select
              className="command-jump"
              aria-label="Jump to command"
              value=""
              onChange={(event) => {
                const id = event.currentTarget.value;
                const field = form.current?.querySelector<HTMLInputElement>(
                  `[data-command-name="${CSS.escape(id)}"]`,
                );
                field?.focus({ preventScroll: true });
                field?.closest(".command-editor")?.scrollIntoView({ block: "start" });
              }}
            >
              <option value="" disabled>
                Jump to command ({commands.length})
              </option>
              {commands.map((command, index) => (
                <option key={command.id} value={command.id}>
                  {index + 1} · {command.name || "Untitled"}
                </option>
              ))}
            </select>
          )}
          <CancelButton />
          <button className="primary" disabled={editing.previewing || editing.stale} type="submit">
            {editing.previewing ? "Loading preview…" : "Preview stack"}
          </button>
        </div>
      </form>
    </Modal>
  );
}

function updateAt(commands: HandyCommand[], index: number, patch: Partial<HandyCommand>) {
  return commands.map((command, item) => (item === index ? { ...command, ...patch } : command));
}
