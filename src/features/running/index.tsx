import { useEffect, useMemo, useRef, useState } from "react";
import { Modal, PageHeader } from "../../components/ui";
import {
  aggregateStatus,
  canStop,
  scopedRuntimeEntry,
  instanceId,
  isLive,
  type CommonViewProps,
} from "../../lib/runtime";
import type { LogEntry } from "../../types";
import { useLogViewport } from "./logViewport";
import "./service-console.css";

export function RunningView(
  props: CommonViewProps & {
    logs: LogEntry[];
    labName?: string;
    expired?: boolean;
    selected: string | null;
    onSelect: (id: string | null) => void;
    onClear: () => void;
    search?: string;
    onSearch?: (search: string) => void;
    hasOlder?: boolean;
    loadingOlder?: boolean;
    olderError?: string;
    onLoadOlder?: () => void;
  },
) {
  const [confirmClear, setConfirmClear] = useState(false);
  const [localSearch, setLocalSearch] = useState("");
  const search = props.search ?? localSearch;
  const setSearch = props.onSearch ?? setLocalSearch;
  const [copyLabel, setCopyLabel] = useState("Copy");
  const copyTimer = useRef<number | undefined>(undefined);
  const selectedCommand = props.selected ? props.config.commands[props.selected] : undefined;
  const selected = selectedCommand?.id ?? null;
  const loggedInstances = useMemo(
    () => new Set(props.logs.map((log) => log.instanceId)),
    [props.logs],
  );
  const commands = Object.values(props.config.commands).filter(
    (command) =>
      selected === command.id ||
      scopedRuntimeEntry(props.runtime, props.labId, command.id) ||
      loggedInstances.has(instanceId(props.labId, command.id)),
  );
  const selectedInstance = selected ? instanceId(props.labId, selected) : null;
  const query = search.trim().toLowerCase();
  // Native history matches the complete message before returning a bounded preview.
  const localQuery = props.search === undefined ? query : "";
  const visibleLogs = useMemo(
    () =>
      props.logs.filter(
        (log) =>
          (!selectedInstance || log.instanceId === selectedInstance) &&
          (!localQuery || log.text.toLowerCase().includes(localQuery)),
      ),
    [props.logs, selectedInstance, localQuery],
  );
  const console = useLogViewport(
    visibleLogs,
    JSON.stringify([props.labId, selected, query]),
    Boolean(selected),
    {
      hasOlder: props.hasOlder ?? false,
      loadingOlder: props.loadingOlder ?? false,
      olderError: props.olderError,
      oldestSequence: props.logs[0]?.sequence,
      onLoadOlder: props.onLoadOlder,
    },
  );
  let emptyMessage = "No logs for this lab yet.";
  if (query) emptyMessage = "No logs match your search.";
  else if (selected) emptyMessage = "No logs for this service yet.";
  const selectedEntry = selectedInstance ? props.runtime.get(selectedInstance) : undefined;
  const pending = selected ? props.pendingAction?.({ kind: "command", id: selected }) : undefined;
  const selectedCanStop = canStop(
    selectedEntry?.status,
    selectedCommand?.execution?.cleanup?.executable || selectedCommand?.stopCommand,
    selectedEntry?.managed,
    selectedEntry?.cleanupPending,
  );
  const allStatus = aggregateStatus(
    commands.map((command) => {
      const entry = scopedRuntimeEntry(props.runtime, props.labId, command.id);
      return entry?.statusUnknown ? "unknown" : entry?.status;
    }),
  )
    .toLowerCase()
    .replace(" ", "-");
  const copyVisibleLogs = async () => {
    const text = visibleLogs
      .map((log) => {
        const time = new Date(log.timestamp).toLocaleTimeString();
        const service = props.config.commands[log.commandId]?.name ?? log.commandId;
        return `[${time}] [${service}] ${log.text}`;
      })
      .join("\n");
    try {
      await navigator.clipboard.writeText(text);
      setCopyLabel("Copied");
    } catch {
      setCopyLabel("Copy failed");
    }
    window.clearTimeout(copyTimer.current);
    copyTimer.current = window.setTimeout(() => setCopyLabel("Copy"), 1400);
  };

  useEffect(() => () => window.clearTimeout(copyTimer.current), []);

  return (
    <section className="workspace-page running-page">
      {confirmClear && (
        <Modal
          title={`Clear all logs in ${props.labName ?? props.labId}?`}
          subtitle="This clears retained logs for every service in this lab, including lines hidden by filters. This cannot be undone."
          onClose={() => setConfirmClear(false)}
        >
          <form onSubmit={(event) => event.preventDefault()}>
            <div className="modal-actions">
              <button type="button" onClick={() => setConfirmClear(false)}>
                Cancel
              </button>
              <button
                type="button"
                className="danger-text"
                onClick={() => {
                  setConfirmClear(false);
                  props.onClear();
                }}
              >
                Clear all logs
              </button>
            </div>
          </form>
        </Modal>
      )}
      <PageHeader title="Console" />
      <div className="running-layout">
        <aside className="process-list" aria-label="Services with session output">
          <button
            className={!selected ? "selected" : ""}
            aria-pressed={!selected}
            onClick={() => props.onSelect(null)}
          >
            <span className={`service-light ${allStatus}`} />
            <div>
              <strong>All services</strong>
              <small>{commands.length} visible</small>
            </div>
          </button>
          {commands.map((command) => {
            const entry = scopedRuntimeEntry(props.runtime, props.labId, command.id);
            const status = entry?.statusUnknown ? "unknown" : (entry?.status ?? "stopped");
            return (
              <button
                className={selected === command.id ? "selected" : ""}
                aria-pressed={selected === command.id}
                key={command.id}
                onClick={() => props.onSelect(command.id)}
              >
                <span className={`service-light ${status}`} />
                <div>
                  <strong title={command.name}>{command.name}</strong>
                  <small>
                    {status} ·{" "}
                    {!entry?.health || entry.health === "unknown" ? "health unknown" : entry.health}
                    {status === "running"
                      ? entry?.managed
                        ? " · Handy owned"
                        : " · external"
                      : ""}
                  </small>
                </div>
              </button>
            );
          })}
        </aside>
        <div className="console-panel">
          <div className="console-toolbar">
            <div className="console-query">
              <input
                type="search"
                aria-label="Search session logs"
                value={search}
                onChange={(event) => setSearch(event.target.value)}
                placeholder="Search session logs…"
              />
              <span>
                <span>
                  {visibleLogs.length} {visibleLogs.length === 1 ? "line" : "lines"}
                </span>{" "}
                loaded{!console.isFollowing && " · Paused"}
                {props.expired && " · Older logs expired"}
              </span>
            </div>
            <div className="console-actions">
              {props.hasOlder && (
                <button
                  aria-busy={props.loadingOlder}
                  disabled={props.loadingOlder}
                  onClick={console.loadOlder}
                >
                  {props.loadingOlder ? "Loading older…" : "Load older logs"}
                </button>
              )}
              <button
                className="follow-button"
                disabled={console.isFollowing}
                title={console.isFollowing ? "Following live output" : "Live follow paused"}
                onClick={console.jumpToLatest}
              >
                {console.isFollowing ? "Following" : "Jump to latest"}
              </button>
              <button
                disabled={visibleLogs.length === 0}
                title="Copy all loaded matching lines"
                onClick={copyVisibleLogs}
              >
                {copyLabel}
              </button>
              {selected && (
                <div className="console-service-actions">
                  <button
                    type="button"
                    onClick={() => props.onEstimate({ kind: "command", id: selected })}
                  >
                    Estimate
                  </button>
                  {pending || selectedEntry?.statusUnknown ? (
                    <button disabled>{pending || "Status unknown"}</button>
                  ) : selectedCanStop ? (
                    <button
                      className="stop"
                      onClick={() => props.onStop({ kind: "command", id: selected })}
                    >
                      Stop
                    </button>
                  ) : isLive(selectedEntry?.status) ? (
                    <button disabled>Running outside Handy</button>
                  ) : (
                    <button onClick={() => props.onRun({ kind: "command", id: selected })}>
                      Run
                    </button>
                  )}
                </div>
              )}
              <button
                className="clear-lab-logs"
                disabled={props.logs.length === 0}
                onClick={() => setConfirmClear(true)}
              >
                Clear lab logs
              </button>
            </div>
            {props.olderError && (
              <p className="older-logs-error" role="status">
                {props.olderError}
              </p>
            )}
          </div>
          <div
            className="console"
            role="region"
            aria-label="Session log output"
            tabIndex={0}
            ref={console.viewport}
            onScroll={console.onScroll}
            onWheel={(event) => console.onWheel(event.deltaY)}
          >
            {visibleLogs.length === 0 ? (
              <div className="console-empty">{emptyMessage}</div>
            ) : (
              <div className="log-viewport" style={{ height: console.height }}>
                {console.rows.map(({ log, top }) => (
                  <div
                    className={`log-line ${log.stream}${selected ? " selected-log" : ""}`}
                    data-sequence={log.sequence}
                    key={log.sequence}
                    style={{ top }}
                  >
                    <time>{new Date(log.timestamp).toLocaleTimeString()}</time>
                    {!selected && (
                      <b title={props.config.commands[log.commandId]?.name ?? log.commandId}>
                        {props.config.commands[log.commandId]?.name ?? log.commandId}
                      </b>
                    )}
                    <span>{log.text}</span>
                  </div>
                ))}
              </div>
            )}
          </div>
        </div>
      </div>
    </section>
  );
}
