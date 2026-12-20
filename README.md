# Handy

Handy is a local-first desktop app for starting, stopping, and watching all the services used by your development projects.

This first implementation includes:

- Projects with any shell command and a relative working directory
- Detection of `package.json` scripts and standard Docker Compose files
- Reusable nested groups with cycle validation and deduplicated commands
- Project, group, and individual Run/Stop controls
- Shared-service ownership: stopping one group keeps commands needed by another active group
- Per-command and merged live logs with smart scroll following and a 32 MiB session limit
- Optional status commands that detect services started or stopped outside Handy
- Versioned JSON configuration with an automatic backup and a local SQLite receipt history; no cloud service
- Linux, macOS, and Windows process-tree termination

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
cargo test --manifest-path src-tauri/Cargo.toml --no-default-features
pnpm test
```

The `--no-default-features` test runs the portable configuration and graph tests without linking the OS desktop libraries.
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

For a desktop smoke test on each platform, install Handy, add a project with a long-running command, run it, check stdout and stderr, stop it, quit from the tray, and reopen Handy to check that the project remains saved. On Linux, repeat this with the AppImage on Arch or another non-DEB/non-RPM distribution. If installation fails, capture the package manager output; for an RPM, `rpm -qpR Handy*.rpm` lists its dependencies.

## Storage and trust

Handy stores its definitions in `config.v2.json` under Tauri's application data directory. Legacy shell commands and reviewed local executables run with Handy's permissions. Portable imports save definitions with unresolved local settings and require desktop approval before imported process commands can run.

## Local MCP access

Enable MCP in the desktop application, then connect an agent using `handy mcp`. The command forwards to the running desktop's shared runtime and returns a clear error when Handy is unavailable. The UI shows active acquisitions, operation progress and errors for both desktop and agent actions. See [MCP phase one](docs/mcp-phase-one.md) for connection settings, retry and ownership behavior, bounded logs and the shared-service demonstration.

Run `pnpm test:core` to verify the shared application layer and real local MCP connections without GTK/WebKit or other desktop libraries. The existing configuration schema and backup behavior are preserved.

## Transfer a recipe

Use **Export portable recipe** in the desktop or `handy recipes export --recipe ID --json`. Review the selected services, omissions and local requirements before sharing the bundle. In the recipient profile, preview the import, review the new or reused IDs, then apply. Configure local resources and review the execution settings before starting the recipe. The [portable format](docs/portable/README.md) and [agent guide](docs/agent-guide.md#transfer-a-portable-recipe) cover the desktop and automation workflows.

## External service status

Set a command's optional status command when you want Handy to recognize a service started from another terminal or before Handy opened. Handy runs the check from the command's working directory when it starts, then every 15 seconds.

- Exit code `0` means the service is running.
- Any other exit code means the service is stopped.
- Handy stops a service it detected outside the app only when you configure a stop command.
- Quitting Handy leaves externally started services running.

Docker Compose suggestions include status and stop commands. Handy treats the Compose command as running while at least one container reports a running state.

Handy keeps direct child-process tracking for commands without a status command. Process-name matching is not used because unrelated programs can share the same executable or command line.

## Next slices

See the [development plan](docs/DEVELOPMENT_PLAN.md) for acceptance evidence and open work. Installer signing and update distribution are separate release tasks.

## License

MIT

## Current isolation limits

Handy verifies the owner of a scoped TCP or local HTTP listener using Linux process information. Scoped listener readiness fails closed on macOS and Windows; UDP dependency-port propagation is unavailable until it can be verified. Approved remote endpoints are observations, not managed services.

Cleanup removes only resources Handy can identify and verify as its own. Docker volumes and project-wide objects without exact supported identity are retained. Typed Compose sources support a constrained, self-contained subset; unsupported options are rejected. The full mixed-source, real-engine and packaged portable-rebind workflow has not yet been verified end to end.

## Backups and upgrading

On Fedora, Handy normally stores its profile at `$XDG_DATA_HOME/app.handy.desktop`, or `~/.local/share/app.handy.desktop` when `XDG_DATA_HOME` is unset. Quit Handy from the tray before backing up; copy the entire profile directory so configuration, receipt database, migration marker and backups remain together. Do not copy a live SQLite database by itself.

On first launch this version imports legacy `operations.v1.json` receipts into a local SQLite database and keeps `operations.v1.backup.json` as a private copy. It replaces the old journal with a migration marker; keep that marker and its matching database together. If migration is interrupted, reopen Handy and retain the profile files for recovery. If Handy reports a missing or mismatched database, restore a complete matching profile backup rather than deleting the marker or receipt history.

For rollback, quit Handy and preserve a separate copy of the newer profile. Restore the complete pre-upgrade profile before running an older binary. Changes and retry receipts created after that backup will not be present in the restored profile; do not replay operations based on stale history. Receipt history grows on disk and is not automatically evicted.
