# Handy

Handy is a local-first desktop app for starting, stopping, and watching all the services used by your development projects.

Start with the [desktop user guide](docs/user-guide.md). It walks through opening the installed app on Fedora, creating a stack and recipe, choosing a run environment, reading logs, and quitting safely. Use the [agent guide](docs/agent-guide.md) for CLI and MCP workflows, or browse the [documentation index](docs/README.md).

Stacks define services and recipes group them into repeatable launches. Definitions are shared across run environments, also called labs. Choose a lab to scope launches, logs, and local resource settings. Multiple launches in the same lab can share a service, so releasing one launch keeps services another launch still needs.

## Development

Requirements: Node.js 22+, pnpm 10+, Rust with `rustfmt`, and the [Tauri 2 system prerequisites](https://v2.tauri.app/start/prerequisites/).

On Ubuntu/Debian, install the native packages once:

```sh
sudo apt update
sudo apt install libwebkit2gtk-4.1-dev build-essential curl wget file libxdo-dev libssl-dev libayatana-appindicator3-dev librsvg2-dev libdbus-1-dev pkg-config
```

Then run:

```sh
pnpm install
pnpm tauri dev
```

On Fedora / Red Hat style systems, install the native packages once:

```sh
sudo dnf install webkit2gtk4.1-devel gtk3-devel gcc gcc-c++ make curl wget file openssl-devel libappindicator-gtk3-devel librsvg2-devel libxdo-devel dbus-devel pkgconf-pkg-config rustfmt
```

On Arch, install the [Tauri prerequisites](https://v2.tauri.app/start/prerequisites/) with `pacman` before running the same development commands. If you installed Rust with `rustup`, run `rustup component add rustfmt` when `cargo fmt` is missing.

Checks:

```sh
pnpm build
pnpm test:frontend
pnpm test:core
pnpm test
```

`pnpm test:core` runs the shared application and local automation tests without linking the desktop UI libraries.
On Windows, `pnpm test` adds a Common Controls manifest to Cargo's test executables before running them. Tauri supplies the shipped app's manifest during its normal build.

## Linux installers

Handy can be packaged as native Linux installers and an AppImage with Tauri. Use the DEB on Debian or Ubuntu, the RPM on Fedora and compatible systems, and the AppImage on Arch or other distributions. The AppImage needs a compatible glibc and desktop libraries; it does not guarantee support for every Linux system.

Build the Linux packages and AppImage:

```sh
pnpm bundle
```

Build only a Debian package:

```sh
pnpm bundle:deb
```

Build only an RPM package:

```sh
pnpm bundle:rpm
```

The generated installers are written under `src-tauri/target/release/bundle/`, including:

- `deb/` for Debian and Ubuntu
- `rpm/` for Fedora and compatible distributions
- `appimage/` for an AppImage that works across many distributions

Install locally with:

```sh
sudo apt install ./src-tauri/target/release/bundle/deb/*.deb
sudo dnf install ./src-tauri/target/release/bundle/rpm/*.rpm
chmod +x src-tauri/target/release/bundle/appimage/*.AppImage
./src-tauri/target/release/bundle/appimage/*.AppImage
```

Run the command for your distribution. `apt` and `dnf` install the package's runtime dependencies. An AppImage can require FUSE support on your system; see the [AppImage troubleshooting guide](https://docs.appimage.org/user-guide/troubleshooting/fuse.html).

For widest Linux compatibility, build on an older supported base such as Ubuntu 22.04 or Debian 12 so the resulting binaries do not require a newer glibc than your target systems provide. This follows Tauri's Linux distribution guidance.

## GitHub releases

A `v<version>` tag builds Linux x64 DEB, RPM, and AppImage files, a Windows x64 setup EXE, and DMGs for Intel and Apple Silicon Macs. The release workflow checks package contents, installs the DEB on Ubuntu and the RPM on Fedora, extracts the AppImage on Arch, and creates a draft GitHub release with checksums. You can also run the release workflow manually from a branch to check the packages without creating a release. Check the installers on real desktops before publishing the draft.

The Windows installer may show a Microsoft SmartScreen warning because it has no code signing certificate. The macOS DMGs use ad hoc signing, so macOS may ask you to approve Handy in Privacy & Security. Follow the [Apple instructions for opening an unverified app](https://support.apple.com/guide/mac-help/open-a-mac-app-from-an-unidentified-developer-mh40616/mac). A trusted public release needs an Apple Developer certificate and notarization, and a Windows signing certificate.

For a desktop smoke test on each platform, install Handy, create a stack with a long-running command, run it, check stdout and stderr, and stop it. Use **handy ••• → Quit Handy**, then reopen Handy to check that the stack remains saved. On Linux, repeat this with the AppImage on Arch or another non-DEB/non-RPM distribution. If an RPM installation fails, capture the package manager output and use `rpm -qpR Handy*.rpm` to list dependencies.

## Storage and trust

Handy stores its definitions in `config.v2.json` under Tauri's application data directory. Legacy shell commands and reviewed local executables run with Handy's permissions. Portable imports save definitions with unresolved local settings and require desktop approval before imported process commands can run.

## Local MCP access

Select **Enable local automation** in the desktop application, then connect an agent using `handy mcp`. The command forwards to the running desktop. Select **Activity** beside the run environment to open **Runtime activity**. It shows active launches, operation progress, and errors for desktop and agent actions in the selected lab. See the [agent guide](docs/agent-guide.md) for setup and retries, and the [agent control reference](docs/agent-control.md) for permissions and command coverage.

Handy keeps the owner's automation grants across restarts. **Rotate access** replaces the credential while keeping the grants, and connected clients must reconnect. **Disable access** revokes automation and clears both **Allow definition edits** and **Full agent control**.

## Transfer a recipe

Use **Recipes → Export recipe** in the desktop or `handy recipes export --recipe ID --json`. Review the selected services, omissions and local requirements before sharing the bundle. In the recipient profile, preview the import, review the new or reused IDs, then apply. Configure local resources and review execution before starting the recipe. See the [portable format](docs/portable/README.md) and [agent guide](docs/agent-guide.md#transfer-a-portable-recipe).

## External service status

Set a command's optional status command when you want Handy to recognize a service started from another terminal or before Handy opened. Handy runs the check from the command's working directory when it starts, then every 15 seconds.

- Exit code `0` means the service is running.
- Exit code `1` means stopped. Other exits, unavailable checks and timeouts now mean unknown and block a new launch. Update older probes that return other codes for a confirmed stop.
- A normal release leaves an external service running. To stop one explicitly, review its exact status and stop commands in Default. The stop command must verify the intended instance itself.
- Quitting Handy leaves externally started services running.

Compose detection now suggests a read-only service listing. Replace older detector-generated project-wide controls before running them. See [manage a pre-existing Compose service](docs/agent-control.md#manage-a-pre-existing-compose-service) for a scoped Linux example.

Handy keeps direct child-process tracking for commands without a status command. Process-name matching is not used because unrelated programs can share the same executable or command line.

## Next slices

See the [development plan](docs/DEVELOPMENT_PLAN.md) for acceptance evidence and open work. Installer signing and update distribution are separate release tasks.

## License

MIT

## Current isolation limits

Handy verifies the owner of a scoped TCP or local HTTP listener using Linux process information. Scoped listener readiness fails closed on macOS and Windows; UDP dependency-port propagation is unavailable until it can be verified. Approved remote endpoints are observations, not managed services.

Cleanup removes only resources Handy can identify and verify as its own. Docker volumes and project-wide objects without exact supported identity are retained. Typed Compose sources support a constrained, self-contained subset; unsupported options are rejected. The full mixed-source, real-engine and packaged portable-rebind workflow has not yet been verified end to end.

## Backups and upgrading

On Fedora, Handy normally stores its profile at `$XDG_DATA_HOME/app.handy.desktop`, or `~/.local/share/app.handy.desktop` when `XDG_DATA_HOME` is unset. Quit from **handy ••• → Quit Handy** before backing up. Once Handy has exited, copy the profile as described below so configuration, receipt database, migration marker and backups stay together.

Exclude `ipc/connection.json` from backups and restores. It holds the live session credential. The separate `ipc/access.v1.json` stores the owner's automation choices. Restoring it can enable automation and its saved grants the next time Handy starts. To restore with automation off, leave that file out of the restored profile before the first launch. You can also choose **Disable access** before backing up.

When opening a legacy profile, Handy imports `operations.v1.json` receipts into a local SQLite database and keeps `operations.v1.backup.json` as a private copy. It replaces the old journal with a migration marker. Keep the marker and its matching database together. If migration is interrupted, reopen Handy and retain the profile files for recovery. If Handy reports a missing or mismatched database, restore a complete matching profile backup.

For rollback, quit Handy and preserve a separate copy of the newer profile. Restore the complete pre-upgrade profile before running an older binary. Use receipts from the restored profile to verify any pending actions before retrying them. Receipt history grows on disk and is kept separately from the bounded session logs.
