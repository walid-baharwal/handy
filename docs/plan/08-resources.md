# 8 · Resource management

[Roadmap](../DEVELOPMENT_PLAN.md) · [Launch planning](05-readiness.md) · [Isolated labs](06-isolation.md) · [Agent interface](cli.md)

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

## Acceptance and delivery

| Scenario | Required evidence in GitHub CI |
| --- | --- |
| Busy laptop | Deterministic counter samples reproduce the memory example above. Missing GPU, low disk, stale CPU, zero RAM and reserve larger than availability remain distinct. |
| Shared and isolated runs | A diamond dependency counts once. A running instance adds no duplicate demand. A second lab counts its own launch. Remote and pending rows are explained. |
| Policy safety | Two editors race, one loses without partial changes. Retry after restart, revoked authorization, invalid limits and malformed input are covered. Existing unconfigured launches retain their behavior. |
| Runtime and storage | Fake Docker records exact launch arguments and rollback. Replacement clears peaks. Unsupported hard limits fail clearly. Reviewing storage cannot remove data. |
| Client parity | Desktop, CLI and MCP agree on a fixture. Show compact output, stale preview and denied edits. Cover keyboard access and unavailable metrics. |

**Delivery order.** Agree on shared types first. Build samplers, policy and planning, runtime adapters, desktop and agent transports in parallel. Integrate together on `feature/resource-management` and push one batch. Use GitHub CI only. Merge as soon as repository protections permit and have the dedicated fixer watch main. Record the actual supported platforms and any unverified cases before marking complete.

**Deferred.** Network throttling, temperature, battery policy, advanced I/O shaping, automatic tuning and destructive storage cleanup are outside this phase.
