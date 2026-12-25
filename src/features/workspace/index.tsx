import {
  Fragment,
  useId,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  type ReactNode,
} from "react";
import { invoke } from "@tauri-apps/api/core";
import { Modal, Status } from "../../components/ui";
import {
  aggregateStatus,
  canStop,
  DEFAULT_LAB_ID,
  hasDesktopActivation,
  isLive,
  resolveGroup,
  scopedRuntimeEntry,
  type CommonViewProps,
} from "../../lib/runtime";
import type { HandyCommand, RuntimeEntry, TargetRef } from "../../types";
import { commandSummary } from "../definitions/process";
import type { GraphPlan } from "../readiness/types";
import { resources } from "../resources/api";

// Keep large recipes cheap to open while keeping small recipes immediately visible.
const recipeSummaryThreshold = 24;
const initial = { search: "", health: "", owner: "", stack: "" };
export interface WorkspaceMemory {
  filters: typeof initial;
  expansions: Map<string, boolean>;
  y: number;
  focused?: string;
  anchor?: { id: string; offset: number };
}
export interface WorkspaceProps extends CommonViewProps {
  memory: Map<string, WorkspaceMemory>;
  unresolvedServices: ReadonlySet<string>;
  onLogs: (id: string) => void;
}
export interface ServiceActions {
  pendingTrust: ReadonlySet<string>;
  onReviewTrust: (id: string) => void;
  onPortableBindings: (id: string) => void;
  onBindings: (id: string) => void;
  onVersions: (id: string) => void;
  onReadiness: (id: string) => void;
}

function ownership(entry?: RuntimeEntry, count = 0) {
  if (entry?.statusUnknown) return "unknown";
  if (entry?.managed) return count > 1 ? "shared" : "managed";
  return isLive(entry?.status) ? "external" : "idle";
}
function stoppable(command: HandyCommand, entry?: RuntimeEntry) {
  return canStop(
    entry?.status,
    command.execution?.cleanup?.executable || command.stopCommand,
    entry?.managed,
    entry?.cleanupPending,
  );
}
function source(entry?: RuntimeEntry) {
  return entry?.worktree?.revision ?? entry?.container?.imageId;
}

function ServiceDetail({ data, command }: { data: WorkspaceProps; command: HandyCommand }) {
  const { id } = command;
  const { labId } = data;
  const entry = scopedRuntimeEntry(data.runtime, labId, id);
  const [dependencies, setDependencies] = useState("Loading…");
  const [limits, setLimits] = useState("Loading…");
  useEffect(() => {
    let active = true;
    void invoke<GraphPlan>("preview_launch_plan", { labId, target: { kind: "command", id } })
      .then((plan) => {
        if (active)
          setDependencies(
            plan.edges
              .filter((edge) => edge.serviceId === id)
              .map((edge) => edge.prerequisite + " · " + edge.condition)
              .join(", ") || "None",
          );
      })
      .catch(() => {
        if (active) setDependencies("Unavailable");
      });
    void resources
      .policy(labId)
      .then((policy) => {
        if (!active) return;
        const service = policy.services.find((item) => item.serviceId === id);
        const cap = service?.appliedLimits;
        setLimits(
          [
            service?.limitState,
            cap?.cpuMillis != null && cap.cpuMillis / 1000 + " CPU",
            cap?.memoryBytes != null && cap.memoryBytes / 1048576 + " MiB",
          ]
            .filter(Boolean)
            .join(" · ") || "Unavailable",
        );
      })
      .catch(() => {
        if (active) setLimits("Unavailable");
      });
    return () => {
      active = false;
    };
  }, [labId, id]);
  const owners = data.activations.filter(
    (a) =>
      (a.labId ?? DEFAULT_LAB_ID) === labId &&
      !["stopped", "interrupted"].includes(a.state) &&
      a.serviceIds.includes(id),
  );
  const failure = data.operations
    ?.filter((op) => {
      if ((op.labId ?? DEFAULT_LAB_ID) !== labId) return false;
      return (
        op.results.some((r) => r.commandId === id && r.status === "failed") ||
        (op.target?.kind === "command" && op.target.id === id && op.state === "failed")
      );
    })
    .sort((a, b) => b.createdAt - a.createdAt)[0];
  const facts = data.reuseFacts?.[id];
  return (
    <dl className="service-details">
      <dt>Service ID</dt>
      <dd>{id}</dd>
      <dt>Stack folder</dt>
      <dd>{data.config.projects[command.projectId]?.baseDir || "Local folder required"}</dd>
      <dt>Working directory</dt>
      <dd>{command.cwd || "."}</dd>
      <dt>Source</dt>
      <dd>
        {source(entry) ??
          (data.unresolvedServices.has(id) ? "Local execution required" : commandSummary(command))}
        {entry?.worktree?.dirty ? " · modified" : ""}
      </dd>
      {source(entry) && !data.unresolvedServices.has(id) && (
        <>
          <dt>Command</dt>
          <dd>{commandSummary(command)}</dd>
        </>
      )}
      <dt>Dependencies</dt>
      <dd>{dependencies}</dd>
      <dt>Effective limits</dt>
      <dd>{limits}</dd>
      <dt>Owners {facts ? "(" + facts.ownershipCount + ")" : ""}</dt>
      <dd>
        {owners.map((a) => (
          <div key={a.id}>
            {a.actor.kind === "ui" ? "Desktop" : "Agent"} · {a.target.id} · {a.id}
          </div>
        ))}
        {!owners.length && (ownership(entry) === "external" ? "External" : "No active claims")}
        {owners.length > 0 && <p>Review individual runs in Runtime activity.</p>}
      </dd>
      {facts && (
        <>
          <dt>Reuse guidance</dt>
          <dd>{facts.action.replace(/([A-Z])/g, " $1").toLowerCase()}</dd>
        </>
      )}
      <dt>Last failure</dt>
      <dd>
        {failure?.results.find((r) => r.commandId === id)?.message ??
          failure?.error?.message ??
          failure?.state ??
          "None in recent activity"}
      </dd>
    </dl>
  );
}

