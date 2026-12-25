# Handy desktop user guide

## Open Handy on Fedora

If Handy is already installed, skip this step. To install on Fedora, open a terminal in the directory containing the downloaded RPM and use its filename. For example, the 0.1.2 package for x86-64 installs with this command.

```sh
sudo dnf install ./Handy-0.1.2-1.x86_64.rpm
```

Open **Handy** from the desktop application launcher. In GNOME, open **Activities**, search for **Handy**, and select it. The RPM also installs the `handy` command, which opens the desktop app when run without arguments. For a per-user installation, use its application launcher or the installed executable's path. Add the executable to your `PATH` if you want to use the bare `handy` command from a terminal.

## Find your way around

The top bar holds **Stacks**, **Recipes**, **Console**, **Resources** and automation controls. Select the **handy •••** logo at the top left to open the **Handy app** menu, check the version or quit. The row below shows the selected **Run environment**, running services, issues and **Activity**. Open **Activity** for the **Runtime activity** panel with individual launches, progress, errors and cleanup retries.

Use **Tab** and **Shift+Tab** to move between controls. **Enter** opens the focused menu or activates a button. **Space** changes a focused switch or checkbox. In a dropdown, use the arrow keys or type the start of a name. **Escape** dismisses the open list first. Press it again to close the surrounding dialog. If prompted about unsaved changes, choose **Keep editing** or **Discard changes**.

## Choose a run environment

| Control | What you use it for |
| --- | --- |
| **Stacks** | Define services for a project folder. Each service has a command or approved container source, plus its execution settings. |
| **Recipes** | Group services, stacks, or other recipes into repeatable launches. |
| **Run environment** | Select the lab for runs, logs, and lab-scoped bindings or resource settings. **Manage** opens the **Run environments** dialog to create a lab, inspect recorded resources, or review cleanup. |

To create a lab, choose **Manage**, enter a **New lab name** and select **Create lab**.

Stacks and recipes are shared across labs. Editing a definition changes the shared definition. Switching labs changes the view and where the next action runs. Services already running in the previous lab keep running there.

For a typical development setup, define a Gateway, API, Worker, and Postgres in one stack. Create an **API development** recipe for the API and Postgres and a **Full local** recipe that also includes the Gateway and Worker. Run the API recipe in **Default** for daily work. To try a different version, create a **Branch review** lab and configure its approved worktree or image, ports, and other local requirements before running the same recipe there. Switch back to **Default** to see its original runs and logs.

## Run and manage services

1. In **Stacks**, search for an existing service before adding another. Select **Add a stack**, choose a folder and review the detected commands. Use **Preview stack**, check the changes and choose **Apply changes**.
2. For a repeatable launch, open **Recipes → New recipe**. Choose the targets, select **Preview recipe**, check the targets and choose **Apply changes**. Saving a definition does not start it.
3. Check **Run environment**. Use **Run** on one service or recipe, or **Run stack** for a complete stack. To see the dependency order first, use **More → Preview launch** on the recipe row.
4. Use **Logs** to inspect a service. **Back to service** returns to its row and your filters.
5. Choose **Stop**, **Stop stack** or **Release** as shown on the row. To release one specific launch, open **Activity → Release activation** for that entry. Review the lab, owner and services before confirming. Another launch in the same lab can keep shared services running.

**Filters only change what you see.** Search by name or ID, filter by stack, health or ownership, and choose **Reset** to clear the filters. Large recipes start collapsed. Expand one with the arrow beside its name or search for a member. **Run all** and **Stop all** show the full target count even when some services are hidden.

### Configure a service or share a recipe

- On a service row, select **More** to inspect its source, dependencies, limits, owners and recent failure. Use **Bindings**, **Versions** or **Readiness** there. Resolve any **Local requirements** or **Review execution** prompt before launch.
- To replace a running, verified Handy-managed container, open **More → Versions**, find a selectable candidate and choose **Preview switch**. Check the lab, image identity, connectivity and readiness policy before **Switch version**. If a previous image is available, **Preview restore → Restore previous image** switches the image back. Database contents stay as they are.
- On a stack or recipe row, choose **More → Configure** to edit the shared definition. Choose **More → Export recipe** on a recipe and use **Import recipe** in the receiving profile. The recipient reviews and approves local bindings before running. See the [portable recipe guide](portable/README.md).

