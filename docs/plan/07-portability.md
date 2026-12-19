# 7 · Portable recipes and final acceptance

[Roadmap](../DEVELOPMENT_PLAN.md) · [CLI contract](cli.md) · [Verification](verification.md)

**Outcome.** Another developer can take a recipe into a clean Handy profile, see what it requires, connect local resources and run it without receiving the author's paths, credentials, data or execution permissions.

## 7.1 Export a portable selection

- [ ] Add a desktop export action, `handy recipes export --recipe ID --json` and an MCP export tool. Resolve the selected recipe, nested membership, required services and dependency closure. Preserve shared references. When a project is selected, include the intended member IDs in the preview. Omit unrelated projects and services.
- [ ] Define a versioned JSON format with a published schema and small checked-in fixtures. Use bundle-local references, names, typed roles, relative paths, dependency conditions, supported probes, approved image digests and logical binding slots. Order records deterministically. Use a separate format version from on-disk config.
- [ ] Construct the document from allowed fields. Exclude personal paths, raw shell commands, arbitrary free-form launch arguments, local profiles, credential names and values, environment dumps, connection data, live URLs with private details, ports allocated at runtime, activation history, logs, fixture contents and local trust. Reject unsafe selected fields or convert them to explicit binding requirements. Show omissions before export.
- [ ] Describe a legacy shell service as an unresolved local launch slot. Preserve its graph position and explain what the recipient must provide. Do not present an incomplete export as runnable. Export and preview must not execute hooks, read credential values or contact remote services.

## 7.2 Import without side effects

- [ ] Offer `handy recipes import preview --input FILE --json` and `handy recipes import apply --preview ID` with the same revision, request and access checks as [definition editing](03-editing.md). Support stdin and the equivalent UI/MCP path. Keep the server's file access local to the selected input, using bounded JSON bytes for agent requests.
- [ ] Check version, size, depth, duplicate IDs, references, graph cycles, paths, executable fields, binding types and compatibility before staging. Reject unsupported versions and unknown executable fields. Show additions, reuse, conflicts, omitted fields and missing local inputs.
- [ ] Default to new local IDs for a new import. Allow explicit reuse of compatible definitions during preview. Require a fresh preview for changed mappings. Never silently overwrite a same-named definition or change an active instance. Apply the reviewed graph in one transaction and keep its ID mapping with the receipt for exact retry.
- [ ] Leave unresolved bindings disabled and imported executable changes pending local trust. Show how to bind and approve them. Start remains a separate action. Verify that no imported status command, detector, probe or cleanup runs during validation, import or idle reconciliation.

A lab snapshot is a separate reproducibility record, not a portable recipe or a backup of data. On transfer, resolve its local image IDs, paths and credential references through explicit local mappings; never silently replace exact versions or transfer trust.

## 7.3 Final demonstration

Use disposable profiles, two fixture Git worktrees, a pinned local database container, a local HTTP server standing in for a remote dependency and synthetic credentials. Use the packaged Linux app and its shipped executable. Record each step in the evidence index.

| Step | Required observation |
| --- | --- |
| Create | An agent previews and saves definitions. The UI displays them. Filesystem markers, processes and network counters show no execution before trust and start. |
| Start | A desktop recipe acquires API + DB. The CLI starts worker + the same DB. A real MCP client queries them. All three agree on identity, ownership, readiness and logs. The DB launches once. |
| Verify | Opt in to a disposable integration scenario with named identities, data, networks and ports. Inventory UI, API, worker, gateway, identity and store versions and compatibility; verify an authenticated gateway read and refusal. Record sanitized actor and effect receipts and distinguish health, provenance and application evidence. Test fresh and migrated data and an explicit rollback while preserving the previous revision and data. |
| Recover | Disconnect during a wait and retry with the saved intent. The receipt and activation match. Inject a failed probe and verify one blocked descendant, one independent success and a concise diagnostic. |
| Mixed sources | Resolve a published digest from an exact commit with publication evidence; reject a tested-only CI result. Use an existing local immutable image for another service and explicitly preview and approve a local build of a verified commit and recipe. Confirm no missing image causes an implicit build or pull. Include two worktrees and an approved remote fixture. |
| Switch | Snapshot the resolved lab, change only the API worktree and restore the recorded selection after preview. Verify runtime revision, image IDs/digests, isolated credential references and generation. The worker PID, DB identity and stored marker survive; a competing owner blocks switching. |
| Isolate | Start the same recipe in a second lab. Force a port conflict and correct it. Confirm separate paths, ports, data and filtered logs. |
| Release | Stop the desktop recipe. The worker and shared DB remain available. Release the CLI activation and confirm the second lab and remote fixture are unaffected. Ordinary stop retains data. |
| Transfer | Export to a fresh profile. Verify no private values, implicit execution or trust. Preview, supply bindings, apply once, approve locally and start explicitly. Compare the resolved service graph and repeat the ownership check. |
| Reopen | Quit from the tray, reopen, verify saved definitions and a new session. No automatic replay or renewed automation access. Explicit scoped cleanup leaves neighboring labs, requested evidence and cache intact. |

## 7.4 Close the roadmap

- [ ] Test round-trip equivalence after mapping IDs, malformed and newer input, missing bindings, a stale preview, interrupted writes, idempotent import, path escape, credential canaries and an existing project with the same name.
- [ ] Update the README, CLI examples, MCP guide and agent skill against the shipped interfaces. Include migration and recovery notes, supported platforms and known limits. Verify every published example on a fresh fixture.
- [ ] Complete the [verification and merge procedure](verification.md). Report each PR and merge commit, final CI, native platforms exercised, package hashes, evidence links, byte measurements and outstanding limitations. A successful package build alone does not establish interactive desktop behavior.
- [ ] Leave signing, release tags, public installers, update distribution and connection to the user's real agent environment for separate instructions.
