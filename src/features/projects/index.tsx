import { Fragment, useLayoutEffect, useRef, useState } from "react";
import { open } from "@tauri-apps/plugin-dialog";
import { api } from "../../api";
import { Empty, Glyph, Modal, PageHeader, Status } from "../../components/ui";
import {
  aggregateStatus,
  canStop,
  DEFAULT_LAB_ID,
  scopedRuntimeEntry,
  hasDesktopActivation,
  isLive,
  type CommonViewProps,
} from "../../lib/runtime";
import type { CommandSuggestion, Config, HandyCommand, Project } from "../../types";
import { commandSummary, StructuredCommandFields } from "../definitions/process";
import {
  DefinitionReview,
  EditConflict,
  useDefinitionReview,
  type DefinitionEditorProps,
} from "../definitions/review";

import "./service-table.css";

export function ProjectsView(
  props: CommonViewProps & {
    onAdd: () => void;
    onEdit: (project: Project) => void;
    onDelete: (project: Project) => void;
    onExport: (project: Project) => void;
    onLogs: (id: string) => void;
    pendingTrust: ReadonlySet<string>;
    unresolvedServices: ReadonlySet<string>;
    onPortableBindings: (id: string) => void;
    onReviewTrust: (id: string) => void;
    onBindings: (id: string) => void;
    onVersions: (id: string) => void;
    onReadiness: (id: string) => void;
  },
) {
  const projects = Object.values(props.config.projects);
  return (
    <section className="page">
      <PageHeader
        eyebrow="Control room / local stacks"
        title="What are we running?"
        description="A deliberate home for every command that normally lives across your terminals."
        action={
          <button className="primary" onClick={props.onAdd}>
            Add a stack <Glyph name="launch" />
          </button>
        }
      />
      {projects.length === 0 ? (
        <Empty
          title="Make your first stack"
          text="Pick a project folder. Handy will surface scripts for you to review—then you decide what to run."
          action={props.onAdd}
        />
      ) : (
        <div className="table-shell service-table-shell">
          <table className="control-table service-table">
            <colgroup>
              <col className="service-label-column" />
              <col className="service-state-column" />
              <col />
            </colgroup>
            <thead>
              <tr>
                <th scope="col">Stack / service</th>
                <th scope="col">State</th>
                <th scope="col">Controls</th>
              </tr>
            </thead>
            <tbody>
              {projects.map((project, index) => {
                const commands = project.commandIds
                  .map((id) => props.config.commands[id])
                  .filter(Boolean);
                const state = aggregateStatus(
                  commands.map(
                    (command) => scopedRuntimeEntry(props.runtime, props.labId, command.id)?.status,
                  ),
                );
                const canStopStack = commands.some((command) => {
                  const entry = scopedRuntimeEntry(props.runtime, props.labId, command.id);
                  return canStop(
                    entry?.status,
                    command.stopCommand,
                    entry?.managed,
                    entry?.cleanupPending,
                  );
                });
                const owned = hasDesktopActivation(
                  { kind: "project", id: project.id },
                  props.activations,
                  props.labId,
                );
                return (
                  <Fragment key={project.id}>
                    <tr className={`table-parent-row tone-${index % 4}`}>
                      <th scope="row">
                        <div className="table-stack">
                          <span className="folder-icon">
                            <Glyph name="folder" />
                          </span>
                          <span>
                            <small>
                              {commands.length} service{commands.length === 1 ? "" : "s"}
                            </small>
                            <strong title={project.name}>{project.name}</strong>
                            <code title={project.baseDir}>
                              {project.baseDir || "Local folder required"}
                            </code>
                          </span>
                        </div>
                      </th>
                      <td>
                        <Status label={state} />
                      </td>
                      <td>
                        <div className="service-table-controls">
                          <div className="stack-management">
                            <button onClick={() => props.onEdit(project)}>Configure</button>
                            <button onClick={() => props.onExport(project)}>Export project</button>
                            <button
                              type="button"
                              onClick={() => props.onEstimate({ kind: "project", id: project.id })}
                            >
                              Estimate
                            </button>
                            <button
                              className="danger-text"
                              disabled={canStopStack}
                              title={
                                canStopStack ? "Stop this stack before removing it" : undefined
                              }
                              onClick={() => props.onDelete(project)}
                            >
                              Remove
                            </button>
                          </div>
                          {owned ? (
                            <button
                              className="stop"
                              onClick={() => props.onStop({ kind: "project", id: project.id })}
                            >
                              Stop stack
                            </button>
                          ) : (
                            <button
                              className="primary compact"
                              disabled={
                                !commands.length ||
                                (props.labId === DEFAULT_LAB_ID &&
                                  commands.some((command) =>
                                    props.unresolvedServices.has(command.id),
                                  ))
                              }
                              onClick={() => props.onRun({ kind: "project", id: project.id })}
                            >
                              Run stack
                            </button>
                          )}
                        </div>
                      </td>
                    </tr>
                    {commands.length === 0 ? (
                      <tr className="table-child-row">
                        <td className="muted service-table-empty" colSpan={3}>
                          No commands configured.
                        </td>
                      </tr>
                    ) : (
                      commands.map((command) => {
                        const entry = scopedRuntimeEntry(props.runtime, props.labId, command.id);
                        const status = entry?.status ?? "stopped";
                        const commandDescription = props.unresolvedServices.has(command.id)
                          ? "Local execution required"
                          : commandSummary(command);
                        const stoppable = canStop(
                          status,
                          command.stopCommand,
                          entry?.managed,
                          entry?.cleanupPending,
                        );
                        return (
                          <tr className="table-child-row" key={command.id}>
                            <th scope="row">
                              <div className="service-name">
                                <span className={`service-light ${status}`} />
                                <span>
                                  <strong title={command.name}>{command.name}</strong>
                                  <code title={commandDescription}>{commandDescription}</code>
                                </span>
                              </div>
                            </th>
                            <td>
                              <Status label={status} />
                            </td>
                            <td>
                              <div className="service-table-controls">
                                <button title="View logs" onClick={() => props.onLogs(command.id)}>
                                  Logs
                                </button>
                                <button onClick={() => props.onBindings(command.id)}>
                                  Bindings
                                </button>
                                <button onClick={() => props.onVersions(command.id)}>
                                  Versions
                                </button>
                                <button
                                  type="button"
                                  onClick={() =>
                                    props.onEstimate({ kind: "command", id: command.id })
                                  }
                                >
                                  Estimate
                                </button>
                                <button onClick={() => props.onReadiness(command.id)}>
                                  Readiness
                                </button>
                                {props.labId !== DEFAULT_LAB_ID &&
                                  props.unresolvedServices.has(command.id) && (
                                    <button onClick={() => props.onPortableBindings(command.id)}>
                                      Local requirements
                                    </button>
                                  )}
                                {props.labId === DEFAULT_LAB_ID &&
                                props.unresolvedServices.has(command.id) ? (
                                  <button onClick={() => props.onPortableBindings(command.id)}>
                                    Local requirements
                                  </button>
                                ) : props.pendingTrust.has(command.id) ? (
                                  <button onClick={() => props.onReviewTrust(command.id)}>
                                    Review execution
                                  </button>
                                ) : stoppable ? (
                                  <button
                                    className="stop"
                                    onClick={() =>
                                      props.onStop({
                                        kind: "command",
                                        id: command.id,
                                      })
                                    }
                                  >
                                    Stop
                                  </button>
                                ) : isLive(status) ? (
                                  <button disabled>Running outside Handy</button>
                                ) : (
                                  <button
                                    onClick={() =>
                                      props.onRun({
                                        kind: "command",
                                        id: command.id,
                                      })
                                    }
                                  >
                                    Run
                                  </button>
                                )}
                              </div>
                            </td>
                          </tr>
                        );
                      })
                    )}
                  </Fragment>
                );
              })}
            </tbody>
          </table>
        </div>
      )}
    </section>
  );
}

