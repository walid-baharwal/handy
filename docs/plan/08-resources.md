# 8 · Resource management and connected labs

[Roadmap](../DEVELOPMENT_PLAN.md) · [Launch planning](05-readiness.md) · [Isolated labs](06-isolation.md) · [Agent interface](cli.md)

**Delivery baseline.** [PR #58](https://github.com/walid-baharwal/handy/pull/58) merged the first implementation of 8.1–8.5 at `f40f9a9`. The boxes below track acceptance evidence. The remaining work uses that code on `feature/connected-labs`. Keep a single application, resource policy, image lifecycle and portable format. Include CI repairs in the same PR.

**User journey.** A teammate imports a reviewed recipe. Their agent resolves checkouts, packages, images and local credentials using the repository notes. They review the laptop budget, run a worker, API and database, try a PR image for just the API, and restore it. The worker reconnects, the database keeps its data and a fresh export still describes main. A second lab can use the same names independently.

**Question before Start** — With my IDE, browser and other labs running, can I start this recipe and still have room to work?

**Example.** The laptop reports 6 GiB available. I reserve 2 GiB for other work. A recipe needs an API requesting 512 MiB, a worker requesting 1 GiB and a database already running in this lab. Handy estimates 1.5 GiB additional demand and 2.5 GiB left after the reserve. A second isolated database counts again. If the browser uses another 3 GiB before I start, the refreshed estimate warns me. A warning never closes an app or changes my settings.

## 8.1 Measure the machine

- [ ] The tray process owns one shared, time-stamped sampler. Read on demand, coalesce simultaneous requests, cache for about two seconds and refresh visible views every five seconds. Stop polling when hidden. Never run OS or Docker calls under the application data lock or create a second runtime for CLI requests.
- [ ] Provide total, available, reserved and usable values. Use integer millicores for CPU (1000 = one logical CPU), bytes for memory, swap, storage and VRAM, and counts for processes. Compute CPU headroom from a bounded interval of idle and total counters. Label it an estimate. Use available memory including reclaimable cache when the OS supplies it. Never treat swap as RAM.
- [ ] Measure free space available to the current user on the profile filesystem. Identify the scope. Show other storage pools separately when known. Never assume Docker stores its images on that filesystem. Report GPU devices and available dedicated VRAM when detectable. Distinguish an unavailable measurement, no device and actual zero capacity. No driver installation or elevated access.
- [ ] Prioritize Fedora. Provide native equivalents on Windows and macOS where supported. Expose per-metric source, freshness and limitations. Use null with a reason for missing, stale or denied measurements. Tolerate sleep, counter resets, disappearing devices and partial failures. Omit usernames, command lines, paths and unrelated process names from agent responses.

## 8.2 Configure service requests and limits

Keep policy local to this profile. Key overrides by lab and stable service ID using [InstanceKey](../../src-tauri/src/instance.rs). A lab override takes precedence over a service default, then the Balanced preset. Removing an override restores inheritance. The following editable estimates are starting points for ordinary local processes. They do not reserve hardware.

| Preset | CPU request | RAM request | GPU request |
| --- | ---: | ---: | ---: |
| Light | 250m | 256 MiB | None |
| Balanced | 500m | 512 MiB | None |
| Performance | 1000m | 1 GiB | None |
| Custom | User value | User value | Optional device and VRAM estimate |

- [ ] Start with a suggested system reserve of 10% of logical CPU capacity and 15% of physical RAM, both editable. Support explicit disk reserve and additional disk demand. Default additional disk use to unknown if an image pull, build or volume growth cannot be sized. Explain estimates and show measured peaks separately. Never silently learn or apply new settings.
- [ ] Persist a versioned private policy under the existing profile owner lock. Apply validated changes atomically with a revision, session and request ID. Replaying a request returns its prior result. Reject stale writes, wrong labs, unknown services, duplicate targets, overflows and limits below requests. Support one batch covering the lab. Keep the previous policy on failure. Preserve existing profiles, offline build settings and portable bundle formats.
- [ ] Limits are optional and initially unset. Pass explicitly selected CPU and memory limits to supported managed Docker launches, including selected Compose services and one-shots. Freeze the effective limits with the launch and preserve them across switch and rollback. Distinguish requested, applied, advisory, unsupported and restart-required. Never claim enforcement on native processes, remote dependencies or unsupported engines. Reject unsupported hard limits explicitly. No automatic restarts, GPU assignment or disk quotas.

## 8.3 Forecast a launch and observe a run

- [ ] Reuse [preview_launch_plan_details](../../src-tauri/src/readiness_application.rs) and its graph, lab, config revision and runtime revision. Count each unique instance once. Include transitive dependencies. Charge new launches only. Existing processes already affect the host sample. Mark pending admissions, cleanup or uncertain reuse as unresolved. Remote observations cost no local service allocation. Keep port conflicts and readiness blockers visible separately.
- [ ] For each dimension compute usable = max(0, available − reserve), then compare with additional requests. Report remaining or shortfall per dimension and largest contributors. Avoid unsigned underflow and aggregate overflow. Show insufficient if any known shortage exists, otherwise unknown if a required value is missing, otherwise fits. Report optional unknowns separately. Never combine VRAM across devices or count an existing launch twice. An unmeasured GPU is irrelevant to a CPU-only recipe.
- [ ] Show estimates before launch, refresh at start and mark stale revisions. Warnings are advisory for ordinary starts and existing scripts. Keep existing lifecycle admission, idempotency and release semantics. No automatic killing, throttling, rebuilding or changing the requested recipe. Reuse the dimensions from [integration review](../../src-tauri/src/integration_review.rs) where compatible. Keep caller-supplied scenario data distinct from observed host data.
- [ ] Attribute live CPU and memory only to verified managed generations. Guard against PID reuse, replacement and shared ownership. For supported containers inspect only the approved local engine and exact container IDs. Identify coverage such as process-only or container. Keep bounded per-generation peaks with sample age and reset on replacement. Report unavailable rather than attributing another process. Sampling must never delay stop or cleanup.

## 8.4 Storage visibility

- [ ] Separate free filesystem space from Handy-owned data, logs, images, volumes and build cache. Use bounded, explicit on-demand inventory. Identify shared layers, missing sizes and retained resources. Avoid adding overlapping totals. Never scan unrelated home folders or contact a remote Docker daemon.
- [ ] Offer a read-only cleanup preview with reasons to retain active, shared, pinned, restorable, external or uncertain resources. Reuse existing desktop cleanup for supported inactive resources only. This phase adds no delete or prune command. Image naming policy remains external to Handy.

## 8.5 Desktop and agent workflow

- [ ] Add **Resources** alongside Stacks, Recipes and Console in [App.tsx](../../src/App.tsx). Reuse existing controls, typography, colors and spacing. Respect the selected lab. Show host availability and reserve, service profile, request, limit, current use and peak. Provide a target picker, batch editing, reset, readable shortfalls, refresh and a compact estimate beside Start. Keep keyboard navigation and the 880 × 600 window usable.
- [ ] Route desktop, CLI and MCP through the same HandyApplication methods. CLI group `handy resources` exposes `status`, `usage`, `plan`, `policy`, `preview`, `apply` and `storage`. Use the existing lab, target, file/stdin, JSON, field selection and bounded result conventions. MCP uses matching `handy_resources_*` tools. Expose preview and apply only with edit permission. Check access again at commit. Bind preview to exact inputs and revisions. Display changes before saving. Document exact implemented commands and limitations in the agent guide.
- [ ] An agent can inspect availability, plan one recipe, preview several service budgets, apply explicitly and refresh the estimate. A revoked client cannot change settings. No machine telemetry goes into portable recipes or ordinary operation logs.

## 8.6 Share a reviewed baseline

- [ ] Publish the existing portable JSON plus short setup notes from a clean, reviewed main configuration. Record the revision of each participating repository and exact public image pins where permitted. Keep private identifiers, registry access, machine paths, credentials and checkout instructions local. The teammate's agent handles cloning, dependency installation and image acquisition under existing approvals.
- [ ] Reuse [portable export](../../src-tauri/src/portable_application_export.rs). Read the saved definition and baseline artifact. Never promote an activation, temporary image, restored snapshot, resource override or observed runtime to the shared baseline. If the baseline cannot be distinguished, report that explicitly. Compare normalized exports before, during and after a switch. Preserve intentional edits to saved definitions.
- [ ] Keep the receiving profile inert until its owner binds local inputs and explicitly opts in to connectivity. Document alias requirements in setup notes if the current schema has no appropriate field. No automatic network creation on import, discovery, preview or resource estimation.

## 8.7 Connect the selected services

**Control case.** Start with a disposable local Compose project. A local override selects only an API image. Recreate just that service without dependencies and check the worker can make a new request by DNS, the database marker survives and restore works. Compare with a reviewed switch in Versions or the authenticated CLI with the same resource and ownership checks. Keep externally managed projects separate.

- [ ] Extend [ContainerBinding](../../src-tauri/src/image_catalog_bridge.rs) with an optional local connectivity setting. Default existing profiles to detached networking (`none`). Let the desktop owner opt a service into an internal, user-defined bridge for one named lab. Show the lab, stable DNS alias and who can reach it. Require explicit approval for all members. Reject collisions, unsafe aliases, mismatched engines and changes to live members requiring restart. Keep existing unconnected services working.
- [ ] Use a single bridge per Handy profile, lab and approved local Docker engine. Persist creation intent and exact daemon/network ID plus owner labels using [lab resources](../../src-tauri/src/lab_isolation/lab_resources.rs). Serialize concurrent creation. Verify actual driver, internal mode, labels and membership. Never adopt by name, join another lab or use the host, default, external or arbitrary named networks. Retain uncertain resources with a reason. Remove only via reviewed cleanup after checking there are no endpoints or pending claims. Never tear down a project or remove volumes on switch.
- [ ] Carry the approved network ID and alias through [PreparedImage and ContainerClaim](../../src-tauri/src/execution_bindings/docker_lifecycle.rs) and [frozen settings](../../src-tauri/src/container_runtime.rs). Use stable aliases such as `api` and `db` with internal ports. Allow only necessary local peer settings, using the existing local binding model. Keep published host ports, additional mounts, privileged settings, arbitrary Compose directives and secret values out of this increment. Never silently override an explicit Compose `network_mode: none`. Require a compatible reviewed source for connected Compose.
- [ ] Show the effective mode and alias in the current container editor, Versions preview and scoped CLI/MCP output. Keep existing local permission checks, theme and keyboard controls. Offer actionable errors for unreachable peers, missing bindings and alias collisions. Treat internal connectivity as access between approved peers, not a guarantee that an application authenticates callers.

## 8.8 One-service replacement under the same budget

- [ ] Extend the existing preview, switch and restore path. Validate the candidate, platform, permissions, current owner, generation, limits, worktree and exact network before stopping anything. Preserve alias, private settings, resource limits and readiness configuration. Only the chosen service generation may change. Recheck network membership after launch. Keep the prior artifact until replacement succeeds. Restore the prior launch on confirmed failure when safe. An uncertain stop never triggers a second launch.
- [ ] Count a shared database once in the current resource preview. Reject replacement while another activation holds the service. Preserve other labs, the previous-version record and database state. Refresh usage after switching and reset peaks only for the replaced generation. Explain a brief reconnect window. Stable DNS does not keep an open TCP connection alive.
- [ ] Keep the existing agent commands for scoped selection, preview, switch and restore. A teammate can bind locally once, then use either desktop or agent controls without a second controller. The operation receipt distinguishes launch, observed network attachment, readiness, rollback and any cleanup still required.

## 8.9 Local service settings across image changes

**Included in the connected-labs batch; acceptance remains pending CI.** The internal bridge gives containers a way to reach peers. A browser on the laptop still needs a route to the gateway. This work adds narrowly scoped host access, persistent data, configuration and secret references to the existing service binding. Private-input staging currently fails closed on Windows. Live-engine reachability and the full acceptance scenario below still require evidence.

On Linux, the internal-bridge gateway relay requires a local Docker bridge visible in sysfs, device-bound sockets, and a trusted system `ip` from iproute2 that supports JSON and source/port-aware route queries. It fails closed when those checks are unavailable. The local real-engine scenario covers a synthetic HTTP secret peer; it does not establish Secrets Manager SDK compatibility or an imported-profile roundtrip.

### One local binding per lab and service

- [ ] Store settings under the existing profile, lab and service identity independently of the selected image. Keep a revision and freeze the approved settings for each generation. The desktop and authorized agents use the existing preview, apply and receipt flow. List the exact changes, restart requirements, affected owners and compatibility risks before applying. Never change an unrelated lab or implicitly grant access to a new image.
- [ ] Check port, mount, data-format and secret requirements against the candidate before replacing a service. A new executable can read every input it receives. Require renewed local approval when the artifact falls outside the approved trust scope. Revalidate the selected inputs at launch. If a binding changed, stop and request a fresh preview.

### Smallest useful set

| Setting | Behavior and limits |
| --- | --- |
| Browser or host access | Publish an explicitly selected gateway TCP port on IPv4 loopback only. Default to no publication. Reuse [port leases](../../src-tauri/src/lab_isolation/port_leases.rs) for a fixed port or allocate one initially and remember it. Check collisions before stopping the running service, verify the effective listener and keep its address across switch and restore. A lost port is a visible failure. Never silently move it or bind all interfaces. |
| Persistent data | Use a named local volume per service and lab, reused by default. Offer a fresh volume or an explicitly approved existing compatible volume. Preserve the old reference and data. Verify engine identity, ownership and target before each attach. Refuse ambiguous ownership, simultaneous incompatible writers and cross-lab reuse. Stop, switch, restore and ordinary cleanup never remove volumes. |
| Configuration files | Bind individual approved regular files read-only to explicit container paths. Validate the canonical source and target at preview and launch. Reject symlink escapes, missing files, sockets, broad directories, writable mount requests and overlapping targets. A missing file never creates a host directory. |
| Environment and secrets | Keep non-sensitive runtime values separate from private local references. Resolve each secret only for the approved launch. Prefer a private read-only file when the service supports it. Require explicit consent for environment injection and disclose engine inspection risks. Never put raw secret values in arguments, previews, receipts, logs, exports or retained diagnostics. Clear transient copies on failure and stop. |
| Local test endpoint | Allow an existing Secrets Manager-compatible emulator as an ordinary peer. Configure its lab DNS address, region and synthetic local credential references through the same settings. A service may use its own SDK. Require an explicit local endpoint for this scenario, with no fallback to a cloud endpoint or host credential chain. Handy does not provision a vault or need a cloud account. |

### Constraints to resolve before declaring support

1. **Reachability.** Prove loopback publication on the actual engine with the internal bridge in use. Host loopback inside a container targets that container. An existing host-only emulator needs a reachable, approved route. Prefer a same-lab emulator service. If the engine cannot expose the gateway safely, report it as unsupported. Never weaken the whole bridge or silently enable host networking.
2. **State compatibility.** An image rollback cannot undo a schema migration. Keep data compatibility and backup or restore decisions separate. If compatibility is unknown or the change is destructive, require a reviewed fresh data set or a separately verified recovery path. Do not migrate silently.
3. **Sharing.** Export only logical requirements, such as gateway port, data role, read-only config role and secret role, using existing portable slots where possible. Exclude local port assignments, paths, values, private reference names, volume identities, credentials and personal overrides. If the format cannot express a requirement safely, block export or mark it unresolved. A receiving agent maps local resources, then the owner approves them before execution.

### Acceptance scenario for 8.9

Use synthetic data in two disposable labs. Reach the gateway from the host, make the API read a database marker and confirm a local secret lookup by its effect without printing the value. Switch and restore only the API. Check the same gateway address, a fresh worker response from each revision, unchanged peers, unchanged resource limits and unchanged shared export. Recreate the compatible database and read the original marker. Confirm the second lab has separate data and ports. Exercise an occupied port, a replaced file, an incompatible schema and a missing secret. Check redaction on every failure. Import into a clean profile, confirm it remains inert until rebound, then repeat the request. Keep live-engine evidence separate from fixture results.

**Outside scope.** General Compose passthrough, arbitrary host routes, public listeners, automatic database migrations, cloud provisioning and a new secret store or blueprint format.

## Acceptance and delivery

| Scenario | Required local evidence |
| --- | --- |
| Busy laptop | Deterministic counter samples reproduce the memory example above. Missing GPU, low disk, stale CPU, zero RAM and reserve larger than availability remain distinct. |
| Shared and isolated runs | A diamond dependency counts once. A running instance adds no duplicate demand. A second lab counts its own launch. Remote and pending rows are explained. |
| Policy safety | Two editors race, one loses without partial changes. Retry after restart, revoked authorization, invalid limits and malformed input are covered. Existing unconfigured launches retain their behavior. |
| Runtime and storage | Fake Docker records exact launch arguments and rollback. Replacement clears peaks. Unsupported hard limits fail clearly. Reviewing storage cannot remove data. |
| Client parity | Desktop, CLI and MCP agree on a fixture. Show compact output, stale preview and denied edits. Cover keyboard access and unavailable metrics. |
| Connected replacement | Prove the Compose control first in CI and exercise the Handy path with the same disposable topology. Capture API identity before and after, a new worker request returning the selected revision, unchanged worker and database IDs, preserved DB marker, restored revision and unchanged baseline export. Report real-engine and fixture evidence separately. |
| Failure boundaries | A second lab reuses aliases without sharing the network. Reject an unrelated bridge, a stale ID, duplicate alias, wrong daemon, unapproved peer and occupied cleanup target. A failed replacement leaves an actionable receipt and preserves its neighbors. |

**Delivery order.** [PR #59](https://github.com/walid-baharwal/handy/pull/59) integrated the provider, app lifecycle, desktop and automation changes. Follow the [local verification sequence](verification.md) on the merged application. Use disposable synthetic data and no private infrastructure. Commit fixes locally, then publish the verified batch once. Record platform coverage and unverified cases before marking complete.

**Deferred.** Network throttling, temperature, battery policy, advanced I/O shaping, automatic tuning and destructive storage cleanup are outside this phase.