### Check resource capacity

Choose **More → Estimate** on a row or open **Resources → Estimate a launch**. **Host availability** shows what the machine can currently offer. **Storage** lets you inspect disk usage. In **Service resources**, filter by name and choose **Edit resources** to stage changes. **Preview batch** includes all staged changes, even those hidden by the service filter. Check the full list before **Apply batch** or use **Discard batch** to start over.

## Read and keep logs

- Open **Console** for **All services** in the selected lab, or use **Logs** on a service row to focus on that service.
- Console opens at the newest output and follows incoming lines. Scroll up to pause following. Use **Jump to latest** to return to the live tail.
- Scroll toward the oldest loaded lines or select **Load older logs** to retrieve another page when earlier output is still retained.
- Use **Search session logs** to find text in the retained output for the selected lab and service filter. Select **Copy** to copy the matching lines currently loaded in Console, including any older pages you loaded.
- Handy retains up to **32 MiB of log entries across the current desktop session**, evicting the oldest entries first. Quit ends that in-memory session. Copy any loaded lines you need first. **Clear lab logs → Clear all logs** removes retained entries for every service in the named lab, including lines hidden by filters.

## Manage agent access

In the top bar, choose **Enable local automation** to let local CLI and MCP clients use the running desktop. **Automation settings** contains **Allow definition edits** and **Full agent control**. Full control applies to every connected agent. It includes definition edits, running commands, approving execution and applying reviewed cleanup. Enable it only for agents you trust and turn it off when the task finishes.

These settings start off in a new profile. Your choices persist across restarts. Turning off **Full agent control** restores your previous **Allow definition edits** choice. **Rotate access** replaces the credential and makes agents reconnect with the same grants. **Disable access** revokes automation and clears both grants. See [agent control](agent-control.md#access) for the permission levels and action confirmation rules.

## Close or quit safely

Closing the window with **×** keeps Handy running, along with its services and any enabled automation. On Linux, closing hides Handy when a system tray is available. Use the tray's **Open Handy** item to bring it back. With no available tray, Handy asks the desktop to minimize the window. Return to it from the taskbar, desktop overview, or task switcher.

On Fedora, selecting **Handy** again from Activities search or the application launcher opens the existing window, whether it was hidden or minimized. The same Handy runtime keeps its services and connections. This works with automation off.

When you want to stop the runtime, select the **handy •••** logo and choose **Quit Handy**, or use **Quit Handy** in the tray menu. Handy closes the current automation connection and releases managed services across all labs before exiting. Saved automation grants remain in effect when you reopen Handy, with fresh credentials. Externally started services stay running.

If cleanup needs attention, Handy brings its window forward and shows an error. Open **Console** and **Activity** in the affected lab, address the remaining activation or cleanup, then try **Quit Handy** again. If you need agents during recovery, choose **Enable local automation** to resume the paused connection with the saved grants.

Wait for Handy to exit before copying its profile or upgrading. See [backups and upgrading](../README.md#backups-and-upgrading).

## Review an interrupted run

After an unexpected exit, select the affected lab and choose **Manage → Inspect resources**. Handy checks saved claims without replaying commands. A review blocks a duplicate launch of the affected service. Agents can read the same findings with `handy labs inspect --lab LAB_ID --resources --json`.

- **Local process** — Check independently that the service and any children have stopped. Only then select **I verified … has stopped** and **Clear process review**. This clears the recorded run without sending any signal.
- **Running, stopped or missing container** — Choose **Preview cleanup**. Review every target in the lab before confirming. Handy checks the recorded daemon, container identity and mounts again. A missing container's claim clears only after its absence is verified.
- **Docker unavailable or identity changed** — Check the local Docker binding and reopen Handy. Leave unrelated containers and unverified mounts alone.
- **No confirmed container ID** — Inspect the local engine with `docker ps -a --no-trunc --filter label=io.handy.instance`. Check the service, lab and `io.handy.generation` label. A label alone cannot prove ownership. Handy retains this record. Use a separate lab with isolated resources if you need to continue.
