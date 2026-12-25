import {
  createContext,
  useContext,
  type ReactNode,
  useId,
  useLayoutEffect,
  useRef,
  useState,
} from "react";

export function NavButton({
  active,
  onClick,
  icon,
  label,
  badge,
}: {
  active: boolean;
  onClick: () => void;
  icon: string;
  label: string;
  badge?: number;
}) {
  return (
    <button
      aria-current={active ? "page" : undefined}
      className={active ? "nav-active" : ""}
      onClick={onClick}
    >
      <span>{icon}</span>
      {label}
      {badge && <b>{badge}</b>}
    </button>
  );
}

export function PageHeader({
  eyebrow,
  title,
  description,
  action,
}: {
  eyebrow?: string;
  title: string;
  description?: string;
  action?: ReactNode;
}) {
  return (
    <header className="page-header">
      <div>
        {eyebrow && <small>{eyebrow}</small>}
        <h1>{title}</h1>
        {description && <p>{description}</p>}
      </div>
      {action}
    </header>
  );
}

export function Modal({
  title,
  subtitle,
  onClose,
  wide,
  returnFocus,
  dirty,
  busy,
  children,
}: {
  title: string;
  subtitle: string;
  onClose: () => void;
  wide?: boolean;
  returnFocus?: Element | null;
  dirty?: boolean;
  busy?: boolean;
  children: ReactNode;
}) {
  const [discard, setDiscard] = useState(false);
  function requestClose() {
    if (busy) return;
    if (dirty) setDiscard(true);
    else onClose();
  }
  const headingId = useId();
  const dialog = useRef<HTMLDivElement>(null);
  const [previouslyFocused] = useState(() => returnFocus ?? document.activeElement);
  useLayoutEffect(() => {
    if (!dialog.current?.contains(previouslyFocused)) dialog.current?.focus();
    return () => {
      if (
        previouslyFocused instanceof HTMLElement &&
        previouslyFocused.isConnected &&
        !previouslyFocused.closest("[inert]")
      ) {
        queueMicrotask(() => {
          if (previouslyFocused.isConnected && document.activeElement === document.body)
            previouslyFocused.focus();
        });
      }
    };
  }, [previouslyFocused]);
  useLayoutEffect(() => {
    // Replacing an editor step can remove its focused control. Keep keyboard
    // navigation in the active dialog when the browser falls back to the body.
    const openDialogs = document.querySelectorAll("[data-handy-modal]");
    if (
      document.activeElement === document.body &&
      openDialogs[openDialogs.length - 1] === dialog.current
    ) {
      dialog.current?.focus();
    }
  });

  return (
    <>
      <div
        inert={discard}
        className="modal-backdrop"
        onMouseDown={(event) => event.target === event.currentTarget && requestClose()}
      >
        <div
          ref={dialog}
          className={`modal ${wide ? "modal-wide" : ""}`}
          role="dialog"
          data-handy-modal
          aria-modal="true"
          aria-labelledby={headingId}
          tabIndex={-1}
          onKeyDown={(event) => {
            // A customizable native picker sends keys through the dialog.
            // Let it handle Escape and Tab while its options are open.
            if (
              CSS.supports("selector(select:open)") &&
              event.currentTarget.querySelector("select:open")
            )
              return;
            if (event.key === "Escape") {
              event.preventDefault();
              requestClose();
            }
            if (event.key !== "Tab") return;
            const controls = Array.from(
              event.currentTarget.querySelectorAll<HTMLElement>(
                "button, input, select, textarea, a[href], summary, [tabindex]",
              ),
            ).filter(
              (element) =>
                element.tabIndex >= 0 &&
                !element.matches(":disabled") &&
                element.getClientRects().length,
            );
            const first = controls[0];
            const last = controls.at(-1);
            const focused = document.activeElement;
            if (
              event.shiftKey ? focused === first || focused === dialog.current : focused === last
            ) {
              event.preventDefault();
              (event.shiftKey ? last : first)?.focus();
            }
          }}
        >
          <header>
            <div>
              <h2 id={headingId}>{title}</h2>
              <p>{subtitle}</p>
            </div>
            <button aria-label="Close dialog" disabled={busy} onClick={requestClose}>
              ×
            </button>
          </header>
          <DismissContext.Provider value={requestClose}>{children}</DismissContext.Provider>
        </div>
      </div>
      {discard && (
        <Modal
          title="Discard changes?"
          subtitle={`Your unsaved changes in ${title} will be lost.`}
          onClose={() => setDiscard(false)}
        >
          <form onSubmit={(event) => event.preventDefault()}>
            <div className="modal-actions">
              <button type="button" onClick={() => setDiscard(false)}>
                Keep editing
              </button>
              <button type="button" className="danger-text" onClick={onClose}>
                Discard changes
              </button>
            </div>
          </form>
        </Modal>
      )}
    </>
  );
}

const DismissContext = createContext<() => void>(() => {});
export function CancelButton({
  label = "Cancel",
  disabled = false,
}: {
  label?: string;
  disabled?: boolean;
}) {
  const dismiss = useContext(DismissContext);
  return (
    <button type="button" disabled={disabled} onClick={dismiss}>
      {label}
    </button>
  );
}

export function Empty({
  title,
  text,
  action,
  actionLabel = "Get started",
}: {
  title: string;
  text: string;
  action: () => void;
  actionLabel?: string;
}) {
  return (
    <div className="empty-state">
      <span>
        <Glyph name="plus" />
      </span>
      <h2>{title}</h2>
      <p>{text}</p>
      <button className="primary" onClick={action}>
        {actionLabel} <Glyph name="launch" />
      </button>
    </div>
  );
}

export function Status({ label }: { label: string }) {
  return (
    <span className={`status-pill ${label.toLowerCase().replace(" ", "-")}`}>
      <i />
      {label}
    </span>
  );
}

export function Glyph({ name }: { name: "folder" | "launch" | "plus" | "recipe" | "stop" }) {
  const paths = {
    folder: <path d="M3 6.5h6l1.7 2H21v10.8H3z" />,
    launch: (
      <>
        <path d="M5 19 19 5" />
        <path d="M9 5h10v10" />
      </>
    ),
    plus: (
      <>
        <path d="M12 4v16" />
        <path d="M4 12h16" />
      </>
    ),
    recipe: (
      <>
        <path d="M5 6h14" />
        <path d="M5 12h14" />
        <path d="M5 18h14" />
        <circle cx="8" cy="6" r="1" fill="currentColor" />
        <circle cx="16" cy="12" r="1" fill="currentColor" />
        <circle cx="11" cy="18" r="1" fill="currentColor" />
      </>
    ),
    stop: <rect x="6" y="6" width="12" height="12" fill="currentColor" stroke="none" />,
  };

  return (
    <svg
      className="glyph"
      viewBox="0 0 24 24"
      aria-hidden="true"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.8"
      strokeLinecap="square"
      strokeLinejoin="miter"
    >
      {paths[name]}
    </svg>
  );
}
