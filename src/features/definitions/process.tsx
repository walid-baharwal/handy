import { useRef, useState } from "react";
import type { HandyCommand, ProcessInvocation } from "../../types";

export function commandSummary(command: HandyCommand) {
  const start = command.execution?.start;
  return start
    ? [start.executable, ...start.args.map((arg) => JSON.stringify(arg))].join(" ")
    : command.command;
}

export function StructuredCommandFields({
  command,
  onChange,
}: {
  command: HandyCommand & { execution: NonNullable<HandyCommand["execution"]> };
  onChange: (command: Partial<HandyCommand>) => void;
}) {
  const execution = command.execution;
  const [expanded, setExpanded] = useState(Boolean(execution.status || execution.cleanup));
  return (
    <>
      <ProcessFields
        label="Start"
        value={execution.start}
        onChange={(start) => onChange({ execution: { ...execution, start } })}
      />
      <label>
        Working directory
        <input
          aria-label="Working directory"
          value={command.cwd}
          onChange={(event) => onChange({ cwd: event.target.value })}
          placeholder="Relative directory (.)"
        />
      </label>
      <details
        className="command-advanced"
        open={expanded}
        onToggle={(event) => setExpanded(event.currentTarget.open)}
        onInvalidCapture={() => setExpanded(true)}
      >
        <summary>Status and cleanup</summary>
        <div className="fields">
          <ProcessFields
            label="Status"
            value={execution.status}
            optional
            onChange={(status) =>
              onChange({
                execution: { ...execution, status: status.executable ? status : undefined },
              })
            }
          />
          <ProcessFields
            label="Cleanup"
            value={execution.cleanup}
            optional
            onChange={(cleanup) =>
              onChange({
                execution: { ...execution, cleanup: cleanup.executable ? cleanup : undefined },
              })
            }
          />
        </div>
      </details>
    </>
  );
}

function ProcessFields({
  label,
  value,
  optional = false,
  onChange,
}: {
  label: string;
  value?: ProcessInvocation | null;
  optional?: boolean;
  onChange: (process: ProcessInvocation) => void;
}) {
  const [argumentsText, setArgumentsText] = useState(() => JSON.stringify(value?.args ?? []));
  const argumentsInput = useRef<HTMLInputElement>(null);

  return (
    <div className="split-fields">
      <label>
        {label} executable{optional ? " (optional)" : ""}
        <input
          className="mono-input"
          aria-label={`${label} executable`}
          required={!optional}
          placeholder={`${optional ? "Optional " : ""}${label.toLowerCase()} executable`}
          value={value?.executable ?? ""}
          onChange={(event) => {
            const executable = event.target.value;
            if (optional && !executable) {
              setArgumentsText("[]");
              argumentsInput.current?.setCustomValidity("");
            }
            onChange({ executable, args: executable ? (value?.args ?? []) : [] });
          }}
        />
      </label>
      <label>
        {label} arguments (JSON)
        <input
          ref={argumentsInput}
          className="mono-input"
          aria-label={`${label} arguments as a JSON array`}
          placeholder='["run", "dev"]'
          disabled={optional && !value?.executable}
          value={argumentsText}
          onChange={(event) => {
            const input = event.currentTarget;
            setArgumentsText(input.value);
            try {
              const args: unknown = JSON.parse(input.value);
              if (Array.isArray(args) && args.every((arg) => typeof arg === "string")) {
                input.setCustomValidity("");
                onChange({ executable: value?.executable ?? "", args });
                return;
              }
            } catch {
              // Keep the draft so the user can correct or finish entering JSON.
            }
            input.setCustomValidity("Enter the arguments as a JSON array of strings.");
          }}
        />
      </label>
    </div>
  );
}