export function Workspace({
  data,
  recipe = false,
  actions,
  service,
}: {
  data: WorkspaceProps;
  recipe?: boolean;
  actions: (id: string, busy: boolean) => ReactNode;
  service?: ServiceActions;
}) {
  const { config, labId, memory } = data;
  const key = (recipe ? "recipe:" : "stack:") + labId;
  const section = useRef<HTMLDivElement>(null);
  const [saved] = useState<WorkspaceMemory>(
    () => memory.get(key) ?? { filters: initial, expansions: new Map(), y: 0 },
  );
  const [filters, setFilters] = useState(saved.filters);
  const [expansions, setExpansions] = useState(saved.expansions);
  const [detail, setDetail] = useState<TargetRef>();
  useLayoutEffect(() => {
    const root = section.current;
    const main = root?.closest("main");
    if (!main || !root) return;
    memory.set(key, saved);
    main.scrollTop = saved.y;
    const controls = Array.from(root.querySelectorAll<HTMLElement>("[data-focus]"));
    const anchor = saved.anchor;
    const top = main.getBoundingClientRect().top;
    if (anchor) {
      const match = controls.find((el) => el.dataset.focus === anchor.id);
      if (match) main.scrollTop += match.getBoundingClientRect().top - top - anchor.offset;
    }
    if (saved.focused) {
      const button = controls.find((el) => el.dataset.focus === saved.focused);
      if (button) {
        button.focus({ preventScroll: true });
        if (saved.focused.startsWith("logs:"))
          button.scrollIntoView({ block: "nearest", behavior: "instant" });
      } else {
        const heading = root.closest("section")?.querySelector("h1");
        if (heading) {
          heading.tabIndex = -1;
          heading.focus();
        }
      }
    }
    return () => {
      saved.y = main.scrollTop;
      saved.anchor = undefined;
      const top = main.getBoundingClientRect().top;
      if (saved.y > 0)
        for (const row of root.querySelectorAll<HTMLElement>('[data-focus^="logs:"]')) {
          const offset = row.getBoundingClientRect().top - top;
          if (offset >= 36 && offset < main.clientHeight && row.dataset.focus) {
            saved.anchor = { id: row.dataset.focus, offset };
            break;
          }
        }
    };
  }, [key, memory, saved]);
  useLayoutEffect(() => {
    saved.filters = filters;
    saved.expansions = expansions;
  }, [saved, filters, expansions]);
  const entryFor = (id: string) => scopedRuntimeEntry(data.runtime, labId, id);
  const ownerCount = (id: string) =>
    data.reuseFacts?.[id]?.ownershipCount ??
    data.activations.filter(
      (a) =>
        (a.labId ?? DEFAULT_LAB_ID) === labId &&
        !["stopped", "interrupted"].includes(a.state) &&
        a.serviceIds.includes(id),
    ).length;
  const ownerFor = (id: string) =>
    data.reuseFacts?.[id]?.action === "observeRemote"
      ? "remote"
      : ownership(entryFor(id), ownerCount(id));
  const prefix = useId();
  const search = filters.search.trim().toLowerCase();
  const filtering = Object.values(filters).some(Boolean);
  const matches = (name: string, id: string) => (name + " " + id).toLowerCase().includes(search);
  const items = Object.values(recipe ? config.groups : config.projects);
  const groups = items.flatMap(({ id, name }) => {
    const ids = recipe ? resolveGroup(id, config) : config.projects[id].commandIds;
    const all = ids.map((i) => config.commands[i]).filter(Boolean);
    const parentMatch = matches(name, id);
    const visible = all.filter(
      (c) =>
        (parentMatch || matches(c.name, c.id)) &&
        (!filters.stack || filters.stack === c.projectId) &&
        (!filters.health || filters.health === (entryFor(c.id)?.health ?? "unknown")) &&
        (!filters.owner || filters.owner === ownerFor(c.id)),
    );
    return visible.length ||
      (!ids.length &&
        parentMatch &&
        !filters.health &&
        !filters.owner &&
        (!filters.stack || filters.stack === id))
      ? [{ id, name, all, visible }]
      : [];
  });
  const command = detail?.kind === "command" ? config.commands[detail.id] : undefined;
  const parent =
    detail?.kind === "project"
      ? config.projects[detail.id]
      : detail?.kind === "group"
        ? config.groups[detail.id]
        : undefined;
  const members = parent
    ? "commandIds" in parent
      ? parent.commandIds
      : resolveGroup(parent.id, config)
    : [];
  const busy = members.some(
    (id) => config.commands[id] && stoppable(config.commands[id], entryFor(id)),
  );
  const label = recipe ? "recipes" : "stacks";
  return (
    <div
      ref={section}
      onFocusCapture={(event) => {
        if (event.target.dataset.focus) saved.focused = event.target.dataset.focus;
      }}
    >
      <div className="workspace-filters">
        <input
          data-focus="search"
          type="search"
          aria-label={`Search ${label} and services`}
          placeholder={`Search ${label} and services`}
          value={filters.search}
          onChange={(e) => setFilters({ ...filters, search: e.target.value })}
        />
        <select
          data-focus="stack"
          aria-label="Stack"
          value={filters.stack}
          onChange={(e) => setFilters({ ...filters, stack: e.target.value })}
        >
          <option value="">All stacks</option>
          {Object.values(config.projects).map((p) => (
            <option key={p.id} value={p.id}>
              {p.name}
            </option>
          ))}
        </select>
        <select
          data-focus="health"
          aria-label="Health"
          value={filters.health}
          onChange={(e) => setFilters({ ...filters, health: e.target.value })}
        >
          <option value="">Any health</option>
          <option value="healthy">Healthy</option>
          <option value="unhealthy">Unhealthy</option>
          <option value="unknown">Unknown</option>
        </select>
        <select
          data-focus="owner"
          aria-label="Ownership"
          value={filters.owner}
          onChange={(e) => setFilters({ ...filters, owner: e.target.value })}
        >
          <option value="">All owners</option>
          {["managed", "shared", "external", "remote", "idle", "unknown"].map((owner) => (
            <option key={owner} value={owner}>
              {owner[0].toUpperCase() + owner.slice(1)}
            </option>
          ))}
        </select>
        <button
          disabled={!filtering}
          onClick={() => {
            setFilters(initial);
            section.current?.querySelector("input")?.focus();
          }}
        >
          Reset
        </button>
      </div>
      {!groups.length ? (
        <p role="status" className="workspace-no-results">
          No matches. Adjust your search or reset the filters.
        </p>
      ) : (
        <div className="table-shell workspace-shell">
          <table className="control-table workspace-table">
            <thead>
              <tr>
                <th>{recipe ? "Recipe" : "Stack"} / service</th>
                <th>State</th>
                <th>Health</th>
                <th>Ownership</th>
                <th>Controls</th>
              </tr>
            </thead>
            <tbody>
              {groups.map(({ id, name, all, visible }, index) => {
                const target: TargetRef = { kind: recipe ? "group" : "project", id };
                const owned = hasDesktopActivation(target, data.activations, labId);
                const pending = data.pendingAction?.(target);
                const unknown = all.some((c) => entryFor(c.id)?.statusUnknown);
                const reason = !all.length
                  ? "No services"
                  : unknown
                    ? "Check status first"
                    : labId === DEFAULT_LAB_ID && all.some((c) => data.unresolvedServices.has(c.id))
                      ? "Local requirements missing"
                      : "";
                const expansionKey = (filtering ? "filtered:" : "all:") + id;
                const expanded =
                  expansions.get(expansionKey) ??
                  (filtering || !recipe || all.length <= recipeSummaryThreshold);
                const heading = prefix + "-" + index;
                const hidden = !expanded || visible.length !== all.length;
                const primary = owned ? "Stop" : "Run";
                return (
                  <Fragment key={id}>
                    <tr
                      className={`table-parent-row tone-${index % 4} ${recipe ? "recipe-parent-row" : ""}`}
                    >
                      <th scope="row">
                        <div className="workspace-name">
                          <button
                            className="expander"
                            data-focus={"toggle:" + id}
                            aria-label={(expanded ? "Collapse " : "Expand ") + name}
                            aria-expanded={expanded}
                            onClick={() =>
                              setExpansions(new Map(expansions).set(expansionKey, !expanded))
                            }
                          >
                            {expanded ? "▾" : "▸"}
                          </button>
                          <span>
                            <strong id={heading} title={name}>
                              {name}
                            </strong>
                            <small>
                              {visible.length !== all.length ? visible.length + " of " : ""}
                              {all.length} service{all.length === 1 ? "" : "s"}
                            </small>
                          </span>
                        </div>
                      </th>
                      <td colSpan={3}>
                        <Status
                          label={
                            unknown
                              ? "Unknown"
                              : aggregateStatus(all.map((c) => entryFor(c.id)?.status))
                          }
                        />
                        {!owned && reason && <small>{reason}</small>}
                      </td>
                      <td>
                        <div className="manage-actions">
                          <button
                            aria-describedby={heading}
                            data-focus={"primary:" + id}
                            className={owned ? "stop" : "primary compact"}
                            disabled={!!pending || (!owned && !!reason)}
                            onClick={() => (owned ? data.onStop(target) : data.onRun(target))}
                          >
                            {pending ??
                              (hidden
                                ? primary + " all " + all.length
                                : primary + (recipe ? "" : " stack"))}
                          </button>
                          <button
                            data-focus={"more:" + id}
                            aria-label={"More for " + name}
                            aria-haspopup="dialog"
                            onClick={() => setDetail(target)}
                          >
                            More
                          </button>
                        </div>
                      </td>
                    </tr>
                    {expanded &&
                      visible.map((c, i) => {
                        const entry = entryFor(c.id);
                        const status = entry?.status ?? "stopped";
                        const ref: TargetRef = { kind: "command", id: c.id };
                        const pending = data.pendingAction?.(ref);
                        const stop = stoppable(c, entry);
                        const count = ownerCount(c.id);
                        const shared = count > 1;
                        const claim = hasDesktopActivation(ref, data.activations, labId);
                        const noteId = heading + "-" + i;
                        const revision = source(entry)
                          ?.replace(/^sha256:/, "")
                          .slice(0, 10);
                        const unavailable =
                          stop && count > 0 && !claim
                            ? "Owned by another run"
                            : entry?.statusUnknown
                              ? "Check status"
                              : isLive(status) && !stop
                                ? "External run"
                                : "";
                        const focus = JSON.stringify([id, c.id]);
                        return (
                          <tr className="table-child-row" key={c.id}>
                            <th scope="row">
                              <div className="workspace-name">
                                <span className={`service-light ${status}`} />
                                <span>
                                  <strong id={noteId} title={c.name}>
                                    {c.name}
                                  </strong>
                                  {revision && (
                                    <code>
                                      {revision}
                                      {entry?.worktree?.dirty ? " + edits" : ""}
                                    </code>
                                  )}
                                </span>
                              </div>
                            </th>
                            <td>
                              <Status label={entry?.statusUnknown ? "Unknown" : status} />
                            </td>
                            <td className={entry?.health === "unhealthy" ? "danger-text" : ""}>
                              {entry?.health ?? "unknown"}
                            </td>
                            <td>
                              {ownerFor(c.id)}
                              {shared ? " · " + count : ""}
                            </td>
                            <td>
                              <div className="manage-actions">
                                <button
                                  aria-describedby={noteId}
                                  data-focus={"logs:" + focus}
                                  onClick={() => {
                                    saved.focused = "logs:" + focus;
                                    data.onLogs(c.id);
                                  }}
                                >
                                  Logs
                                </button>
                                {pending ? (
                                  <button disabled>{pending}</button>
                                ) : service &&
                                  labId === DEFAULT_LAB_ID &&
                                  data.unresolvedServices.has(c.id) ? (
                                  <button onClick={() => service.onPortableBindings(c.id)}>
                                    Local requirements
                                  </button>
                                ) : service && service.pendingTrust.has(c.id) ? (
                                  <button onClick={() => service.onReviewTrust(c.id)}>
                                    Review execution
                                  </button>
                                ) : (
                                  <button
                                    aria-describedby={noteId}
                                    data-focus={"action:" + focus}
                                    disabled={!!unavailable}
                                    className={stop ? "stop" : ""}
                                    onClick={() => (stop ? data.onStop(ref) : data.onRun(ref))}
                                  >
                                    {unavailable || (stop ? (shared ? "Release" : "Stop") : "Run")}
                                  </button>
                                )}
                                <button
                                  data-focus={"details:" + focus}
                                  aria-label={"More for " + c.name}
                                  aria-haspopup="dialog"
                                  onClick={() => setDetail(ref)}
                                >
                                  More
                                </button>
                              </div>
                            </td>
                          </tr>
                        );
                      })}
                  </Fragment>
                );
              })}
            </tbody>
          </table>
        </div>
      )}
      {detail && (command || parent) && (
        <Modal
          title={(command ?? parent)?.name ?? "Details"}
          subtitle={command ? "Service details" : recipe ? "Recipe details" : "Stack details"}
          onClose={() => setDetail(undefined)}
        >
          <div
            className="detail-actions"
            onClick={(e) => {
              if ((e.target as HTMLElement).closest("button")) setDetail(undefined);
            }}
          >
            {parent && actions(parent.id, busy)}
            {command && service && (
              <>
                <button onClick={() => service.onBindings(command.id)}>Bindings</button>
                <button onClick={() => service.onVersions(command.id)}>Versions</button>
                <button onClick={() => service.onReadiness(command.id)}>Readiness</button>
                {data.unresolvedServices.has(command.id) && (
                  <button onClick={() => service.onPortableBindings(command.id)}>
                    Local requirements
                  </button>
                )}
              </>
            )}
            <button onClick={() => data.onEstimate(detail)}>Estimate</button>
          </div>
          {command && <ServiceDetail data={data} command={command} />}
          {parent && (
            <div className="workspace-parent-detail">
              <p>
                {"baseDir" in parent
                  ? parent.baseDir
                  : members.map((i) => config.commands[i]?.name ?? i).join(", ")}
              </p>
              {busy && (
                <p>Stop active services before removing this {recipe ? "recipe" : "stack"}.</p>
              )}
            </div>
          )}
        </Modal>
      )}
    </div>
  );
}

