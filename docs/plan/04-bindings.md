# 4 · Bind worktrees, containers and endpoints

[Roadmap](../DEVELOPMENT_PLAN.md) · [CLI contract](cli.md) · [Next phase](05-readiness.md)

**Outcome.** Run a recipe with an API in one Git worktree, a worker in another, a pinned container and an approved remote dependency. Switch only the API. The database, worker, credentials and other active recipes must keep their original state.

## 4.1 Resolve and switch one worktree

- [ ] Add named binding slots to service definitions and selections to recipes. Store machine paths and credential references in the local configuration section. Keep durable lab data and fixtures under Handy's application data root or an explicit external lab root, outside application checkouts.
- [ ] Expose `handy bindings list|inspect` and use the phase 3 preview/apply path for binding edits. Desktop settings own approved roots and credential sources. Resolve the instance's selected binding once at admission. An explicit selection overrides a recipe default, then the service default. Missing or incompatible selections fail preflight. Reject conflicting selections for one shared instance.
- [ ] Canonicalize each worktree root, validate it as the selected Git worktree, and record the actual revision and dirty state at launch. Resolve the service working directory inside that root. Detect changed paths or changed revisions between preview and execution. Never checkout, stash, pull or reset a developer's files.
- [ ] Build a per-generation execution record with private environment, working directory, executable, arguments, status and cleanup settings. Preserve inherited behavior for legacy commands. For new definitions pass an explicit allowed environment plus service overrides and resolved references. Reject duplicate/conflicting keys. Redact per-instance values before recording output. Do not change the desktop process environment.
- [ ] Add `handy restart --instance ID` and `handy switch --instance ID --binding ID`, corresponding MCP tools and a desktop preview. Use the lifecycle receipt protocol. Reject a disruptive switch when another activation shares that instance. Require explicit release of competing owners. Keep the same instance and sole activation on success, with a new generation.
- [ ] Preflight the replacement before stopping. If cleanup fails, keep its obligation and abort the switch. If replacement launch fails, do not commit the new default. Try to restore the previous frozen launch once if safe, report both outcomes, and retain unresolved cleanup. Never claim restoration if the old root, credential or revision is unavailable.

## 4.2 Add typed local containers

- [ ] Support a digest-pinned image and a selected Compose service with a resolved digest-pinned image. Use the installed local Docker CLI with native argument arrays, an explicit private project name, and a timeout. Check tool availability before effects. Reject builds, floating tags, privileged execution and unapproved mounts for the typed backend. Require a local Docker context.
- [ ] Inspect resolved Compose configuration before launch. Require selected dependencies to be explicit Handy members and suppress implicit dependency launches. Until phase 5, reject configurations that require ordering Handy cannot yet guarantee. Preserve [existing Compose suggestions](../../src-tauri/src/detector.rs) as legacy command definitions with their current behavior.
- [ ] Record backend IDs, instance labels, selected service and launch generation. Recheck identity before stop. Limit stop to the claimed service or container. Avoid project-wide teardown and volume removal on release. Treat unexpected pre-existing resources as external conflicts. No adoption by matching names, labels alone or ports.
- [ ] Display backend, digest, namespace, ports and ownership in the UI and sanitized CLI/MCP detail. Keep full local paths in the desktop. Preserve generation-specific logs within the same bounded log reader.

## 4.3 Support approved remote dependencies

- [ ] Offer read-only endpoint definitions with approved scheme, host and port. Reject embedded credentials, unapproved redirects and endpoints outside the desktop's approved set. Keep endpoint observations separate from local process control.
- [ ] Let a recipe select approved AWS or Azure development profiles through the application's supported environment settings and local credential references. Start with named local environment references and profile names. Validate availability without printing secrets. Do not provision resources, alter identity settings or call cloud lifecycle APIs.
- [ ] Keep raw secrets out of JSON definitions, previews, argv, exported files, receipts, diagnostics and logs. Validate with synthetic credentials and local fixture endpoints. Show missing bindings as actionable configuration errors.

## 4.4 Demonstrate independence

- [ ] Create two disposable worktrees with different revisions and one dirty file. Run the mixed recipe. Switch only the API and prove the worker's PID/generation, environment, shared DB container ID and stored marker remain unchanged. Exercise concurrent ownership rejection, invalid roots, missing credentials, launch failure and stale callbacks.
- [ ] Use a real disposable local Docker project to prove typed service stop preserves siblings and volumes. Test a conflicting external container, unsupported Compose options and missing Docker. Use fixture doubles in cross-platform tests and record the separate real-engine result.
- [ ] Confirm remote start/stop is unavailable, inspect does not mutate the fixture and no credential appears in recorded artifacts. Update the agent guide and pass the [merge gate](verification.md#merge-and-resume).
