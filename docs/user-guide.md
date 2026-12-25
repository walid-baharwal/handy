# Handy desktop user guide

## Open Handy on Fedora

If Handy is already installed, skip this step. To install on Fedora, open a terminal in the directory containing the downloaded RPM and use its filename. For example, the 0.1.2 package for x86-64 installs with this command.

```sh
sudo dnf install ./Handy-0.1.2-1.x86_64.rpm
```

Open **Handy** from the desktop application launcher. In GNOME, open **Activities**, search for **Handy**, and select it. The RPM also installs the `handy` command, which opens the desktop app when run without arguments. For a per-user installation, use its application launcher or the installed executable's path. Add the executable to your `PATH` if you want to use the bare `handy` command from a terminal.

## Choose a run environment

| Control | What you use it for |
| --- | --- |
| **Stacks** | Define services for a project folder. Each service has a command or approved container source, plus its execution settings. |
| **Recipes** | Group services, stacks, or other recipes into repeatable launches. |
| **Run environment** | Select the lab for runs, logs, and lab-scoped bindings or resource settings. **Manage** opens the **Run environments** dialog to create a lab, inspect recorded resources, or review cleanup. |

Stacks and recipes are shared across labs. Editing a definition changes the shared definition. Switching labs changes the view and where the next action runs. Services already running in the previous lab keep running there.

For a typical development setup, define a Gateway, API, Worker, and Postgres in one stack. Create an **API development** recipe for the API and Postgres and a **Full local** recipe that also includes the Gateway and Worker. Run the API recipe in **Default** for daily work. To try a different version, create a **Branch review** lab and configure its approved worktree or image, ports, and other local requirements before running the same recipe there. Switch back to **Default** to see its original runs and logs.

## Run and manage services

1. In **Stacks**, select **Add a stack** and choose the local project folder. Review detected commands or add your own. Use **Preview project** to review and apply the definition.
2. Select the intended **Run environment**. Use **Run stack** for the project, or the **Run** control on a service row. To build a reusable launch, open **Recipes → New recipe**, select the targets, and use **Preview group** to review and apply it.
3. Use **Preview launch** on a recipe to see launch order and readiness. Use **Estimate** for capacity or open **Resources** for host measurements, managed usage, and resource settings. If a launch has a known shortage, Handy offers a chance to adjust settings or proceed.
4. Open **Bindings** or **Versions** on a service to review worktrees or images and their local settings. Follow **Local requirements** or **Review execution** when Handy prompts for recipient bindings or approval.
5. Use **Stop stack**, the recipe's stop action, or **Runtime activity → Release activation** to release a launch. If another launch in the same lab still needs a shared service, that service stays running. **Runtime activity** shows pending operations, errors, and cleanup retries in the selected lab.

Use **Recipes → Export recipe** to share definitions and **Import recipe** to preview a portable bundle. The recipient chooses and approves local paths, executable settings, and other local bindings. See the [portable recipe guide](portable/README.md).

## Read and keep logs

- Open **Console** for **All services** in the selected lab, or use **Logs** on a service row to focus on that service.
- Console opens at the newest output and follows incoming lines. Scroll up to pause following. Use **Jump to latest** to return to the live tail.
- Scroll toward the oldest loaded lines or select **Load older logs** to retrieve another page when earlier output is still retained.
- Use **Search session logs** to find text in the retained output for the selected lab and service filter. Select **Copy** to copy the matching lines currently loaded in Console, including any older pages you loaded.
- Handy retains up to **32 MiB of log entries across the current desktop session**, evicting the oldest entries first. Quit ends that in-memory session. Use **Clear lab logs** to clear the selected lab's retained entries, or copy the loaded lines first if you need them later.

## Manage agent access

Choose **Enable local automation** to let local CLI and MCP clients use the running desktop. **Automation settings** contains **Allow definition edits** and **Full agent control**. Full control grants definition editing and access to the listed desktop actions, including potentially destructive operations. Enable it only for agents you trust and turn it off when the task finishes.

Your choices stay on across restarts. **Rotate access** replaces the credential and makes agents reconnect with the same grants. **Disable access** revokes automation and clears both grants. See [agent control](agent-control.md#access) for the permission levels and action confirmation rules.

## Close or quit safely

Closing the window with **×** keeps Handy running, along with its services and any enabled automation. On Linux, closing hides Handy when a system tray is available. Use the tray's **Open Handy** item to bring it back. With no available tray, Handy asks the desktop to minimize the window. Return to it from the taskbar, desktop overview, or task switcher.

On Fedora, selecting **Handy** again from Activities search or the application launcher opens the existing window, whether it was hidden or minimized. The same Handy runtime keeps its services and connections. This works with automation off.

When you want to stop the runtime, open **Handy app → Quit Handy** inside Handy, or use **Quit Handy** in the tray menu. Handy closes the current automation connection and releases managed services across all labs before exiting. Saved automation grants remain in effect when you reopen Handy, with fresh credentials. Externally started services stay running.

If cleanup needs attention, Handy brings its window forward and shows an error. Open **Console** and **Runtime activity** in the affected lab, address the remaining activation or cleanup, then try **Quit Handy** again. If you need agents during recovery, choose **Enable local automation** to resume the paused connection with the saved grants.

Wait for Handy to exit before copying its profile or upgrading. See [backups and upgrading](../README.md#backups-and-upgrading).

## Review an interrupted run

After an unexpected exit, select the affected lab and open **Run environments → Inspect resources**. Handy checks saved claims without replaying commands. A review blocks a duplicate launch of the affected service. Agents can read the same findings with `handy labs inspect --lab LAB_ID --resources --json`.

- **Local process** — Check independently that the service and any children have stopped. Only then select **I verified … has stopped** and **Clear process review**. This clears the recorded run without sending any signal.
- **Running, stopped or missing container** — Choose **Preview cleanup**. Review every target in the lab before confirming. Handy checks the recorded daemon, container identity and mounts again. A missing container's claim clears only after its absence is verified.
- **Docker unavailable or identity changed** — Check the local Docker binding and reopen Handy. Leave unrelated containers and unverified mounts alone.
- **No confirmed container ID** — Inspect the local engine with `docker ps -a --no-trunc --filter label=io.handy.instance`. Check the service, lab and `io.handy.generation` label. A label alone cannot prove ownership. Handy retains this record. Use a separate lab with isolated resources if you need to continue.
