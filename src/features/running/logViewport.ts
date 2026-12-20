import { useLayoutEffect, useMemo, useRef, useState, type UIEvent } from "react";
import type { LogEntry } from "../../types";

const OVERSCAN = 180;
const FOLLOW_THRESHOLD = 24;
const OLDER_THRESHOLD = 140;
const ROW_HEIGHT = 22;
const WRAPPED_LINE_HEIGHT = 18;

type Row = { log: LogEntry; top: number; height: number };

function rowAt(rows: Row[], offset: number) {
  let first = 0;
  let last = rows.length;
  while (first < last) {
    const middle = Math.floor((first + last) / 2);
    const row = rows[middle];
    if (row.top + row.height <= offset) first = middle + 1;
    else last = middle;
  }
  return first;
}

export function useLogViewport(
  logs: LogEntry[],
  scope: string,
  selected: boolean,
  history: {
    hasOlder: boolean;
    loadingOlder: boolean;
    olderError?: string;
    oldestSequence?: number;
    onLoadOlder?: () => void;
  },
) {
  const viewport = useRef<HTMLDivElement>(null);
  const anchor = useRef<{ sequence: number; offset: number } | undefined>(undefined);
  const previousScope = useRef(scope);
  const following = useRef(true);
  const scrollTop = useRef(0);
  const requestedBefore = useRef<{ scope: string; sequence?: number } | undefined>(undefined);
  const measurements = useRef(new Map<number, number>());
  const measuredWidth = useRef(0);
  const measuredMode = useRef(selected);
  const [isFollowing, setIsFollowing] = useState(true);
  const [position, setPosition] = useState(0);
  const [size, setSize] = useState({ width: 0, height: 0 });
  const [measurementsVersion, setMeasurementsVersion] = useState(0);

  const layout = useMemo(() => {
    const charsPerLine = Math.max(16, Math.floor((size.width - (selected ? 107 : 233)) / 6.6));
    const bySequence = new Map<number, Row>();
    let height = 0;
    const rows = logs.map((log) => {
      const estimate =
        ROW_HEIGHT + Math.floor(log.text.length / charsPerLine) * WRAPPED_LINE_HEIGHT;
      const row = {
        log,
        top: height,
        height:
          (measuredMode.current === selected
            ? measurements.current.get(log.sequence)
            : undefined) ?? estimate,
      };
      bySequence.set(log.sequence, row);
      height += row.height;
      return row;
    });
    return { rows, bySequence, height };
  }, [logs, measurementsVersion, size.width, selected]);

  const first = rowAt(layout.rows, Math.max(0, position - OVERSCAN));
  const end = rowAt(layout.rows, position + size.height + OVERSCAN) + 1;
  const rows = useMemo(() => layout.rows.slice(first, end), [layout.rows, first, end]);

  function rememberPosition(top: number) {
    scrollTop.current = top;
    setPosition(top);
    const row = layout.rows[rowAt(layout.rows, top)];
    anchor.current = row ? { sequence: row.log.sequence, offset: top - row.top } : undefined;
  }

  function jumpToLatest() {
    following.current = true;
    setIsFollowing(true);
    const element = viewport.current;
    if (!element) return;
    element.scrollTop = element.scrollHeight;
    rememberPosition(element.scrollTop);
  }

  function requestOlder(explicit = false) {
    if (!history.hasOlder || history.loadingOlder || !history.onLoadOlder) return;
    if (!explicit && history.olderError) return;
    if (
      !explicit &&
      requestedBefore.current?.scope === scope &&
      requestedBefore.current.sequence === history.oldestSequence
    ) {
      return;
    }
    requestedBefore.current = { scope, sequence: history.oldestSequence };
    history.onLoadOlder();
  }

  function onScroll(event: UIEvent<HTMLDivElement>) {
    const element = event.currentTarget;
    const top = element.scrollTop;
    if (Math.abs(top - scrollTop.current) < 0.5) return;
    const upward = top < scrollTop.current;
    const atBottom = element.scrollHeight - top - element.clientHeight <= FOLLOW_THRESHOLD;
    following.current = atBottom;
    setIsFollowing(atBottom);
    rememberPosition(top);
    if (upward && top <= OLDER_THRESHOLD) requestOlder();
  }

  useLayoutEffect(() => {
    const element = viewport.current;
    if (!element) return;
    const observer = new ResizeObserver(() => {
      const width = element.clientWidth;
      const height = element.clientHeight;
      if (measuredWidth.current !== width) {
        measuredWidth.current = width;
        measurements.current.clear();
      }
      setSize((current) =>
        current.width === width && current.height === height ? current : { width, height },
      );
    });
    observer.observe(element);
    return () => observer.disconnect();
  }, []);

  useLayoutEffect(() => {
    if (previousScope.current === scope) return;
    previousScope.current = scope;
    requestedBefore.current = undefined;
    anchor.current = undefined;
    following.current = true;
    setIsFollowing(true);
  }, [scope]);

  useLayoutEffect(() => {
    const element = viewport.current;
    if (!element) return;
    if (following.current) {
      element.scrollTop = element.scrollHeight;
    } else if (anchor.current) {
      const row = layout.bySequence.get(anchor.current.sequence);
      // Retention can evict the anchor; in that case show the oldest available row.
      element.scrollTop = row ? row.top + Math.min(row.height - 1, anchor.current.offset) : 0;
    }
    rememberPosition(element.scrollTop);
  }, [layout, scope, size.height]);

  useLayoutEffect(() => {
    if (measuredMode.current !== selected) {
      measuredMode.current = selected;
      measurements.current.clear();
    }
    const first = logs[0]?.sequence;
    const last = logs.at(-1)?.sequence;
    for (const sequence of measurements.current.keys()) {
      if (first === undefined || last === undefined || sequence < first || sequence > last) {
        measurements.current.delete(sequence);
      }
    }
  }, [logs, selected]);

  useLayoutEffect(() => {
    const element = viewport.current;
    if (!element || rows.length === 0) return;
    const observer = new ResizeObserver((entries) => {
      if (element.clientWidth !== measuredWidth.current) return;
      let changed = false;
      for (const entry of entries) {
        const row = entry.target as HTMLElement;
        const sequence = Number(row.dataset.sequence);
        const height = row.getBoundingClientRect().height;
        if (height > 0 && measurements.current.get(sequence) !== height) {
          measurements.current.set(sequence, height);
          changed = true;
        }
      }
      if (changed) setMeasurementsVersion((version) => version + 1);
    });
    for (const row of element.querySelectorAll<HTMLElement>(".log-line")) observer.observe(row);
    return () => observer.disconnect();
  }, [rows]);

  return {
    viewport,
    rows,
    height: layout.height,
    isFollowing,
    jumpToLatest,
    onScroll,
    onWheel: (deltaY: number) => {
      // The wheel cannot emit a scroll event when the viewport is already at the top.
      if (deltaY < 0 && scrollTop.current <= OLDER_THRESHOLD) requestOlder();
    },
    loadOlder: () => requestOlder(true),
  };
}
