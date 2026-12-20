# 3 · Edit services and recipes

[Roadmap](../DEVELOPMENT_PLAN.md) · [CLI contract](cli.md) · [Next phase](04-bindings.md)

**Outcome.** A developer or authorized agent can inspect, create, validate and update a service or nested recipe. The desktop displays changes immediately. Saving or previewing a definition cannot run a start, status, cleanup or detection command.

## 3.1 Introduce versioned configuration

- [ ] Define a v2 document containing stable projects, service definitions, recipes, local binding records and a persisted configuration revision. Keep portable fields and machine-local fields in separate sections, committed as one transaction. Treat v1 projects, command IDs, group IDs, nested membership and display order as compatibility inputs. Map commands to services and groups to recipes without reinterpreting their shell text.
- [ ] Keep raw legacy start, status and cleanup scripts local. Project the same IDs, target kinds and default-lab semantics to older callers. Introduce structured executable plus argument arrays for new process definitions, a relative working directory and references to approved roots. Store executable settings locally and keep the portable execution specification limited to declared inputs and references.
- [ ] Under the desktop owner lock, validate the existing primary or recovered backup, preserve the originals, stage v2 beside them, re-read, validate and atomically replace using the private-file helper. Add a last-known-good v2 backup. Test interruption at staging and replacement. Existing v2 corruption must enter v2 recovery instead of silently reverting to stale v1. Reject unknown future versions without writing.
- [ ] Preserve local trust for existing desktop definitions. Record origin and the reviewed execution revision for new or changed executable content. Keep recovered and migrated data visible in the desktop. Provide a recovery procedure using copies of the config and receipt store from the same checkpoint.

## 3.2 Use one validation and apply transaction

Expose `handy definitions inspect`, `validate`, `preview` and `apply` with matching `handy_definition_*` tools. Typed inputs identify a service or recipe by ID and kind. Read bounded JSON from a file or stdin. Agents submit changes to allowlisted fields only. Omitted private fields survive updates. Reject attempts to save a redaction marker as a value.

- [ ] Validate IDs, project ownership, missing or duplicate targets, nested cycles, working-directory containment after resolving symlinks, and all referenced bindings. Use [the existing resolver](../../src-tauri/src/model.rs) for membership. Reject membership or execution changes to active targets including indirect changes through a project or nested recipe. Permit display-only edits.
- [ ] Preview returns a sanitized diff, missing bindings, affected active instances, execution trust changes, session, config revision and a server-issued preview ID. Bind it to the canonical change set and revision. Keep previews in memory and expire after ten minutes or restart. Recheck access, revision, active claims and paths at apply.
- [ ] Reject a reference to an unknown slot. Allow a declared slot without a local value and identify it as unresolved. Block execution until required slots are bound.
- [ ] Require the preview ID, original session, expected config revision and request UUID for apply. Check authorization first, then the durable applied-request index before checking current session, revision or preview expiry. For exact retries return the original sanitized result. Different intent under the same key conflicts. Persist the index with the JSON configuration commit, including earlier applied keys. Live changes invalidate stale editors without discarding drafts.
- [ ] Distinguish a failure before replacement from uncertain durability after rename. In the latter case, reconcile the revision and applied-request index from disk under the owner lock before accepting further writes. Preserve the original request key on error. Test a lost response followed by expiry, later edits and restart, plus a failed directory sync.
- [ ] Expose definition writes through a separate **Allow definition edits** desktop setting, off by default and saved across desktop restarts. **Disable access** clears the saved grant. Preserve inspect and lifecycle access for existing clients. Mark agent-created or changed executable content pending desktop trust. Show the exact local executable, arguments, working directory, probes and cleanup in the review. Bind approval to the reviewed revision. Invalidate it on execution-affecting changes.
- [ ] Block all execution paths for untrusted content, including periodic status checks, recipe expansion, probes and cleanup. Allow agents to assemble already approved services into recipes without a second execution approval. Definitions with missing required local inputs stay disabled. Desktop approval saves trust only. Starting remains a separate action.

## 3.3 Check the complete edit flow

- [ ] Migrate a fixture with nested groups, custom cleanup, non-ASCII paths and a recovered backup. Confirm no change to IDs or legacy behavior. Repeat startup and simulate corrupt and newer schemas.
- [ ] Have two clients preview competing changes. Apply one, replay its request, reject the other as stale and verify the desktop receives exactly one new revision. Race apply against start and test a change to a nested target used by an active parent.
- [ ] Save a definition containing a harmless marker-producing status command in a disposable fixture. Wait through a reconcile cycle and restart. No marker may appear while pending trust. Confirm that a client with lifecycle-only access cannot grant trust or modify executable settings.
- [ ] Cover CLI input failures, UI diff and conflict handling, MCP projections and edits that preserve hidden legacy text. Update help, examples and schema fixtures. Pass the [merge gate](verification.md#merge-and-resume).
