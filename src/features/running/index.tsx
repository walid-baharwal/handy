import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { PageHeader } from "../../components/ui";
import {
  aggregateStatus,
  canStop,
  scopedRuntimeEntry,
  instanceId,
  isLive,
  type CommonViewProps,
} from "../../lib/runtime";
import type { LogEntry } from "../../types";

export function RunningView(
  props: CommonViewProps & {
    logs: LogEntry[];
    selected: string | null;
    onSelect: (id: string | null) => void;
    onClear: () => void;
  },
) {
  const [search, setSearch] = useState("");
  const [isFollowing, setIsFollowing] = useState(true);
  const [copyLabel, setCopyLabel] = useState("Copy");
  const consoleRef = useRef<HTMLDivElement>(null);
  const followLogs = useRef(true);
  const copyTimer = useRef<number | undefined>(undefined);
  const loggedInstances = new Set(props.logs.map((log) => log.instanceId));
  const commands = Object.values(props.config.commands).filter(
    (command) =>
      scopedRuntimeEntry(props.runtime, props.labId, command.id) ||
      loggedInstances.has(instanceId(props.labId, command.id)),
  );
  const selectedInstance = props.selected ? instanceId(props.labId, props.selected) : null;
  const visibleLogs = props.logs.filter(
    (log) =>
      (!selectedInstance || log.instanceId === selectedInstance) &&
      (!search || log.text.toLowerCase().includes(search.toLowerCase())),
  );
  const lastVisibleSequence = visibleLogs.at(-1)?.sequence;
  const selectedEntry = selectedInstance ? props.runtime.get(selectedInstance) : undefined;
  const selectedCommand = props.selected ? props.config.commands[props.selected] : undefined;
  const selectedCanStop = canStop(
    selectedEntry?.status,
    selectedCommand?.stopCommand,
    selectedEntry?.managed,
    selectedEntry?.cleanupPending,
  );
  const allStatus = aggregateStatus(
    commands.map((command) => scopedRuntimeEntry(props.runtime, props.labId, command.id)?.status),
  )
    .toLowerCase()
    .replace(" ", "-");
  const followLatest = () => {
    followLogs.current = true;
    setIsFollowing(true);
    const console = consoleRef.current;
    if (console) console.scrollTop = console.scrollHeight;
  };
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

  useLayoutEffect(() => {
    followLatest();
  }, [props.selected, search]);

  useLayoutEffect(() => {
    const console = consoleRef.current;
    if (console && followLogs.current) console.scrollTop = console.scrollHeight;
  }, [lastVisibleSequence]);

  return (
    <section className="running-page">
      <PageHeader
        eyebrow="Control room / live output"
        title="The machine is talking."
        description="Everything Handy starts in this session, collected without asking you to hunt through terminal tabs."
      />
      <div className="running-layout">
        <aside className="process-list">
          <button
            className={!props.selected ? "selected" : ""}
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
            const status = entry?.status ?? "stopped";
            return (
              <button
                className={props.selected === command.id ? "selected" : ""}
                key={command.id}
                onClick={() => props.onSelect(command.id)}
              >
                <span className={`service-light ${status}`} />
                <div>
                  <strong>{command.name}</strong>
                  <small>
                    {status} · {entry?.health ?? "unknown"} health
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
            <input
              value={search}
              onChange={(event) => setSearch(event.target.value)}
              placeholder="Search session logs…"
            />
            <span>{visibleLogs.length} lines</span>
            <button disabled={isFollowing} onClick={followLatest}>
              {isFollowing ? "Following" : "Paused"}
            </button>
            <button disabled={visibleLogs.length === 0} onClick={copyVisibleLogs}>
              {copyLabel}
            </button>
            <button disabled={visibleLogs.length === 0} onClick={props.onClear}>
              Clear
            </button>
            {props.selected && (
              <button
                type="button"
                onClick={() => props.onEstimate({ kind: "command", id: props.selected! })}
              >
                Estimate
              </button>
            )}
            {props.selected &&
              (selectedCanStop ? (
                <button
                  className="stop"
                  onClick={() => props.onStop({ kind: "command", id: props.selected! })}
                >
                  Stop
                </button>
              ) : isLive(selectedEntry?.status) ? (
                <button disabled>Running outside Handy</button>
              ) : (
                <button onClick={() => props.onRun({ kind: "command", id: props.selected! })}>
                  Run
                </button>
              ))}
          </div>
          <div
            className="console"
            ref={consoleRef}
            onScroll={(event) => {
              const console = event.currentTarget;
              const next = console.scrollHeight - console.scrollTop - console.clientHeight <= 24;
              followLogs.current = next;
              setIsFollowing((current) => (current === next ? current : next));
            }}
          >
            {visibleLogs.length === 0 ? (
              <div className="console-empty">Logs will appear here when a command runs.</div>
            ) : (
              visibleLogs.map((log) => (
                <div
                  className={`log-line ${log.stream}${props.selected ? " selected-log" : ""}`}
                  key={log.sequence}
                >
                  <time>{new Date(log.timestamp).toLocaleTimeString()}</time>
                  {!props.selected && (
                    <b>{props.config.commands[log.commandId]?.name ?? log.commandId}</b>
                  )}
                  <span>{log.text}</span>
                </div>
              ))
            )}
          </div>
        </div>
      </div>
    </section>
  );
}
