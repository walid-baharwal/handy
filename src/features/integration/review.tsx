import type {
  Budget,
  IntegrationReceipt,
  IntegrationReview,
  InventoryComponent,
  Observation,
} from "./types";

const resourceLabels: Record<keyof Budget, string> = {
  cpuMillis: "CPU millicores",
  memoryBytes: "Memory bytes",
  swapBytes: "Swap bytes",
  pids: "Process IDs",
};

const blockerLabels: Record<string, string> = {
  missingRole: "Required role is missing",
  missingComponent: "Service is missing",
  versionUnknown: "Version has not been verified",
  versionMismatch: "Observed version differs from the required version",
  notRunning: "Service is not running",
  contractMismatch: "Declared contracts are incompatible",
  resourceUnavailable: "Lab resource is unavailable",
  endpointUnavailable: "Approved gateway endpoint is unavailable",
  rollbackUnverified: "Rollback receipt is unverified",
  capacityUnknown: "Host headroom is unknown",
  capacityInsufficient: "Host headroom is insufficient",
};

function artifact(version: InventoryComponent["expected"]) {
  return version.kind === "worktree" ? `Worktree ${version.revision}` : `Image ${version.id}`;
}

export function ScenarioReview({ review }: { review: IntegrationReview }) {
  const { scenario } = review;
  return (
    <>
      <div className="form-section-head">
        <div>
          <strong>Reviewed scenario</strong>
          <small>
            {scenario.purpose} · Lab {scenario.labId} · {scenario.target.id}
          </small>
        </div>
      </div>
      {review.blockers.length > 0 && (
        <div className="error-banner" role="status">
          <div>
            <strong>Verification blocked</strong>
            <ul>
              {review.blockers.map(({ reason, ...details }, index) => (
                <li key={`${reason}:${index}`}>
                  {blockerLabels[reason] ?? reason}
                  {Object.values(details).length ? ` · ${Object.values(details).join(" · ")}` : ""}
                </li>
              ))}
            </ul>
          </div>
        </div>
      )}
      <div>
        <strong>Version and health inventory</strong>
        {review.inventory.map((row) => (
          <div className="operation-row" key={row.instanceId}>
            <strong>
              {row.role} · {row.serviceId}
            </strong>
            <small>
              {row.status} · {row.health} health · instance {row.instanceId}
            </small>
            {row.generationId && <small>Generation {row.generationId}</small>}
            <small>Declared contract {row.declaredContract}</small>
            <code>Required {artifact(row.expected)}</code>
            <small>Observed {row.actual ? artifact(row.actual) : "unverified"}</small>
          </div>
        ))}
      </div>
      <div>
        <strong>Capacity · {review.capacity}</strong>
        <dl>
          {(Object.keys(resourceLabels) as (keyof Budget)[]).map((dimension) => (
            <div key={dimension}>
              <dt>{resourceLabels[dimension]}</dt>
              <dd>
                {review.totalDemand[dimension]?.toLocaleString() ?? "Unknown"} required ·{" "}
                {scenario.observedHeadroom[dimension]?.toLocaleString() ?? "unknown"} available
              </dd>
            </div>
          ))}
        </dl>
        {scenario.auxiliary.length > 0 && (
          <small>
            Included {scenario.auxiliary.map((item) => `${item.role} ${item.name}`).join(", ")}
          </small>
        )}
      </div>
      <div>
        <strong>Disposable data and resources</strong>
        {scenario.datasets.map(({ resourceId, storeServiceId, mode }) => (
          <div className="operation-row" key={resourceId}>
            <strong>
              {resourceId} · {mode.kind}
            </strong>
            <small>Store {storeServiceId}</small>
            {mode.kind === "fresh" ? (
              <small>Schema {mode.schemaRevision}</small>
            ) : (
              <>
                <small>
                  Schema {mode.previousSchemaRevision} → {mode.migratedSchemaRevision}
                </small>
                <small>
                  Previous data {mode.previousResourceId} · {artifact(mode.previousVersion)}
                </small>
                <small>Rollback receipt {mode.rollbackReceiptId}</small>
              </>
            )}
          </div>
        ))}
        {scenario.networks.length > 0 && <small>Networks {scenario.networks.join(", ")}</small>}
        {Object.entries(review.ports).map(([service, ports]) => (
          <div className="operation-row" key={service}>
            <strong>{service}</strong>
            {ports.map((port) => (
              <small key={`${port.address}:${port.port}/${port.transport}`}>
                {port.address}:{port.port}/{port.transport}
              </small>
            ))}
          </div>
        ))}
      </div>
      <div className="operation-row">
        <strong>Read-only gateway sample</strong>
        <small>
          Gateway {scenario.sample.gatewayServiceId} · approved endpoint{" "}
          {scenario.sample.endpointId}
        </small>
        <small>Test identity {scenario.sample.testIdentity}</small>
        <small>Expected response marker {scenario.sample.expectedEffect}</small>
        <small>Expected unauthenticated refusal HTTP {scenario.sample.expectedRefusal}</small>
      </div>
    </>
  );
}

export function ReceiptDetails({ receipt }: { receipt: IntegrationReceipt }) {
  return (
    <>
      <div className="form-section-head">
        <div>
          <strong>Integration verification · {receipt.state}</strong>
          <small>
            Actor {receipt.actor.kind} · {receipt.actor.sessionId}
          </small>
          <small>Started {new Date(receipt.startedAt).toLocaleString()}</small>
          {receipt.completedAt && (
            <small>Completed {new Date(receipt.completedAt).toLocaleString()}</small>
          )}
        </div>
      </div>
      <code className="connection-path">Receipt {receipt.requestId}</code>
      <div className="split-fields">
        <ObservationDetails title="Authenticated sample" observation={receipt.sample} />
        <ObservationDetails title="Unauthenticated refusal" observation={receipt.refusal} />
      </div>
      <ScenarioReview review={receipt.review} />
    </>
  );
}

function ObservationDetails({ title, observation }: { title: string; observation: Observation }) {
  return (
    <div className="operation-row">
      <strong>{title}</strong>
      <small>
        {observation.state} · {observation.elapsedMs} ms
      </small>
      {observation.status !== undefined && observation.status !== null && (
        <small>HTTP {observation.status}</small>
      )}
    </div>
  );
}
