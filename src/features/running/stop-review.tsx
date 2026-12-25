import { Modal } from "../../components/ui";
import {
  DEFAULT_LAB_ID,
  describeTargets,
  resolveGroup,
  scopedRuntimeEntry,
  type CommonViewProps,
} from "../../lib/runtime";
import type { Activation, TargetRef } from "../../types";

// Mirror the direct-command check in Invocation::compose_down for immediate feedback.
// The runtime still verifies scope and ownership when executing the operation.
function projectShutdown(words: string[]) {
  const optionsWithValue = new Set([
    "-f",
    "--file",
    "-p",
    "--project-name",
    "--project-directory",
    "--context",
    "-c",
    "-h",
    "--host",
    "--config",
    "--profile",
    "--env-file",
    "--ansi",
    "--progress",
    "--parallel",
  ]);
  const tokens = words.map((word) => word.toLowerCase());
  return tokens.some((token, index) => {
    const executable = token
      .split(/[\\/]/)
      .at(-1)
      ?.replace(/\.exe$/, "");
    let cursor = index + 1;
    function subcommand() {
      while (tokens[cursor]?.startsWith("-")) {
        cursor += optionsWithValue.has(tokens[cursor]) ? 2 : 1;
      }
      return tokens[cursor++];
    }
    return (
      (executable === "docker-compose" ||
        (executable === "docker" && subcommand() === "compose")) &&
      subcommand() === "down"
    );
  });
}

export interface StopReview {
  target: TargetRef;
  activation?: Activation;
  revision: number;
  sessionId: string;
  labId: string;
  external: boolean;
}

export function StopDialog({
  review,
  config,
  runtime,
  activations,
  labName,
  changed,
  onClose,
  onConfirm,
}: Pick<CommonViewProps, "config" | "runtime" | "activations"> & {
  review: StopReview;
  labName: string;
  changed: boolean;
  onClose: () => void;
  onConfirm: () => void;
}) {
  const { target, activation, labId, external } = review;
  const action = activation
    ? activation.retryCleanup
      ? "Retry cleanup"
      : activation.actor.kind === "ui"
        ? "Release my run"
        : "Release agent run"
    : external
      ? "Stop external service"
      : "Stop managed service";
  const ids =
    activation?.serviceIds ??
    (target.kind === "group"
      ? resolveGroup(target.id, config)
      : target.kind === "project"
        ? (config.projects[target.id]?.commandIds ?? [])
        : [target.id]);
  const command = config.commands[target.id];
  const entry = scopedRuntimeEntry(runtime, labId, target.id);
  const cleanup = command?.execution?.cleanup;
  const stop = command?.execution
    ? cleanup && JSON.stringify(cleanup)
    : command?.stopCommand?.trim();
  const probe = command?.execution
    ? command.execution.status?.executable
    : command?.statusCommand?.trim();
  const compose = cleanup
    ? [cleanup.executable, ...cleanup.args]
    : (stop?.match(/"[^"]*"|'[^']*'|[^\s;&|]+/g) ?? []).map((word) =>
        word.replace(/^["']|["']$/g, ""),
      );
  const blocked =
    external &&
    (activations.some((owner) => owner.serviceIds.includes(target.id)) ||
      labId !== DEFAULT_LAB_ID ||
      !stop ||
      !probe ||
      entry?.managed ||
      entry?.generationId ||
      entry?.statusUnknown ||
      entry?.status !== "running" ||
      projectShutdown(compose));
  const inactive =
    activation &&
    !activations.some(
      (item) =>
        item.id === activation.id &&
        item.state === activation.state &&
        JSON.stringify(item.serviceIds) === JSON.stringify(activation.serviceIds),
    );
  return (
    <Modal
      title={action + "?"}
      subtitle={labName + " · " + (describeTargets([target], config) || target.id)}
      onClose={onClose}
    >
      <form
        className="decision-review"
        onSubmit={(event) => {
          event.preventDefault();
          if (!changed && !blocked && !inactive) onConfirm();
        }}
      >
        {activation && (
          <p>
            Release{" "}
            {activation.actor.kind === "ui"
              ? "desktop"
              : "agent " + activation.actor.sessionId.slice(0, 8)}{" "}
            activation {activation.id}. Other active owners keep their services.
          </p>
        )}
        {external && !blocked && (
          <>
            <p>
              This runs a configured command outside Handy ownership. It may interrupt other
              clients.
            </p>
            <code>{stop}</code>
          </>
        )}
        {blocked && (
          <p role="alert">
            This service cannot be safely stopped here. Review its external controls and stop only
            the intended service at its source.
          </p>
        )}
        {(changed || inactive) && (
          <p role="alert">
            The run or configuration changed. Close and review the current service again.
          </p>
        )}
        <section className="review-section" aria-labelledby="stop-reviewed-services">
          <h3 id="stop-reviewed-services">Affected services</h3>
          <ul>
            {ids.map((id) => {
              const current = scopedRuntimeEntry(runtime, labId, id);
              const remaining = activations.filter(
                (item) => item.id !== activation?.id && item.serviceIds.includes(id),
              );
              const owners = new Map<string, { label: string; count: number }>();
              for (const item of remaining) {
                const actor =
                  item.actor.kind === "ui"
                    ? "Desktop"
                    : "Agent " + item.actor.sessionId.slice(0, 8);
                const key = JSON.stringify([item.actor.kind, item.actor.sessionId, item.target]);
                const owner = owners.get(key);
                if (owner) owner.count += 1;
                else
                  owners.set(key, {
                    label: actor + " · " + describeTargets([item.target], config),
                    count: 1,
                  });
              }
              return (
                <li key={id}>
                  <strong>{config.commands[id]?.name ?? id}</strong> ·{" "}
                  {remaining.length
                    ? "Shared with " +
                      Array.from(owners.values(), ({ label, count }) =>
                        count > 1 ? label + " (" + count + " runs)" : label,
                      ).join(", ")
                    : current?.statusUnknown
                      ? "Status unknown"
                      : current?.managed || current?.cleanupPending
                        ? "Stop if still owned and unshared"
                        : external
                          ? "External"
                          : "No managed process to stop"}
                </li>
              );
            })}
          </ul>
        </section>
        <div className="modal-actions">
          <button type="button" onClick={onClose}>
            Cancel
          </button>
          <button
            type="submit"
            className="danger-text"
            disabled={Boolean(changed || blocked || inactive)}
          >
            {action}
          </button>
        </div>
      </form>
    </Modal>
  );
}
