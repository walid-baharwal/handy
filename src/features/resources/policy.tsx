import { useState } from "react";
import { Modal, CancelButton } from "../../components/ui";
import { bytesFromMiB, MIB, wholeNumber } from "../../lib/resources";
import { formatError } from "../../lib/runtime";
import type { PolicyChange, Reserve, ServicePolicy } from "./types";

type Scope = PolicyChange["scope"];
const presets = {
  light: ["250", "256"],
  balanced: ["500", "512"],
  performance: ["1000", "1024"],
};

export function ServiceBudgetEditor({
  service,
  staged,
  name,
  devices,
  onStage,
  onClose,
}: {
  service: ServicePolicy;
  staged?: PolicyChange;
  name: string;
  devices: { id: string; name?: string }[];
  onStage: (change: PolicyChange) => void;
  onClose: () => void;
}) {
  const request = staged?.request ?? service.request;
  const limits = staged?.request ? staged.limits : service.limits;
  const [scope, setScope] = useState<Scope>(staged?.scope ?? "lab");
  const [preset, setPreset] = useState("custom");
  const [cpu, setCpu] = useState(String(request.cpuMillis));
  const [memory, setMemory] = useState(String(request.memoryBytes / MIB));
  const [disk, setDisk] = useState(
    request.diskBytes == null ? "" : String(request.diskBytes / MIB),
  );
  const [device, setDevice] = useState(request.gpu?.deviceId ?? "");
  const [vram, setVram] = useState(request.gpu == null ? "" : String(request.gpu.vramBytes / MIB));
  const [maxCpu, setMaxCpu] = useState(limits?.cpuMillis == null ? "" : String(limits.cpuMillis));
  const [maxMemory, setMaxMemory] = useState(
    limits?.memoryBytes == null ? "" : String(limits.memoryBytes / MIB),
  );
  const draft = JSON.stringify([scope, preset, cpu, memory, disk, device, vram, maxCpu, maxMemory]);
  const [initial] = useState(draft);
  const [error, setError] = useState("");

  function stage(event: React.FormEvent) {
    event.preventDefault();
    try {
      const cpuMillis = wholeNumber(cpu, 1, 1);
      const memoryBytes = bytesFromMiB(memory, 1);
      const cpuLimit = maxCpu ? wholeNumber(maxCpu, 1, cpuMillis) : undefined;
      const memoryLimit = maxMemory ? bytesFromMiB(maxMemory, memoryBytes) : undefined;
      onStage({
        serviceId: service.serviceId,
        scope,
        request: {
          cpuMillis,
          memoryBytes,
          diskBytes: disk ? bytesFromMiB(disk) : undefined,
          gpu: device ? { deviceId: device, vramBytes: bytesFromMiB(vram, 1) } : undefined,
        },
        limits:
          cpuLimit == null && memoryLimit == null
            ? undefined
            : {
                cpuMillis: cpuLimit,
                memoryBytes: memoryLimit,
              },
      });
    } catch (cause) {
      setError(formatError(cause));
    }
  }
  return (
    <Modal dirty={initial !== draft} title="Service resources" subtitle={name} onClose={onClose}>
      <form className="resource-policy" onSubmit={stage}>
        {error && (
          <div role="alert" className="error-banner">
            <span>{error}</span>
          </div>
        )}
        <div className="split-fields">
          <label>
            Apply to
            <select
              value={scope}
              onChange={(event) => setScope(event.target.value === "service" ? "service" : "lab")}
            >
              <option value="lab">This lab override</option>
              <option value="service">Service default across labs</option>
            </select>
          </label>
          <label>
            Preset
            <select
              value={preset}
              onChange={(event) => {
                const next = event.target.value;
                setPreset(next);
                if (next === "light" || next === "balanced" || next === "performance") {
                  const [cpu, memory] = presets[next];
                  setCpu(cpu);
                  setMemory(memory);
                  setDevice("");
                  setVram("");
                  setDisk("");
                }
              }}
            >
              <option value="custom">Custom</option>
              <option value="light">Light</option>
              <option value="balanced">Balanced</option>
              <option value="performance">Performance</option>
            </select>
          </label>
        </div>
        <div className="split-fields">
          <label>
            CPU request in millicores
            <input
              required
              inputMode="numeric"
              value={cpu}
              onChange={(event) => {
                setCpu(event.target.value);
                setPreset("custom");
              }}
            />
          </label>
          <label>
            Memory request in MiB
            <input
              required
              inputMode="numeric"
              value={memory}
              onChange={(event) => {
                setMemory(event.target.value);
                setPreset("custom");
              }}
            />
          </label>
        </div>
        <div className="split-fields">
          <label>
            Additional disk request in MiB
            <input
              inputMode="numeric"
              placeholder="Unknown"
              value={disk}
              onChange={(event) => {
                setDisk(event.target.value);
                setPreset("custom");
              }}
            />
          </label>
          <label>
            GPU estimate
            <select
              value={device}
              onChange={(event) => {
                setDevice(event.target.value);
                setPreset("custom");
              }}
            >
              <option value="">None</option>
              {device && !devices.some((item) => item.id === device) && (
                <option value={device}>{device} (unmeasured)</option>
              )}
              {devices.map((item) => (
                <option value={item.id} key={item.id}>
                  {item.name ?? item.id}
                </option>
              ))}
            </select>
          </label>
        </div>
        {device && (
          <label>
            VRAM request in MiB
            <input
              required
              inputMode="numeric"
              value={vram}
              onChange={(event) => setVram(event.target.value)}
            />
          </label>
        )}
        <small>
          Requests estimate demand. Limits apply to supported managed Docker launches after restart.
        </small>
        <div className="split-fields">
          <label>
            Optional CPU limit in millicores
            <input
              inputMode="numeric"
              value={maxCpu}
              onChange={(event) => setMaxCpu(event.target.value)}
            />
          </label>
          <label>
            Optional memory limit in MiB
            <input
              inputMode="numeric"
              value={maxMemory}
              onChange={(event) => setMaxMemory(event.target.value)}
            />
          </label>
        </div>
        <div className="modal-actions">
          <CancelButton />
          <button type="button" onClick={() => onStage({ serviceId: service.serviceId, scope })}>
            Reset selected scope
          </button>
          <button type="submit" className="primary">
            Stage settings
          </button>
        </div>
      </form>
    </Modal>
  );
}

