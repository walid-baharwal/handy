import type { DesktopLogHistoryPage, LogCursor, LogEntry, LogPage } from "../types";

export interface LogWindowView {
  entries: LogEntry[];
  expired: boolean;
  hasOlder: boolean;
  loadingOlder: boolean;
  olderError: string;
  error: string;
}

export const emptyLogWindow: LogWindowView = {
  entries: [],
  expired: false,
  hasOlder: false,
  loadingOlder: false,
  olderError: "",
  error: "",
};

interface Source {
  labId: string;
  sessionId: string;
  commandId?: string;
  contains?: string;
  history(before?: string): Promise<DesktopLogHistoryPage>;
  tail(cursor: LogCursor): Promise<LogPage>;
  clear(): Promise<number>;
  publish(view: LogWindowView): void;
}

function message(cause: unknown) {
  if (typeof cause === "object" && cause && "message" in cause) return String(cause.message);
  return String(cause);
}

export function createLogWindow(source: Source) {
  let state = emptyLogWindow;
  let cursor: LogCursor | undefined;
  let before: string | undefined;
  let epoch: number | undefined;
  let earliest = 0;
  let fence = 0;
  let disposed = false;
  let clearing = false;
  let refreshing = false;
  let paging = false;
  const contains = source.contains?.toLowerCase();

  function validCursor(next: LogCursor) {
    return next.sessionId === source.sessionId && (next.labId ?? "default") === source.labId;
  }

  function commit(changes: Partial<LogWindowView>) {
    state = { ...state, ...changes };
    source.publish(state);
  }

  function merge(incoming: LogEntry[], kind: "latest" | "older" | "tail") {
    // All pages share the native ring's retention budget. Advancing its floor
    // keeps this a subset of retained entries without imposing a second limit
    // that would prevent readers from reaching older retained rows.
    let prior = kind === "latest" ? [] : state.entries;
    const evicted = prior.length > 0 && prior[0].sequence < earliest;
    if (evicted) {
      const firstRetained = prior.findIndex((entry) => entry.sequence >= earliest);
      prior = firstRetained < 0 ? [] : prior.slice(firstRetained);
      if (kind === "tail") before = undefined;
    }
    const edge = kind === "older" ? prior[0]?.sequence : prior.at(-1)?.sequence;
    const fresh = incoming.filter(
      (row) =>
        row.labId === source.labId &&
        row.sequence >= earliest &&
        (edge === undefined || (kind === "older" ? row.sequence < edge : row.sequence > edge)) &&
        (!source.commandId || row.commandId === source.commandId) &&
        (kind !== "tail" || !contains || row.text.toLowerCase().includes(contains)),
    );
    const entries = !fresh.length
      ? prior
      : kind === "older"
        ? [...fresh, ...prior]
        : [...prior, ...fresh];
    if (entries !== state.entries || Boolean(before) !== state.hasOlder) {
      commit({ entries, expired: evicted || state.expired, hasOlder: Boolean(before) });
    }
  }

  function setLatest(page: DesktopLogHistoryPage) {
    if (!validCursor(page.watermark)) {
      cursor = undefined;
      before = undefined;
      commit({ ...emptyLogWindow });
      return;
    }
    earliest = Math.max(earliest, page.earliestSequence);
    epoch = page.epoch;
    cursor = page.watermark;
    before = page.hasOlder ? page.olderCursor : undefined;
    merge(page.entries, "latest");
  }

  async function refresh() {
    if (disposed || refreshing || clearing) return;
    refreshing = true;
    let currentFence = fence;
    try {
      if (!cursor) {
        const page = await source.history();
        if (!disposed && fence === currentFence) setLatest(page);
      } else {
        const base = cursor;
        const page = await source.tail(base);
        if (disposed || fence !== currentFence || cursor !== base) return;
        if (page.gap || page.reset || !validCursor(page.cursor)) {
          fence += 1;
          currentFence = fence;
          cursor = undefined;
          before = undefined;
          commit({ ...emptyLogWindow, expired: true });
          const replacement = await source.history();
          if (!disposed && fence === currentFence) setLatest(replacement);
          return;
        }
        cursor = page.cursor;
        earliest = Math.max(earliest, page.earliestSequence);
        merge(page.entries, "tail");
        if (page.hasMore && page.cursor.sequence > base.sequence) return true;
      }
      if (!disposed && fence === currentFence && state.error) commit({ error: "" });
    } catch (cause) {
      if (!disposed && fence === currentFence) commit({ error: message(cause) });
    } finally {
      refreshing = false;
    }
  }

  async function loadOlder() {
    if (disposed || paging || clearing || !before) return;
    paging = true;
    const requested = before;
    const currentFence = fence;
    commit({ loadingOlder: true, olderError: "" });
    try {
      const page = await source.history(requested);
      if (disposed || fence !== currentFence || before !== requested) return;
      if (!validCursor(page.watermark)) return;
      if (page.reset || page.epoch !== epoch) {
        fence += 1;
        commit({ expired: true });
        setLatest(page);
        return;
      }
      earliest = Math.max(earliest, page.earliestSequence);
      before =
        page.hasOlder && page.entries.length > 0 && page.olderCursor !== requested
          ? page.olderCursor
          : undefined;
      merge(page.entries, "older");
    } catch (cause) {
      if (!disposed && fence === currentFence) commit({ olderError: message(cause) });
    } finally {
      paging = false;
      if (!disposed && state.loadingOlder) commit({ loadingOlder: false });
    }
  }

  async function clear() {
    if (disposed || clearing) return;
    clearing = true;
    fence += 1;
    const currentFence = fence;
    try {
      const boundary = await source.clear();
      if (disposed || fence !== currentFence) return;
      earliest = Math.max(earliest, boundary);
      cursor = undefined;
      before = undefined;
      commit({ ...emptyLogWindow });
      const latest = await source.history();
      if (!disposed && fence === currentFence) setLatest(latest);
    } catch (cause) {
      if (!disposed && fence === currentFence) commit({ error: message(cause) });
    } finally {
      clearing = false;
    }
  }

  return {
    refresh,
    loadOlder,
    clear,
    view: () => state,
    dispose() {
      disposed = true;
    },
  };
}
