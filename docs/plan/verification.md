# Verification and delivery

[Roadmap](../DEVELOPMENT_PLAN.md) · [Historical package test](../packaged-mcp-smoke.md) · [CI workflow](../../.github/workflows/ci.yml)

Use this guide at each checkpoint. Run the focused regression first, then the full suite on the candidate for a PR. If a change affects what a prior test exercised, repeat that test on the revised candidate.

## Local prerequisites

Run from the repository root. Check the [development instructions](../../README.md#development), pinned package manager, local Git identity and actual platform before starting. The repository uses Node 22+, pnpm 10.33.2, Rust with rustfmt and Tauri 2. Use the lockfiles.

- **Core checks** need the Rust toolchain and JavaScript dependencies. The core feature runs with no desktop development libraries. If dependencies are absent, use `pnpm install --frozen-lockfile`.
- **Native Linux** needs GTK 3, WebKitGTK 4.1, D-Bus and the remaining Tauri prerequisites. Check `pkg-config --modversion gtk+-3.0 webkit2gtk-4.1 dbus-1` and `cargo fmt --version`. The temporary November development tree was absent in December. Recreate a disposable development environment or use a suitable build runner. Record the versions and commands that worked.
- **Packaged Linux** needs RPM tooling, D-Bus, Python PyGObject/AT-SPI, Xvfb, xdotool and ImageMagick. The [existing harness](../../scripts/smoke-packaged-linux.py) accepts explicit paths for Xvfb and xdotool. Use a fresh extracted package and profile for the candidate.
- **Mixed labs** need a disposable local Docker context with Compose, a local fixture HTTP server and temporary Git worktrees. Use test-only credentials and resource names. Record real-container coverage separately from fixture doubles.

## Common checks

Run these commands individually. The formatting command below checks without rewriting. A missing tool is a setup failure. Record it separately from test failures.

```sh
git status --short --branch
git diff --check
pnpm format:check
pnpm build
pnpm test:frontend
cargo test --manifest-path src-tauri/Cargo.toml --no-default-features --locked
pnpm test:core
pnpm test
git diff --check origin/main...HEAD
```

Include new tests in the commands CI actually runs. Currently `test:frontend` names one test file. Extend the script when adding files. Use the Windows runner in [test-native.mjs](../../scripts/test-native.mjs). Keep core tests independent of a display. For timing failures, capture the first failure, replace timing guesses with a bounded condition, then run the case alone and under normal suite concurrency.

## Package and integration evidence

1. Run the [Linux RPM build and extraction procedure](../packaged-mcp-smoke.md) using a fresh output directory per candidate. Derive the actual RPM filename from the build. Use `--evidence` with a temporary directory. Do not overwrite November's proof.
2. In phase 1 exercise the packaged UI and a real stdio MCP client. Repeat after the CLI lands, changes to IPC/packaging and at final acceptance. For intermediate phases run the relevant scenario in the phase checklist. Rebuild after changes to the tested code.
3. Verify the exact process counts, matching runtime and owner identities, safe retries, disconnect/reconnect, scoped release, bounded logs, secret redaction and clean tray quit/reopen. Extend the harness as new controls land. Check accessible names, keyboard navigation, pending and error states for changed desktop flows.
4. Record the tested source SHA, package and binary SHA-256, OS, commands, expected and observed results, any failures and sanitized evidence. Keep screenshots, compact snapshots and reports under a dated phase directory in `docs/evidence/` when useful. Exclude credentials, real machine paths, raw environment values, local connection files, full journals and binary packages.
5. On Linux, Windows and both Mac architectures, distinguish compilation, automated tests, package creation and actual packaged execution. Label any unrun desktop scenario explicitly. The current CI matrix builds packages but does not run the Linux native UI harness.

## Merge and resume

- [ ] Check the real remote, working tree and branch. Fetch current `origin/main` once implementation begins. Compare the base tree and feature delta. Integrate new upstream code only when needed. Preserve existing checkpoints and unrelated edits. Never replace the branch with stale local `main`.
- [ ] Commit tested changes in coherent units. Verify the diff contains the intended files and sanitized evidence. Have a fresh Sol Medium reviewer check the final candidate against its linked cases, compatibility, access and cleanup rules. Resolve material findings and retest affected paths.
- [ ] Push the feature branch and open or update its PR against `main`. State the user-visible behavior, validation evidence, migrations and rollback limits. Link the relevant phase. Check the remote head SHA matches the reviewed commit. Resolve review blockers and require passing Ubuntu, Windows, Intel macOS and Apple Silicon jobs on the current revision. Do not count an old run or silently skip a failed platform.
- [ ] Merge with a merge commit after the checks pass. Reconfirm the head before merging. Verify the intended commits are ancestors of remote `main` and monitor the post-merge workflow. If it fails, investigate and repair through a focused PR before continuing dependent work.
- [ ] Update the roadmap handoff at each checkpoint. Record branch and tested SHA, cases passed/failed/unrun, evidence paths, PR, merge SHA, CI link, blocker and next unchecked item. Leave private values out. If interrupted after a push or merge, check GitHub before repeating anything.

## Recovery rules

Use fresh profiles for failure injection. For a published regression, revert through a reviewed PR if required. Before any storage upgrade, keep a recoverable copy and exercise restoration on a disposable profile. Stop Handy before switching storage versions. Preserve newer state separately and restore a matched configuration and operation store. Do not erase receipt history, replay interrupted operations or infer process control from saved identifiers.
