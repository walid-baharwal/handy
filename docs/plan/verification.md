# Verification and delivery

[Roadmap](../DEVELOPMENT_PLAN.md) · [Historical package test](../packaged-mcp-smoke.md) · [CI workflow](../../.github/workflows/ci.yml)

Use this guide locally before publishing a batch. Start from disposable profiles and keep fixtures, credentials and private evidence out of Git. Make focused commits on the local branch as repairs land. Run the affected checks after each repair and the complete local suite on the integrated candidate.

## Local prerequisites

Run from the repository root. Check the [development instructions](../../README.md#development), pinned package manager, local Git identity and actual platform before starting. The repository uses Node 22+, pnpm 10.33.2, Rust with rustfmt and Tauri 2. Use the lockfiles.

- **Core checks** need the Rust toolchain and JavaScript dependencies. The core feature runs with no desktop development libraries. If dependencies are absent, use `pnpm install --frozen-lockfile`.
- **Native Linux** needs GTK 3, WebKitGTK 4.1, D-Bus and the remaining Tauri prerequisites. Check `pkg-config --modversion gtk+-3.0 webkit2gtk-4.1 dbus-1` and `cargo fmt --version`. The temporary November development tree was absent in December. Recreate a disposable development environment or use a suitable build runner. Record the versions and commands that worked.
- **Packaged Linux** needs RPM tooling, D-Bus, Python PyGObject/AT-SPI, Xvfb, xdotool and ImageMagick. The [existing harness](../../scripts/smoke-packaged-linux.py) accepts explicit paths for Xvfb and xdotool. Use a fresh extracted package and profile for the candidate.
- **Mixed labs** need a disposable local Docker context with Compose, a local fixture HTTP server and temporary Git worktrees. Use test-only credentials and resource names. Record real-container coverage separately from fixture doubles.

## Test-first repairs

1. State the expected user-visible behavior and its source in the roadmap, contract or reported use case. Identify the specific outcome that would prove a regression.
2. Reproduce on the affected revision. Keep an existing failing test when it already captures the defect. Otherwise add the smallest regression that fails for the intended reason before editing production code. Save the revision, command and observed failure. For a compile failure, retain the compiler diagnostic.
3. Fix the implementation and rerun the same case with the same assertions. Record its result and run the surrounding suite. Refactor only while preserving that behavior. If a repair already exists, run the new regression against the earlier source in isolation where practical and label the evidence as retrospective.
4. Keep the expected outcome independent of the implementation. Do not remove assertions, skip a platform, substitute a mock for a required live test or raise a timeout just to get a pass. If a fixture or expectation is wrong, document the contradiction and have a different worker review the correction against the contract. Keep the original failure and demonstrate equivalent or stronger coverage.
5. Have a worker other than the author review test changes before publication. Report untested cases and platform limits explicitly. A passing Compose control alone cannot establish that Handy exposes a working loopback gateway while maintaining lab isolation.

## Common checks

Run these commands from the repository root. The formatting command checks without rewriting. A missing tool is a setup failure, distinct from a test failure.

```sh
git status --short --branch
git diff --check
pnpm format:check
pnpm build
pnpm test:frontend
pnpm exec playwright install --only-shell chromium
pnpm test:browser
python3 tests/compose-service.py
cargo test --manifest-path src-tauri/Cargo.toml --no-default-features --locked
pnpm test:core
pnpm test
git diff --check origin/main...HEAD
```

Run `pnpm build` before `pnpm test:browser`. The runner serves `dist/` over a temporary loopback port and discovers `tests/*-browser.cjs`. The log fixture bundles a test-only entry for the production console component. Linux CI installs the pinned Chromium headless shell with its shared libraries and archives only fixture names, exit codes and signals on failure. For a local system Chromium, set `HANDY_CHROME` to its executable path in place of installing the pinned shell.

Include new tests in the commands CI actually runs. Currently `test:frontend` names one test file. Extend the script when adding files. Use the Windows runner in [test-native.mjs](../../scripts/test-native.mjs). Keep core tests independent of a display. For timing failures, capture the first failure, replace timing guesses with a bounded condition, and cover the case in PR CI under normal suite concurrency.

## Package and integration evidence

1. Run the [Linux RPM build and extraction procedure](../packaged-mcp-smoke.md) using a fresh output directory per candidate. Derive the actual RPM filename from the build. Use `--evidence` with a temporary directory. Do not overwrite November's proof.
2. In phase 1 exercise the packaged UI and a real stdio MCP client. Repeat after the CLI lands, changes to IPC/packaging and at final acceptance. For intermediate phases run the relevant scenario in the phase checklist. Rebuild after changes to the tested code.
3. Verify the exact process counts, matching runtime and owner identities, safe retries, disconnect/reconnect, scoped release, bounded logs, secret redaction and clean tray quit/reopen. Extend the harness as new controls land. Check accessible names, keyboard navigation, pending and error states for changed desktop flows.
4. Record the tested source SHA, package and binary SHA-256, OS, commands, expected and observed results, any failures and sanitized evidence. Keep screenshots, compact snapshots and reports under a dated phase directory in `docs/evidence/` when useful. Exclude credentials, real machine paths, raw environment values, local connection files, full journals and binary packages.
5. On Linux, Windows and both Mac architectures, distinguish compilation, automated tests, package creation and actual packaged execution. Label any unrun desktop scenario explicitly. Linux main-branch CI tests an extracted RPM through both the native UI harness and the tray and no-tray fixture. Each uses its own D-Bus session and disposable profile.

## Merge and resume

- [ ] Check the real remote, working tree and branch. Fetch current `origin/main` once implementation begins. Compare the base tree and feature delta. Integrate new upstream code only when needed. Preserve existing checkpoints and unrelated edits. Never replace the branch with stale local `main`.
- [ ] Commit locally in coherent units. Verify the diff contains intended files and sanitized evidence. Reproduce and fix regressions before publishing. Preserve the first failing result and subsequent passing evidence.
- [ ] Verify the final tree using the common checks, extracted RPM, desktop, CLI, MCP and disposable connected-lab cases. Record blockers separately. Never substitute a simulated engine result for live validation. Hold the push if required local checks are failing or blocked.
- [ ] Push the feature branch and open or update its PR against `main`. State the behavior, known validation, migrations and rollback limits. Link the relevant phase and check the remote head SHA. PR CI covers Ubuntu, Windows, Intel macOS and Apple Silicon; report pending or failed checks accurately.
- [ ] Publish all validated commits in one push and one PR. Reconfirm the exact head before merging and respect repository protections. Keep later fixes together for local verification instead of opening one PR per failure.
- [ ] Update the roadmap handoff at each checkpoint. Record branch and tested SHA, cases passed/failed/unrun, evidence paths, PR, merge SHA, CI link, blocker and next unchecked item. Leave private values out. If interrupted after a push or merge, check GitHub before repeating anything.

## Recovery rules

Use fresh profiles for failure injection. For a published regression, revert through a reviewed PR if required. Before any storage upgrade, keep a recoverable copy and exercise restoration on a disposable profile. Stop Handy before switching storage versions. Preserve newer state separately and restore a matched configuration and operation store. Do not erase receipt history, replay interrupted operations or infer process control from saved identifiers.
