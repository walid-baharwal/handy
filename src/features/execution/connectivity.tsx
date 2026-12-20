import { invoke } from "@tauri-apps/api/core";
import { formatError } from "../../lib/runtime";
import type { ConnectivityView } from "./types";

const recovery: Record<string, string> = {
  LAB_ALIAS_CONFLICT: "Choose a different DNS alias in this lab.",
  LAB_PEER_NOT_APPROVED: "Approve the peer in the same lab and Docker context, then use its alias.",
  LAB_NETWORK_CHANGED: "Review the current network settings and request a fresh preview.",
  LAB_NETWORK_CLEANUP_PENDING: "Open Manage labs and review retained network resources.",
};

export function formatConnectivityError(cause: unknown) {
  const message = formatError(cause);
  const code = cause && typeof cause === "object" && "code" in cause ? String(cause.code) : "";
  return Object.hasOwn(recovery, code) ? `${message}. ${recovery[code]}` : message;
}

export function getContainerConnectivity(labId: string, serviceId: string) {
  return invoke<ConnectivityView>("get_container_connectivity", { labId, serviceId });
}

export function ConnectivityDetails({
  connectivity,
  labName,
}: {
  connectivity: ConnectivityView;
  labName: string;
}) {
  return (
    <div className="operation-row">
      <strong>
        Network · {connectivity.mode === "internalBridge" ? "Internal bridge" : "Detached"}
      </strong>
      <small>
        Lab {labName}
        {connectivity.alias && ` · DNS alias ${connectivity.alias}`}
        {connectivity.mode === "internalBridge" &&
          (connectivity.attached ? " · Attachment verified" : " · No verified attachment")}
      </small>
      {connectivity.mode === "internalBridge" && (
        <>
          <small>
            {connectivity.peers.length > 0
              ? `Approved peers · ${connectivity.peers.map((peer) => peer.alias).join(", ")}`
              : "No other approved peers in this lab"}
          </small>
          {connectivity.peerSettings?.map((peer) => (
            <small key={peer.variable}>
              {peer.variable} = {peer.alias}
            </small>
          ))}
        </>
      )}
    </div>
  );
}
