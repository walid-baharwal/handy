import { useEffect, useRef, useState } from "react";
import { api } from "../api";
import { createLogWindow, emptyLogWindow, type LogWindowView } from "./log-window";

export function useConsoleLogs(
  enabled: boolean,
  labId: string,
  sessionId: string,
  commandId?: string,
  contains?: string,
) {
  const key = JSON.stringify([enabled, labId, sessionId, commandId, contains]);
  const [current, setCurrent] = useState<{
    source: ReturnType<typeof createLogWindow>;
    view: LogWindowView;
  }>();
  const active = useRef<{ key: string; source: ReturnType<typeof createLogWindow> } | undefined>(
    undefined,
  );

  useEffect(() => {
    if (!enabled || !sessionId) return;

    const source = createLogWindow({
      labId,
      sessionId,
      commandId,
      contains,
      history: (before) => api.logHistory(labId, { before, commandId, contains }),
      tail: (cursor) => api.logs(labId, cursor, commandId),
      clear: () => api.clearLogs(labId),
      publish: (view) => setCurrent({ source, view }),
    });
    active.current = { key, source };

    let disposed = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    let unlisten: (() => void) | undefined;

    async function refresh() {
      if (!disposed && (await source.refresh())) schedule();
    }

    function schedule() {
      if (disposed || timer) return;
      timer = setTimeout(() => {
        timer = undefined;
        void refresh();
      }, 100);
    }

    void refresh();
    void api.onChange(schedule).then(
      (stop) => {
        if (disposed) stop();
        else unlisten = stop;
      },
      // Periodic refresh also repairs missed or unavailable event subscriptions.
      () => {},
    );
    const poll = setInterval(schedule, 2_000);
    window.addEventListener("focus", schedule);

    return () => {
      disposed = true;
      source.dispose();
      active.current = undefined;
      clearTimeout(timer);
      clearInterval(poll);
      window.removeEventListener("focus", schedule);
      unlisten?.();
    };
  }, [enabled, key, labId, sessionId, commandId, contains]);

  return {
    ...(active.current?.key === key && current?.source === active.current.source
      ? current.view
      : emptyLogWindow),
    loadOlder: () => {
      if (active.current?.key === key) void active.current.source.loadOlder();
    },
    clear: () => {
      if (active.current?.key === key) void active.current.source.clear();
    },
  };
}
