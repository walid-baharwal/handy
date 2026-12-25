import { type ReactNode, useEffect, useRef, useState } from "react";

export function Drawer({
  label,
  children,
  name,
}: {
  label: ReactNode;
  children: ReactNode;
  name?: string;
}) {
  const details = useRef<HTMLDetailsElement>(null);
  const [open, setOpen] = useState(false);
  useEffect(() => {
    const element = details.current;
    if (!open || !element) return;
    const closeOutside = (e: Event) => {
      if (
        e.target instanceof Element &&
        !e.target.closest(".shell-disclosure[open], .shell-utilities, .modal-backdrop")
      )
        element.open = false;
    };
    const closeOnEscape = (e: KeyboardEvent) => {
      if (e.key === "Escape" && !document.querySelector("[data-handy-modal]")) {
        element.open = false;
        element.querySelector("summary")?.focus();
      }
    };
    document.addEventListener("keydown", closeOnEscape, true);
    document.addEventListener("pointerdown", closeOutside);
    document.addEventListener("focusin", closeOutside);
    return () => {
      document.removeEventListener("keydown", closeOnEscape, true);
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
      <summary aria-label={name}>{label}</summary>
      {open && <div className="shell-drawer">{children}</div>}
    </details>
  );
}
