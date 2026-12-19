# 6 · Isolated lab instances

[Roadmap](../DEVELOPMENT_PLAN.md) · [CLI contract](cli.md) · [Next phase](07-portability.md)

**Outcome.** Run a recipe in two labs on one machine, stop one and verify the other keeps its own processes, ports, data and credentials. Preserve the default lab for existing users.

## 6.1 Make the lab boundary explicit

- [ ] Add `handy labs list|create|inspect`, a desktop lab selector and matching MCP operations. Lab creation allocates a persistent ID and local settings. It runs nothing. Add `--lab ID` to starts, previews and scoped reads. Release an activation by its exact ID. If a lab selector is supplied with it, reject a mismatch.
- [ ] Default requests without lab selection to the legacy default lab. Require explicit `--all-labs` for cross-lab lists. Keep graph resolution, runtime controls, operation history, logs, cursor scope, readiness and cleanup keyed by lab and instance. Surface the lab in every detail view and activity row.
- [ ] Share identical instances across recipes within a lab. Separate managed instances across labs. Permit both labs to inspect the same approved external endpoint. Do not silently share a local process, writable volume or temporary directory between labs.
- [ ] Require bindings that declare their ports, data paths and writable resources for isolated mode. Keep opaque legacy shell commands in the default lab until the user supplies a compatible typed definition. Explain the missing requirements in preview. This separates development resources and does not sandbox arbitrary user code.

## 6.2 Allocate and release resources

- [ ] Derive filesystem-safe names from immutable IDs for Compose projects, named volumes, temp roots and test-resource prefixes. Maintain a per-lab manifest of exact resource IDs, creation provenance, scope and data lifetime. Keep durable fixture data outside the checkout. Use private directories and reject symlink escapes.
- [ ] Resolve explicit host port assignments or reserve an available local port for declared dynamic bindings. Propagate the chosen endpoint to dependent instances before launch. Serialize conflicting reservations across labs, account for wildcard listeners and handle an external bind race as a structured failure. Release unused reservations on error. Never stop an existing listener to obtain a port.
- [ ] Reject fixed container names, conflicting project names, unsafe host mounts and undeclared external volumes in isolated mode. Inspect the resolved backend configuration. Give the user a specific binding to correct before any unrelated launch.
- [ ] Ordinary stop, release and application quit preserve durable lab data. Use a separate desktop cleanup preview for inactive labs. Show resource identities, data loss and retained items. Confirm against the exact reviewed manifest revision and recheck active claims, canonical paths and backend ownership before removal. Keep destructive cleanup unavailable through routine CLI/MCP stop.
- [ ] Persist creation intent before backend effects and verify the immutable resource ID afterward. On uncertain ownership, retain the resource and record the reason. Recovery treats confirmed absence as complete and never removes a same-name replacement. Test a crash between deletion and checkpoint.
- [ ] After restart, keep previous activations interrupted and surviving processes external. Verified backend identity plus the manifest can authorize explicit cleanup of that exact resource only. They cannot restore an activation or authorize automatic termination.

## 6.3 Snapshot and restore a lab

- [ ] Create a versioned, deterministic lab snapshot of the resolved graph, bindings, exact worktree revisions and dirty-state evidence, published digests or local image IDs and provenance, resource declarations and dependency settings. Capture runtime version evidence separately from desired selections. Exclude secret values, live authority and machine-specific credential contents. Identify local paths, image IDs and external data as local requirements, not portable guarantees.
- [ ] Preview restore against a selected lab with exact missing inputs, unavailable revisions or images, credential references, data and resource conflicts. A snapshot records references and metadata, not database contents; preserve existing data unless a separately reviewed data operation is authorized. Apply only after explicit approval of the preview and revalidate its revision. Do not fetch, pull, build, checkout, or start implicitly. A missing exact input blocks restore with a remedy.
- [ ] Switch only selected instances using the existing ownership and preflight rules. Shared owners must release first. Preserve unrelated labs, resources and active services; report partial failure and recovery without claiming a complete restore. Restoration never revives old activations or control over external processes.

## 6.4 Prove isolation

- [ ] Launch the same API + DB recipe in labs A and B with different worktrees and credentials. Assert different instance IDs, processes, host ports, Compose names, volumes and log scopes. Seed distinct markers. Switch A and release A while B serves requests. Reopen A and verify its data survived.
- [ ] Exercise simultaneous conflicting starts, port takeover after preflight, a stale log cursor from another lab, a mismatched activation, a reused display name and an external process on the requested port.
- [ ] Preview cleanup, change the manifest, and reject stale confirmation. Run confirmed cleanup only on a disposable lab. Verify B, an external volume, a symlink target and unrelated files survive. Simulate a mid-cleanup interruption and resume without double deletion.
- [ ] Snapshot a mixed-source lab, change one selection and restore it after preview. Verify exact version evidence, unavailable input rejection, no implicit effects, preservation of data and the other lab, and shared-owner rejection.
- [ ] Verify scoped cleanup removes only reviewed disposable resources and leaves neighboring labs, requested evidence and cache intact.
- [ ] Document supported isolation boundaries and run the [merge gate](verification.md#merge-and-resume).
