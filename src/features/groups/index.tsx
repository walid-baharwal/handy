import { useId, useState } from "react";
import { api } from "../../api";
import { Empty, Glyph, CancelButton, Modal, PageHeader } from "../../components/ui";
import { resolveGroup } from "../../lib/runtime";
import { Workspace, type WorkspaceProps, type ServiceActions } from "../workspace";
import type { Config, Group, TargetRef } from "../../types";
import { commandSummary } from "../definitions/process";
import {
  DefinitionReview,
  EditConflict,
  useDefinitionReview,
  type DefinitionEditorProps,
} from "../definitions/review";

export function GroupsView(
  props: WorkspaceProps &
    ServiceActions & {
      onAdd: () => void;
      onEdit: (group: Group) => void;
      onDelete: (group: Group) => void;
      onExport: (group: Group) => void;
      onImport: () => void;
      unresolvedServices: ReadonlySet<string>;
      onPlan: (group: Group) => void;
    },
) {
  const groups = Object.values(props.config.groups);
  return (
    <section className="page workspace-page">
      <PageHeader
        title="Recipes"
        action={
          <div className="manage-actions">
            <button type="button" onClick={props.onImport}>
              Import recipe
            </button>
            {groups.length > 0 && (
              <button className="primary" onClick={props.onAdd}>
                New recipe <Glyph name="launch" />
              </button>
            )}
          </div>
        }
      />
      {groups.length === 0 ? (
        <Empty
          title="Build a launch recipe"
          text="Collect existing services into a repeatable launch. Handy keeps shared services running while another run still uses them."
          actionLabel="New recipe"
          action={props.onAdd}
        />
      ) : (
        <Workspace
          data={props}
          service={props}
          recipe
          actions={(id, busy) => {
            const group = props.config.groups[id];
            return (
              <>
                <button onClick={() => props.onEdit(group)}>Configure</button>
                <button onClick={() => props.onExport(group)}>Export recipe</button>
                <button onClick={() => props.onPlan(group)}>Preview launch</button>
                <button
                  className="danger-text"
                  disabled={busy}
                  onClick={() => props.onDelete(group)}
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

export function GroupEditor({
  value,
  config,
  onClose,
  ...editor
}: {
  value?: Group;
  config: Config;
  onClose: () => void;
} & DefinitionEditorProps) {
  const [name, setName] = useState(value?.name ?? "");
  const [targets, setTargets] = useState<TargetRef[]>(value?.targets ?? []);
  const [search, setSearch] = useState("");
  const [groupId] = useState(() => value?.id ?? crypto.randomUUID());
  const draft = JSON.stringify([name, targets]);
  const [initialDraft] = useState(draft);
  const selectedServices = new Set(
    resolveGroup(groupId, {
      ...config,
      groups: { ...config.groups, [groupId]: { id: groupId, name, targets } },
    }),
  );
  const match = Object.values(config.groups).find((recipe) => {
    if (recipe.id === groupId) return false;
    if (name.trim() && recipe.name.toLowerCase() === name.trim().toLowerCase()) return true;
    if (!selectedServices.size) return false;
    const existing = resolveGroup(recipe.id, config);
    return (
      existing.length === selectedServices.size && existing.every((id) => selectedServices.has(id))
    );
  });
  const targetDescriptionPrefix = useId();
  const editing = useDefinitionReview(editor, api.previewRecipe, draft);
  const choices: Array<{ target: TargetRef; name: string; detail: string }> = [
    ...Object.values(config.projects).map((project) => ({
      target: { kind: "project" as const, id: project.id },
      name: project.name,
      detail: `${project.commandIds.length} service${project.commandIds.length === 1 ? "" : "s"} · ${project.baseDir}`,
    })),
    ...Object.values(config.commands).map((command) => ({
      target: { kind: "command" as const, id: command.id },
      name: command.name,
      detail: commandSummary(command),
    })),
    ...Object.values(config.groups)
      .filter((group) => group.id !== groupId)
      .map((group) => ({
        target: { kind: "group" as const, id: group.id },
        name: group.name,
        detail: "Nested recipe",
      })),
  ].filter((choice) =>
    `${choice.name} ${choice.detail}`.toLowerCase().includes(search.toLowerCase()),
  );

  function toggle(target: TargetRef) {
    const exists = targets.some((item) => sameTarget(item, target));
    setTargets(exists ? targets.filter((item) => !sameTarget(item, target)) : [...targets, target]);
  }

  const modal = {
    title: value ? "Edit recipe" : "New recipe",
    subtitle: "Recipes are shared across labs. Runs use only the selected environment.",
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
      <form
        className="service-editor recipe-editor"
        onSubmit={(event) => {
          event.preventDefault();
          void editing.preview({ id: groupId, name: name.trim(), targets });
        }}
      >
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
        {match && (
          <p role="status">
            Existing recipe “{match.name}” matches this name or includes the same services. Reuse it
            or continue with a separate recipe.
          </p>
        )}
        <label>
          Recipe name
          <input
            aria-label="Recipe name"
            required
            value={name}
            onChange={(event) => setName(event.target.value)}
            placeholder="Full development stack"
          />
        </label>
        <label>
          Add targets
          <input
            className="search-input"
            aria-label="Add targets"
            value={search}
            onChange={(event) => setSearch(event.target.value)}
            placeholder="Search stacks, services, and recipes…"
          />
        </label>
        <div className="target-picker">
          {choices.length === 0 && (
            <p className="selection-count">
              {search.trim() ? "No targets match your search." : "No targets are available."}
            </p>
          )}
          {choices.map((choice, index) => {
            const checked = targets.some((item) => sameTarget(item, choice.target));
            const descriptionId = `${targetDescriptionPrefix}-${index}`;
            return (
              <label
                className={checked ? "checked" : ""}
                key={`${choice.target.kind}-${choice.target.id}`}
              >
                <input
                  type="checkbox"
                  aria-label={choice.name}
                  aria-describedby={descriptionId}
                  checked={checked}
                  onChange={() => toggle(choice.target)}
                />
                <span className="target-kind">
                  {{ project: "Stack", command: "Service", group: "Recipe" }[choice.target.kind]}
                </span>
                <div>
                  <strong>{choice.name}</strong>
                  <small id={descriptionId} title={choice.detail}>
                    {choice.detail}
                  </small>
                </div>
              </label>
            );
          })}
        </div>
        <div className="modal-actions">
          <p className="selection-count" role="status">
            {targets.length} target{targets.length === 1 ? "" : "s"} selected ·{" "}
            {selectedServices.size} service{selectedServices.size === 1 ? "" : "s"}
          </p>
          <CancelButton />
          <button className="primary" disabled={editing.previewing || editing.stale} type="submit">
            {editing.previewing ? "Loading preview…" : "Preview recipe"}
          </button>
        </div>
      </form>
    </Modal>
  );
}

function sameTarget(a: TargetRef, b: TargetRef) {
  return a.kind === b.kind && a.id === b.id;
}

function targetName(target: TargetRef, config: Config) {
  return target.kind === "project"
    ? (config.projects[target.id]?.name ?? "Missing project")
    : target.kind === "command"
      ? (config.commands[target.id]?.name ?? "Missing command")
      : (config.groups[target.id]?.name ?? "Missing recipe");
}