export function Drawer({ label, children }: { label: ReactNode; children: ReactNode }) {
  const details = useRef<HTMLDetailsElement>(null);
  const [open, setOpen] = useState(false);
  useLayoutEffect(() => {
    const element = details.current;
    const panel = element?.closest(".shell-activity");
    const main = panel?.closest("main");
    if (!open || !element || !panel || !main) return;
    const place = () => {
      // The list can scroll behind a fixed drawer before a resize.
      const top = Math.max(main.getBoundingClientRect().top, panel.getBoundingClientRect().bottom);
      element.style.setProperty("--drawer-top", Math.min(top + 4, window.innerHeight * 0.4) + "px");
    };
    const observer = new ResizeObserver(place);
    observer.observe(panel);
    observer.observe(main);
    place();
    return () => observer.disconnect();
  }, [open]);
  useEffect(() => {
    const element = details.current;
    if (!open || !element) return;
    const closeOutside = (e: Event) => {
      if (e.target instanceof Element && !e.target.closest(".shell-activity, .modal-backdrop"))
        element.open = false;
    };
    const escape = (e: KeyboardEvent) => {
      if (e.key === "Escape" && !document.querySelector("[data-handy-modal]")) {
        element.open = false;
        element.querySelector("summary")?.focus();
      }
    };
    document.addEventListener("keydown", escape, true);
    document.addEventListener("pointerdown", closeOutside);
    document.addEventListener("focusin", closeOutside);
    return () => {
      document.removeEventListener("keydown", escape, true);
      document.removeEventListener("pointerdown", closeOutside);
      document.removeEventListener("focusin", closeOutside);
    };
  }, [open]);
  return (
    <details
      ref={details}
      className="shell-disclosure"
      onToggle={(e) => {
        const current = e.currentTarget;
        if (current.open)
          for (const other of document.querySelectorAll<HTMLDetailsElement>(
            ".shell-disclosure[open]",
          ))
            if (other !== current) other.open = false;
        setOpen(current.open);
      }}
    >
      <summary>{label}</summary>
      {open && <div className="shell-drawer">{children}</div>}
    </details>
  );
}