export function ProjectEditor({
  value,
  config,
  onClose,
  onError,
  unresolvedServices,
  ...editor
}: {
  value?: Project;
  config: Config;
  onClose: () => void;
  onError: (error: unknown) => void;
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
  const editing = useDefinitionReview(
    editor,
    (draft: { project: Project; commands: HandyCommand[] }, revision) =>
      api.previewProject(draft.project, draft.commands, revision),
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

  async function chooseFolder() {
    const selected = await open({
      directory: true,
      multiple: false,
      title: "Choose a project folder",
    });
    if (!selected) return;
    setBaseDir(selected);
    if (!name) setName(selected.split(/[\\/]/).filter(Boolean).at(-1) ?? "Project");
    if (value && (!value.baseDir || value.commandIds.some((id) => unresolvedServices.has(id)))) {
      setSuggestions([]);
      return;
    }
    try {
      setSuggestions(await api.detect(selected));
    } catch (error) {
      onError(error);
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
    title: value ? "Edit project" : "Add project",
    subtitle: "Commands run locally inside this folder.",
    wide: true,
    onClose,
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
      <form ref={form} onSubmit={submit}>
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
          Project folder
          <div className="folder-field">
            <input
              aria-label="Project folder"
              required
              value={baseDir}
              onChange={(event) => setBaseDir(event.target.value)}
              placeholder="/path/to/project"
            />
            <button type="button" onClick={() => void chooseFolder()}>
              Browse…
            </button>
          </div>
        </label>
        <label>
          Project name
          <input
            aria-label="Project name"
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
                <span>＋</span>
                <div>
                  <strong>{suggestion.name}</strong>
                  <code>{suggestion.command}</code>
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
                <input
                  aria-label="Command name"
                  data-command-name={command.id}
                  required
                  value={command.name}
                  onChange={(event) =>
                    setCommands(updateAt(commands, index, { name: event.target.value }))
                  }
                  placeholder="Service name"
                />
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
                    <div className="split-fields">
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
                    </div>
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
          <button type="button" onClick={onClose}>
            Cancel
          </button>
          <button className="primary" disabled={editing.previewing || editing.stale} type="submit">
            {editing.previewing ? "Loading preview…" : "Preview project"}
          </button>
        </div>
      </form>
    </Modal>
  );
}

function updateAt(commands: HandyCommand[], index: number, patch: Partial<HandyCommand>) {
  return commands.map((command, item) => (item === index ? { ...command, ...patch } : command));
}
