import { type ReactNode, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { CancelButton, Modal } from "../../components/ui";
import { formatError } from "../../lib/runtime";
import { useDefinitionReview } from "../definitions/review";
import type {
  ContainerSettings,
  ContainerSettingsPreview,
  ContainerSettingsSummary,
  ContainerSettingsView,
  LocalImageApproval,
} from "./localSettingsTypes";

export function ContainerInputScope({ settings }: { settings: ContainerSettingsSummary }) {
  const {
    loopbackPort,
    gatewayContainerPort,
    configFiles,
    secretInputs,
    environment,
    data,
    localEndpoint,
  } = settings;
  return (
    <div className="operation-row">
      <strong>Approved lab inputs</strong>
      {loopbackPort != null && (
        <small>
          Host TCP 127.0.0.1:{loopbackPort} · container TCP {gatewayContainerPort}
        </small>
      )}
      {data && <small>Lab-owned persistent data</small>}
      <small>
        {configFiles} read-only config files · {environment} environment values · {secretInputs}{" "}
        secret references
      </small>
      {localEndpoint && <small>Same-lab Secrets Manager test endpoint</small>}
    </div>
  );
}

interface Props {
  labId: string;
  labName: string;
  serviceId: string;
  serviceName: string;
  sessionId: string;
  configRevision: number;
  approval?: LocalImageApproval;
  onClose: () => void;
  onApplied: () => void;
}

export function LocalContainerSettings(props: Props) {
  const { labId, labName, serviceId, serviceName, onClose } = props;
  const [view, setView] = useState<ContainerSettingsView>();
  const [error, setError] = useState("");
  useEffect(() => {
    let disposed = false;
    void invoke<ContainerSettingsView>("get_container_settings", { labId, serviceId }).then(
      (result) => {
        if (!disposed) setView(result);
      },
      (cause: unknown) => {
        if (disposed) return;
        const noSource =
          cause &&
          typeof cause === "object" &&
          "code" in cause &&
          cause.code === "TARGET_NOT_FOUND";
        setError(noSource ? "Save a container source for this service first." : formatError(cause));
      },
    );
    return () => {
      disposed = true;
    };
  }, [labId, serviceId]);

  if (view) return <SettingsEditor {...props} view={view} />;

  return (
    <Modal title="Lab service settings" subtitle={`${serviceName} · ${labName}`} onClose={onClose}>
      <form className="service-editor" onSubmit={(event) => event.preventDefault()}>
        {error ? <p role="alert">{error}</p> : <p role="status">Loading lab service settings…</p>}
        <div className="modal-actions">
          <button type="button" onClick={onClose}>
            Back to versions
          </button>
        </div>
      </form>
    </Modal>
  );
}

function SettingsEditor({
  labId,
  labName,
  serviceId,
  serviceName,
  sessionId,
  configRevision,
  approval,
  onClose,
  onApplied,
  view,
}: Props & { view: ContainerSettingsView }) {
  const [draft, setDraft] = useState<ContainerSettings>(view.settings ?? {});
  const draftKey = JSON.stringify(draft);
  const flow = useDefinitionReview<ContainerSettings | null, ContainerSettingsPreview>(
    { initialRevision: view.configRevision, configRevision, sessionId, onApplied },
    (settings, expectedConfigRevision) =>
      invoke<ContainerSettingsPreview>("preview_container_settings", {
        request: {
          labId,
          serviceId,
          expectedConfigRevision,
          settings,
          approvedCandidateId:
            approval && "candidateId" in approval ? approval.candidateId : undefined,
          approveRestore: approval && "restore" in approval ? true : undefined,
        },
      }),
    draftKey,
  );
  const busy = flow.applying || flow.previewing;
  const { gateway, data, localEndpoint } = draft;
  const volumeChoices = view.dataChoices ?? [];
  const currentVolumeId = volumeChoices.find((choice) => choice.current)?.id;
  const hasSettings = Boolean(
    gateway ||
      data ||
      localEndpoint ||
      draft.files?.length ||
      draft.environment?.length ||
      draft.secrets?.length,
  );
  const preview = flow.review?.preview;
  const previewHeading = useRef<HTMLElement>(null);
  useEffect(() => {
    if (preview) previewHeading.current?.focus();
  }, [preview]);

  return (
    <Modal
      busy={busy}
      dirty={draftKey !== JSON.stringify(view.settings ?? {})}
      title={approval ? "Review image access" : "Lab service settings"}
      subtitle={`${serviceName} · ${labName}`}
      onClose={() => {
        if (!busy) onClose();
      }}
      wide
    >
      <form
        className="service-editor"
        onSubmit={(event) => {
          event.preventDefault();
          if (busy) return;
          if (preview) {
            if (preview.changes.length && (!flow.stale || flow.review?.attempted))
              void flow.apply();
          } else if (!flow.stale) {
            void flow.preview(hasSettings ? draft : null);
          }
        }}
      >
        {flow.error && (
          <div className="error-banner" role="alert">
            {flow.error}
          </div>
        )}
        {flow.stale && (
          <p role="status">
            Lab configuration changed. Reopen settings to review the current binding.
          </p>
        )}
        {preview ? (
          <>
            <div className="form-section-head">
              <div>
                <strong ref={previewHeading} tabIndex={-1}>
                  Review local settings
                </strong>
                <small>
                  {preview.restartRequired ? "Restart required" : "Applies on the next launch"}
                </small>
              </div>
            </div>
            {preview.changes.length === 0 && <p>These settings are already approved.</p>}
            {preview.changes.map((change, index) => (
              <p key={`${index}-${change}`}>{change}</p>
            ))}
            {preview.affectedActivationIds.length > 0 && (
              <p>Affected activations · {preview.affectedActivationIds.join(", ")}</p>
            )}
            {preview.approvedImage && (
              <div className="operation-row">
                <strong>Approve this immutable image to receive the displayed local inputs</strong>
                <code className="connection-path">{preview.approvedImage.identity}</code>
                <small>{preview.approvedImage.platform}</small>
                <small>Code in this image can access every input it receives.</small>
              </div>
            )}
            {data && (
              <p>
                Changing images leaves stored data intact. Use a fresh data set when compatibility
                is unknown. Restoring an image cannot undo a data migration.
              </p>
            )}
          </>
        ) : (
          <>
            {approval && (
              <p>
                Review the settings this image will receive. Approval applies to the exact image
                shown in the next step.
              </p>
            )}
            <div className="operation-row">
              <strong>Host access</strong>
              <SettingSwitch
                label="Publish a TCP port on IPv4 loopback"
                enabled={gateway != null}
                onToggle={() =>
                  setDraft({
                    ...draft,
                    gateway: gateway ? null : { containerPort: 0, hostPort: 0 },
                  })
                }
              />
              {gateway && (
                <>
                  <div className="split-fields">
                    <label>
                      Container port
                      <input
                        type="number"
                        required
                        min={1}
                        max={65535}
                        value={gateway.containerPort || ""}
                        onChange={(event) =>
                          setDraft({
                            ...draft,
                            gateway: { ...gateway, containerPort: Number(event.target.value) },
                          })
                        }
                      />
                    </label>
                    <label>
                      Host port
                      <input
                        type="number"
                        required
                        min={0}
                        max={65535}
                        value={gateway.hostPort}
                        onChange={(event) =>
                          setDraft({
                            ...draft,
                            gateway: { ...gateway, hostPort: Number(event.target.value) },
                          })
                        }
                      />
                    </label>
                  </div>
                  <small>
                    Requires an approved internal bridge. Use 0 to keep the assigned port or
                    allocate one on the first approval. The address stays on 127.0.0.1.
                  </small>
                </>
              )}
            </div>
            <div className="operation-row">
              <strong>Persistent data</strong>
              <SettingSwitch
                label="Attach a lab-owned volume"
                enabled={data != null}
                onToggle={() =>
                  setDraft({
                    ...draft,
                    data: data
                      ? null
                      : (view.settings?.data ?? { target: "", format: "", fresh: true }),
                  })
                }
              />
              {data && (
                <>
                  <label>
                    Container mount path
                    <input
                      required
                      placeholder="/var/lib/app"
                      value={data.target}
                      onChange={(event) =>
                        setDraft({ ...draft, data: { ...data, target: event.target.value } })
                      }
                    />
                  </label>
                  {volumeChoices.length > 0 && (
                    <label>
                      Data volume
                      <select
                        value={data.fresh ? "fresh" : (data.volumeId ?? currentVolumeId ?? "fresh")}
                        onChange={(event) => {
                          const choice = volumeChoices.find(
                            (volume) => volume.id === event.target.value,
                          );
                          setDraft({
                            ...draft,
                            data: {
                              ...data,
                              fresh: !choice,
                              volumeId: choice?.id,
                              format: choice?.format ?? data.format,
                            },
                          });
                        }}
                      >
                        {volumeChoices.map((volume) => (
                          <option key={volume.id} value={volume.id}>
                            {volume.current ? "Current volume" : "Retained volume"} ·{" "}
                            {volume.format} · {volume.id.slice(0, 8)}
                          </option>
                        ))}
                        <option value="fresh">
                          Allocate a fresh volume and retain previous data
                        </option>
                      </select>
                    </label>
                  )}
                  <label>
                    Data compatibility format
                    <input
                      required
                      readOnly={!data.fresh && Boolean(data.volumeId ?? currentVolumeId)}
                      placeholder="app-v1"
                      value={data.format}
                      onChange={(event) =>
                        setDraft({ ...draft, data: { ...data, format: event.target.value } })
                      }
                    />
                  </label>
                  <small>
                    Keep the same format only when the new application version can read the existing
                    data.
                  </small>
                </>
              )}
            </div>
            <InputSettings draft={draft} onChange={setDraft} />
            <div className="operation-row">
              <strong>Local Secrets Manager test endpoint</strong>
              <SettingSwitch
                label="Use a same-lab emulator"
                enabled={localEndpoint != null}
                onToggle={() =>
                  setDraft({
                    ...draft,
                    localEndpoint: localEndpoint ? null : { url: "", region: "" },
                  })
                }
              />
              {localEndpoint && (
                <>
                  <label>
                    Approved peer URL
                    <input
                      type="url"
                      required
                      placeholder="http://secrets:4566"
                      value={localEndpoint.url}
                      onChange={(event) =>
                        setDraft({
                          ...draft,
                          localEndpoint: { ...localEndpoint, url: event.target.value },
                        })
                      }
                    />
                  </label>
                  <label>
                    Region
                    <input
                      required
                      placeholder="us-east-1"
                      value={localEndpoint.region}
                      onChange={(event) =>
                        setDraft({
                          ...draft,
                          localEndpoint: { ...localEndpoint, region: event.target.value },
                        })
                      }
                    />
                  </label>
                  <small>
                    Use an approved peer alias and explicit port. Add AWS_ACCESS_KEY_ID and
                    AWS_SECRET_ACCESS_KEY under Private secret references using synthetic
                    HANDY_TEST_ references with environment consent. The application must use this
                    endpoint for its test calls.
                  </small>
                </>
              )}
            </div>
            {view.approvedImages.length > 0 && (
              <div className="operation-row">
                <strong>Images approved for the saved settings</strong>
                {view.approvedImages.map((image) => (
                  <code className="connection-path" key={`${image.platform}-${image.identity}`}>
                    {image.identity}
                  </code>
                ))}
              </div>
            )}
          </>
        )}
        <div className="modal-actions">
          {preview ? (
            <button type="button" disabled={busy} onClick={flow.back}>
              Back to settings
            </button>
          ) : (
            <CancelButton disabled={busy} />
          )}
          <button
            type="submit"
            className="primary"
            disabled={
              busy || preview?.changes.length === 0 || (flow.stale && !flow.review?.attempted)
            }
          >
            {flow.applying
              ? "Applying…"
              : flow.previewing
                ? "Reviewing…"
                : preview
                  ? flow.review?.attempted
                    ? "Retry request"
                    : approval
                      ? "Approve image access"
                      : "Apply settings"
                  : "Preview settings"}
          </button>
        </div>
      </form>
    </Modal>
  );
}

function SettingSwitch({
  label,
  enabled,
  onToggle,
}: {
  label: string;
  enabled: boolean;
  onToggle: () => void;
}) {
  return (
    <div className="manage-actions">
      <button
        type="button"
        role="switch"
        aria-label={label}
        aria-checked={enabled}
        onClick={onToggle}
      >
        {label} · {enabled ? "On" : "Off"}
      </button>
    </div>
  );
}

function InputSettings({
  draft,
  onChange,
}: {
  draft: ContainerSettings;
  onChange: (draft: ContainerSettings) => void;
}) {
  return (
    <>
      <InputRows
        label="Read-only config files"
        addLabel="Add config file"
        rows={draft.files ?? []}
        create={() => ({ source: "", target: "" })}
        onChange={(files) => onChange({ ...draft, files })}
        render={(file, update) => (
          <>
            <label>
              Approved regular file path on this computer
              <input
                required
                value={file.source}
                onChange={(event) => update({ ...file, source: event.target.value })}
              />
            </label>
            <label>
              Container file path
              <input
                required
                value={file.target}
                onChange={(event) => update({ ...file, target: event.target.value })}
              />
            </label>
          </>
        )}
      />
      <InputRows
        label="Non-sensitive environment values"
        addLabel="Add environment value"
        rows={draft.environment ?? []}
        create={() => ({ name: "", value: "" })}
        onChange={(environment) => onChange({ ...draft, environment })}
        render={(entry, update) => (
          <>
            <label>
              Variable name
              <input
                required
                value={entry.name}
                onChange={(event) => update({ ...entry, name: event.target.value })}
              />
            </label>
            <label>
              Non-sensitive value
              <input
                value={entry.value}
                onChange={(event) => update({ ...entry, value: event.target.value })}
              />
            </label>
          </>
        )}
      />
      <InputRows
        label="Private secret references"
        addLabel="Add secret reference"
        rows={draft.secrets ?? []}
        create={() => ({ name: "", reference: "", target: "" })}
        onChange={(secrets) => onChange({ ...draft, secrets })}
        render={(secret, update) => (
          <>
            <label>
              Secret input name
              <input
                required
                value={secret.name}
                onChange={(event) => update({ ...secret, name: event.target.value })}
              />
            </label>
            <label>
              Local environment reference name
              <input
                required
                value={secret.reference}
                onChange={(event) => update({ ...secret, reference: event.target.value })}
              />
            </label>
            <label>
              Deliver secret through
              <select
                value={secret.allowEnvironment ? "environment" : "file"}
                onChange={(event) =>
                  update(
                    event.target.value === "environment"
                      ? { ...secret, allowEnvironment: true, target: undefined }
                      : { ...secret, allowEnvironment: false, target: "" },
                  )
                }
              >
                <option value="file">Private read-only file</option>
                <option value="environment">Environment variable · allow engine inspection</option>
              </select>
            </label>
            {secret.allowEnvironment ? (
              <small>
                Docker administrators can inspect environment values. Choose this only when the
                service requires it.
              </small>
            ) : (
              <label>
                Container secret file path
                <input
                  required
                  placeholder="/run/secrets/app"
                  value={secret.target ?? ""}
                  onChange={(event) => update({ ...secret, target: event.target.value })}
                />
              </label>
            )}
          </>
        )}
      />
    </>
  );
}

function InputRows<T>({
  label,
  addLabel,
  rows,
  create,
  onChange,
  render,
}: {
  label: string;
  addLabel: string;
  rows: T[];
  create: () => T;
  onChange: (items: T[]) => void;
  render: (item: T, update: (replacement: T) => void) => ReactNode;
}) {
  return (
    <div className="operation-row">
      <strong>{label}</strong>
      {rows.map((item, index) => (
        <div className="operation-row input-mapping" key={index}>
          {render(item, (replacement) =>
            onChange(rows.map((row, position) => (position === index ? replacement : row))),
          )}
          <button
            type="button"
            onClick={() => onChange(rows.filter((_, position) => position !== index))}
          >
            Remove {addLabel.slice(4).toLowerCase()}
          </button>
        </div>
      ))}
      <button type="button" onClick={() => onChange([...rows, create()])}>
        {addLabel}
      </button>
    </div>
  );
}