export function ReserveEditor({
  reserve,
  onStage,
  onClose,
}: {
  reserve: Reserve;
  onStage: (next: Reserve) => void;
  onClose: () => void;
}) {
  const [cpu, setCpu] = useState(String(reserve.cpuPercent));
  const [memory, setMemory] = useState(String(reserve.memoryPercent));
  const [disk, setDisk] = useState(String(reserve.diskBytes / MIB));
  const draft = JSON.stringify([cpu, memory, disk]);
  const [initial] = useState(draft);
  const [error, setError] = useState("");
  return (
    <Modal
      dirty={initial !== draft}
      title="System reserve"
      subtitle="Headroom to leave for other work."
      onClose={onClose}
    >
      <form
        className="resource-policy"
        onSubmit={(event) => {
          event.preventDefault();
          try {
            const cpuPercent = wholeNumber(cpu),
              memoryPercent = wholeNumber(memory);
            if (cpuPercent > 100 || memoryPercent > 100)
              throw new Error("CPU and memory reserves must be between 0 and 100 percent.");
            onStage({ cpuPercent, memoryPercent, diskBytes: bytesFromMiB(disk) });
          } catch (cause) {
            setError(formatError(cause));
          }
        }}
      >
        {error && (
          <div className="error-banner" role="alert">
            <span>{error}</span>
          </div>
        )}
        <div className="split-fields">
          <label>
            CPU reserve percent
            <input
              required
              inputMode="numeric"
              value={cpu}
              onChange={(event) => setCpu(event.target.value)}
            />
          </label>
          <label>
            Memory reserve percent
            <input
              required
              inputMode="numeric"
              value={memory}
              onChange={(event) => setMemory(event.target.value)}
            />
          </label>
        </div>
        <label>
          Disk reserve in MiB
          <input
            required
            inputMode="numeric"
            value={disk}
            onChange={(event) => setDisk(event.target.value)}
          />
        </label>
        <div className="modal-actions">
          <CancelButton />
          <button type="submit" className="primary">
            Stage reserve
          </button>
        </div>
      </form>
    </Modal>
  );
}
