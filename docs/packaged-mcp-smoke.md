# Packaged UI/MCP smoke test

Passed on Linux (Fedora, x86_64) on 2026-11-01 using the executable extracted from `Handy-0.1.2-1.x86_64.rpm`, built at checkpoint `98b47bd`. This ran the packaged Tauri/WebKit desktop and a real JSON-RPC MCP client through the packaged `handy mcp` stdio bridge. It used neither the Vite server nor a second runtime.

The native UI created the project, three commands and both recipes, and enabled MCP. The harness used AT-SPI and keyboard input in an isolated Xvfb/D-Bus desktop with fresh XDG directories. A standard tray watcher supplied the desktop tray protocol for the Quit Handy check. The harness did not edit Handy configuration files or use application test hooks.

| Checkpoint | API fixture | Shared fixture | Worker fixture | Active owners |
| --- | --- | --- | --- | --- |
| UI starts UI recipe, MCP starts Agent recipe | running | running | running | UI + MCP |
| UI stops UI recipe | stopped | running | running | MCP |
| MCP releases Agent recipe | stopped | stopped | stopped | none |

Both interfaces displayed these states. Each fixture recorded exactly one process launch. Retrying the MCP start returned the same operation ID, and disconnecting/reconnecting the MCP client released neither activation. The UI release operation recorded `retained` for the shared fixture. The MCP final release stopped the remaining processes.

Log pages respected two-entry and 1,024-byte entry-payload limits, advanced their cursors and replaced the fixture's inherited secret with `[redacted]`. The application quit cleanly through its native tray menu. Reopening retained both saved recipes, changed the runtime session ID and left every service stopped.

Evidence is in [evidence/packaged-mcp](evidence/packaged-mcp): three screenshots, matching MCP snapshots and native accessibility text, bounded log pages, and the machine-readable result. Fixture paths in these files identify disposable test directories. No access token, connection-file contents or resolved secret values are included.

Package SHA-256: `c982f3593809dcedba528897bdfc2900c2bb79d1e1ababc941c156a5a2b4a2b0`.

Extracted executable SHA-256: `21cdaa253e5dfa823d997bc8534bae97e75cce539f6a1468bfc98fc78f9fb672`.

To repeat on a Linux desktop build host, install the normal Handy native build dependencies plus Python PyGObject/AT-SPI, Xvfb, xdotool, ImageMagick, D-Bus and RPM extraction tools. Build and extract the RPM, then run the harness:

```sh
pnpm tauri build --bundles rpm --ci -- --locked
mkdir -p /tmp/handy-package
rpm2cpio src-tauri/target/release/bundle/rpm/Handy-0.1.2-1.x86_64.rpm | (cd /tmp/handy-package && cpio -idmu --quiet)
dbus-run-session -- /usr/bin/python3 scripts/smoke-packaged-linux.py \
  /tmp/handy-package/usr/bin/handy --evidence /tmp/handy-smoke-evidence
```

The harness accepts `--xvfb` and `--xdotool` paths. This session used development dependencies extracted under `/tmp/handy-native-sysroot` rather than installing system packages. The harness preserves its disposable fixture directory for inspection and stops its service activations before closing the application.

This smoke test covers phase one with local command fixtures. Worktree/cloud bindings, mixed container/remote labs, isolated instances, dependency readiness and import/export remain deferred. Packaged execution on macOS and Windows was not performed.
