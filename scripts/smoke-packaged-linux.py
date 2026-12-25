#!/usr/bin/python3
"""Drive an extracted Handy Linux package through native AT-SPI and its stdio MCP bridge.

Run inside dbus-run-session. Requires PyGObject/AT-SPI, Xvfb, xdotool and ImageMagick.
No test hooks, configuration-file edits, Vite server or alternative runtime are used.
"""

import argparse
import definition_scenario
import agent_scenario
import workspace_scenario
import hashlib
import json
import os
from pathlib import Path
import selectors
import shlex
import shutil
import subprocess
import tempfile
import time
import uuid

import gi

gi.require_version("Atspi", "2.0")
from gi.repository import Atspi, Gio, GLib


# AT-SPI 2.44 calls role 43 PUSH_BUTTON. Newer versions also expose BUTTON.
BUTTON_ROLE = getattr(Atspi.Role, "BUTTON", None)
if BUTTON_ROLE is None:
    BUTTON_ROLE = Atspi.Role.PUSH_BUTTON


def wait_for(description, check, seconds=25):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        while GLib.MainContext.default().pending():
            GLib.MainContext.default().iteration(False)
        result = check()
        if result:
            return result
        time.sleep(0.15)
    raise AssertionError("Timed out: " + description)


def descendants(node, depth=0):
    if node is None or depth > 35:
        return
    yield node
    try:
        for index in range(node.get_child_count()):
            yield from descendants(node.get_child_at_index(index), depth + 1)
    except GLib.Error:
        return


def packaged_application(desktop, pid):
    for node in descendants(desktop):
        try:
            if (node.get_role() == Atspi.Role.APPLICATION and node.get_name() == "handy"
                    and node.get_process_id() == pid):
                return node
        except GLib.Error:
            continue
    return None


def text(node):
    parts = []
    for child in descendants(node):
        try:
            name = child.get_name()
            if name:
                parts.append(name)
            if "Text" in child.get_interfaces():
                parts.append(Atspi.Text.get_text(child, 0, -1))
        except GLib.Error:
            pass
    return "\n".join(parts)


class NativeUI:
    def __init__(self, app, xdotool):
        self.app = app
        self.xdotool = xdotool

    def find(self, role, label, scope=None, exact=True):
        for node in descendants(scope or self.app):
            try:
                if ((role is None or node.get_role() == role)
                        and (node.get_name() == label if exact else label in node.get_name())):
                    return node
            except GLib.Error:
                continue
        return None

    def click(self, label, scope=None, role=BUTTON_ROLE, exact=True, pointer=False):
        node = wait_for(label, lambda: self.find(role, label, scope, exact))
        component = node.get_component_iface()
        component.scroll_to(Atspi.ScrollType.ANYWHERE)
        if pointer:
            bounds = component.get_extents(Atspi.CoordType.SCREEN)
            assert bounds.width > 0 and bounds.height > 0, "No visible bounds for " + label
            subprocess.run([str(self.xdotool), "mousemove", "--sync",
                            str(bounds.x + bounds.width // 2), str(bounds.y + bounds.height // 2),
                            "click", "1"], check=True, timeout=10)
        else:
            assert node.get_action_iface().do_action(0), "Could not activate " + label
        time.sleep(0.15)

    def fill(self, label, value, index=0, exact=True):
        def find_entry():
            entries = []
            for node in descendants(self.app):
                try:
                    name = node.get_name() or ""
                    matches = name == label if exact else label in name
                    if not matches:
                        continue
                    if ("EditableText" in node.get_interfaces()
                            or (node.get_role() in (Atspi.Role.ENTRY, Atspi.Role.TEXT, Atspi.Role.EMBEDDED)
                                and node.get_state_set().contains(Atspi.StateType.EDITABLE))):
                        entries.append(node)
                except GLib.Error:
                    continue
            return entries[index] if len(entries) > index else None
        entry = wait_for(label, find_entry)
        entry.get_component_iface().scroll_to(Atspi.ScrollType.ANYWHERE)
        assert entry.get_component_iface().grab_focus(), "Could not focus " + label
        time.sleep(0.1)
        env = os.environ.copy()
        env["LD_LIBRARY_PATH"] = str(self.xdotool.parent.parent / "lib64")
        subprocess.run([str(self.xdotool), "key", "--clearmodifiers", "ctrl+a"], env=env, check=True)
        subprocess.run([str(self.xdotool), "type", "--clearmodifiers", "--delay", "0", "--", value], env=env, check=True)
        wait_for("entered " + label, lambda: Atspi.Text.get_text(entry, 0, -1) == value)

    def recipe_controls(self, recipe_name, button):
        for node in descendants(self.app):
            try:
                if node.get_role() != Atspi.Role.TABLE:
                    continue
                table = node.get_table_iface()
                if table is None or table.get_n_columns() != 5:
                    continue
                for row in range(table.get_n_rows()):
                    header = table.get_accessible_at(row, 0)
                    if recipe_name not in text(header).splitlines():
                        continue
                    controls = table.get_accessible_at(row, 4)
                    if controls is not None and self.find(BUTTON_ROLE, button, controls):
                        return controls
            except GLib.Error:
                continue
        return None

    def console_service_state(self, service, state):
        services = self.find(None, "Services with session output")
        if services is None:
            # Some WebKit versions omit the named aside from the accessibility tree.
            for node in descendants(self.app):
                try:
                    if (node.get_role() in (BUTTON_ROLE, Atspi.Role.TOGGLE_BUTTON)
                            and "Action" in node.get_interfaces()
                            and any(line == "all services" or line.startswith("all services ")
                                    for line in normalized_labels(node))):
                        services = node.get_parent()
                        break
                except GLib.Error:
                    continue
        if services is None:
            return None
        service = service.casefold()
        state = f"{state.casefold()} ·"
        for node in descendants(services):
            try:
                if (node.get_role() not in (BUTTON_ROLE, Atspi.Role.TOGGLE_BUTTON)
                        or "Action" not in node.get_interfaces()):
                    continue
                labels = normalized_labels(node)
                if (any(label.startswith(f"{service} {state}") for label in labels)
                        or (service in labels and any(label.startswith(state) for label in labels))):
                    return node
            except GLib.Error:
                continue
        return None


def normalized_labels(node):
    return {" ".join(line.split()).casefold() for line in text(node).splitlines()}


def record_stack_editor_controls(application, evidence):
    labels = {"Add a stack", "Preview stack", "Stack folder", "Stack name",
              "Command name", "Start executable", "Start arguments as a JSON array",
              "New recipe", "Recipe name", "Add targets", "Preview recipe",
              "Console", "Services with session output", "Session log output"}
    console_labels = ("All services", "API fixture", "Shared fixture", "Worker fixture")
    found = []
    for node in descendants(application):
        try:
            name = node.get_name()
            label = name if name in labels else next(
                (known for known in console_labels
                 if name == known or (name and name.startswith(known + " "))), None)
            if label is not None:
                interfaces = node.get_interfaces()
                found.append({"label": label, "role": int(node.get_role()),
                              "roleName": node.get_role_name(), "text": "Text" in interfaces,
                              "action": "Action" in interfaces,
                              "editableText": "EditableText" in interfaces,
                              "editable": node.get_state_set().contains(Atspi.StateType.EDITABLE)})
            if len(found) == 20:
                break
        except GLib.Error:
            continue
    (evidence / "stack-editor-controls.json").write_text(json.dumps(found, indent=2) + "\n")


class McpClient:
    def __init__(self, binary, connection, log):
        self.process = subprocess.Popen([str(binary), "mcp", "--connection", str(connection)],
                                        stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                        stderr=log, text=True, bufsize=1)
        self.selector = selectors.DefaultSelector()
        self.selector.register(self.process.stdout, selectors.EVENT_READ)
        self.next_id = 0
        initialized = self.rpc("initialize", {"protocolVersion": "2025-06-18", "capabilities": {},
                                              "clientInfo": {"name": "handy-packaged-smoke", "version": "1"}})
        assert initialized["serverInfo"]["name"] == "handy"
        self.send({"jsonrpc": "2.0", "method": "notifications/initialized"})

    def send(self, message):
        self.process.stdin.write(json.dumps(message) + "\n")
        self.process.stdin.flush()

    def rpc(self, method, params):
        self.next_id += 1
        request_id = self.next_id
        self.send({"jsonrpc": "2.0", "id": request_id, "method": method, "params": params})
        deadline = time.monotonic() + 20
        while time.monotonic() < deadline:
            if not self.selector.select(max(0, deadline - time.monotonic())):
                break
            line = self.process.stdout.readline()
            assert line, "Packaged MCP bridge closed unexpectedly"
            message = json.loads(line)
            if message.get("id") == request_id:
                assert "error" not in message, message
                return message["result"]
        raise AssertionError("MCP response timed out: " + method)

    def tool(self, name, arguments=None):
        result = self.rpc("tools/call", {"name": name, "arguments": arguments or {}})
        assert not result.get("isError"), result
        return result["structuredContent"]

    def operation(self, receipt):
        def terminal():
            operation = self.tool("handy_operation", {"id": receipt["id"]})
            return operation if operation["state"] not in ["queued", "running"] else None
        result = wait_for("operation " + receipt["id"], terminal)
        assert result["state"] == "succeeded", result
        return result

    def close(self):
        self.process.terminate()
        self.process.wait(timeout=10)
        self.selector.close()


class TrayHost:
    """Provide the standard tray watcher in the isolated test desktop."""
    def __init__(self):
        self.connection = Gio.bus_get_sync(Gio.BusType.SESSION, None)
        self.items = []
        interface = Gio.DBusNodeInfo.new_for_xml("""
            <node><interface name="org.kde.StatusNotifierWatcher">
              <method name="RegisterStatusNotifierItem"><arg type="s" direction="in"/></method>
              <method name="RegisterStatusNotifierHost"><arg type="s" direction="in"/></method>
              <property name="RegisteredStatusNotifierItems" type="as" access="read"/>
              <property name="IsStatusNotifierHostRegistered" type="b" access="read"/>
              <property name="ProtocolVersion" type="i" access="read"/>
              <signal name="StatusNotifierItemRegistered"><arg type="s"/></signal>
            </interface></node>""").interfaces[0]
        self.registration = self.connection.register_object("/StatusNotifierWatcher", interface, self.method, self.property, None)
        self.connection.call_sync("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "RequestName",
                                  GLib.Variant("(su)", ("org.kde.StatusNotifierWatcher", 0)), None,
                                  Gio.DBusCallFlags.NONE, 3000, None)

    def method(self, connection, sender, path, interface, method, parameters, invocation):
        if method == "RegisterStatusNotifierItem":
            service = parameters.unpack()[0]
            self.items.append((sender, service) if service.startswith("/") else (service, "/StatusNotifierItem"))
        invocation.return_value(GLib.Variant("()", ()))

    def property(self, connection, sender, path, interface, name):
        return {"RegisteredStatusNotifierItems": GLib.Variant("as", [service + path for service, path in self.items]),
                "IsStatusNotifierHostRegistered": GLib.Variant("b", True),
                "ProtocolVersion": GLib.Variant("i", 0)}[name]

    def quit(self):
        service, path = wait_for("native tray registration", lambda: self.items[-1] if self.items else None)
        menu = self.connection.call_sync(service, path, "org.freedesktop.DBus.Properties", "Get",
                                        GLib.Variant("(ss)", ("org.kde.StatusNotifierItem", "Menu")), None,
                                        Gio.DBusCallFlags.NONE, 3000, None).unpack()[0]
        layout = self.connection.call_sync(service, menu, "com.canonical.dbusmenu", "GetLayout",
                                          GLib.Variant("(iias)", (0, -1, ["label"])), None,
                                          Gio.DBusCallFlags.NONE, 3000, None).unpack()[1]
        def find_quit(item):
            if hasattr(item, "unpack"):
                item = item.unpack()
            item_id, properties, children = item
            if properties.get("label") == "Quit Handy":
                return item_id
            for child in children:
                found = find_quit(child)
                if found is not None:
                    return found
            return None
        item_id = find_quit(layout)
        assert item_id is not None, "Native tray has no Quit Handy item"
        self.connection.call_sync(service, menu, "com.canonical.dbusmenu", "Event",
                                  GLib.Variant("(isvu)", (item_id, "clicked", GLib.Variant("s", ""), 0)),
                                  None, Gio.DBusCallFlags.NONE, 3000, None)
        self.items.clear()


def run(args):
    evidence = args.evidence.resolve()
    evidence.mkdir(parents=True, exist_ok=True)
    root = Path(tempfile.mkdtemp(prefix="handy-smoke-"))
    (root / "run").mkdir(mode=0o700)
    lab = root / "lab"
    lab.mkdir()
    native_log = (evidence / "native.log").open("w")
    processes = []
    client = None
    app = None
    connection_file = root / "data/app.handy.desktop/ipc/connection.json"
    secret = "handy-smoke-secret-" + uuid.uuid4().hex
    report = {"binarySha256": hashlib.sha256(args.binary.read_bytes()).hexdigest(), "checks": []}
    try:
        xvfb = subprocess.Popen([str(args.xvfb), "-displayfd", "1", "-screen", "0", "1440x1000x24", "-nolisten", "tcp"],
                                stdout=subprocess.PIPE, stderr=native_log, text=True)
        processes.append(xvfb)
        display = xvfb.stdout.readline().strip()
        assert display, "Xvfb failed to open a display"
        os.environ.update(DISPLAY=":" + display, XDG_RUNTIME_DIR=str(root / "run"),
                          XDG_DATA_HOME=str(root / "data"), XDG_CONFIG_HOME=str(root / "config"),
                          XDG_CACHE_HOME=str(root / "cache"), GDK_BACKEND="x11", NO_AT_BRIDGE="0",
                          GTK_MODULES="atk-bridge", SHELL="/bin/sh", LIBGL_ALWAYS_SOFTWARE="1", HANDY_SMOKE_SECRET=secret)
        os.environ.pop("WAYLAND_DISPLAY", None)
        subprocess.run(["dbus-update-activation-environment", "DISPLAY", "XDG_RUNTIME_DIR", "GDK_BACKEND"],
                       check=True, timeout=10)
        for executable, options in [("/usr/libexec/at-spi-bus-launcher", ["--launch-immediately"]),
                                    ("/usr/libexec/at-spi2-registryd", [])]:
            processes.append(subprocess.Popen([executable] + options, stdout=native_log, stderr=native_log))
            time.sleep(0.3)
        tray = TrayHost()
        desktop = Atspi.get_desktop(0)
        startup = time.monotonic()
        app = subprocess.Popen([str(args.binary)], stdout=native_log, stderr=native_log)
        application = wait_for("packaged desktop", lambda: packaged_application(desktop, app.pid))
        ui = NativeUI(application, args.xdotool)
        wait_for("initial stack action", lambda: ui.find(BUTTON_ROLE, "Add a stack"))
        report["freshProfileMs"] = round(1000 * (time.monotonic() - startup))
        ui.click("Enable local automation")
        wait_for("MCP enabled through UI", connection_file.exists)
        client = McpClient(args.binary, connection_file, native_log)
        tools = {tool["name"]: tool for tool in client.rpc("tools/list", {})["tools"]}
        required_tools = {"handy_snapshot", "handy_start", "handy_stop", "handy_operation",
                          "handy_logs", "handy_list_activations", "handy_list_operations"}
        assert required_tools <= tools.keys(), required_tools - tools.keys()
        for name in required_tools:
            assert tools[name]["inputSchema"]["type"] == "object", tools[name]

        # Create all definitions through the packaged UI; MCP never writes configuration files.
        service = lab / "service.py"
        service.write_text("import json, os, pathlib, sys, time\n"
                           "name = sys.argv[1]\n"
                           "with pathlib.Path(name + '.starts').open('a') as f: f.write(json.dumps({'pid': os.getpid()}) + chr(10))\n"
                           "print(name + ' ready', flush=True)\n"
                           "print(os.environ['HANDY_SMOKE_SECRET'], flush=True)\n"
                           "while True: time.sleep(1)\n")
        # Exercise the editor at the application's minimum supported window size.
        window_id = wait_for("Handy X11 window", lambda: next(iter(subprocess.run(
            [str(args.xdotool), "search", "--onlyvisible", "--name", "^Handy$"],
            capture_output=True, text=True, timeout=10).stdout.split()), None))
        subprocess.run([str(args.xdotool), "windowsize", window_id, "880", "600"],
                       check=True, timeout=10)
        def minimum_geometry():
            geometry = subprocess.run([str(args.xdotool), "getwindowgeometry", "--shell", window_id],
                                      capture_output=True, text=True, check=True, timeout=10).stdout
            return {"WIDTH=880", "HEIGHT=600"} <= set(geometry.splitlines())
        wait_for("880×600 window", minimum_geometry)
        ui.click("Add a stack", pointer=True)
        wait_for("project editor", lambda: ui.find(BUTTON_ROLE, "Preview stack"))
        ui.fill("Stack folder", str(lab))
        ui.fill("Stack name", "Packaged smoke lab")
        services = ["API fixture", "Shared fixture", "Worker fixture"]
        for index, name in enumerate(services):
            ui.click("＋ Add manually")
            ui.fill("Command name", name, index=index)
            ui.fill("Start executable", "/usr/bin/python3", index=index)
            ui.fill("Start arguments as a JSON array", json.dumps(["-u", str(service), str(index)]), index=index)
        (evidence / "project-editor.txt").write_text(text(application))
        ui.click("Preview stack")
        ui.click("Apply changes")
        wait_for("saved project", lambda: len(client.tool("handy_snapshot")["config"]["commands"]) == 3)
        report["checks"].append("Project editor preview and apply worked at 880×600")
        subprocess.run([str(args.xdotool), "windowsize", window_id, "1180", "760"],
                       check=True, timeout=10)
        initial = client.tool("handy_snapshot")
        first_service = next(iter(initial["config"]["commands"].values()))["id"]
        cli, change = definition_scenario.exercise(args.binary, connection_file, first_service,
                                                    lab / "0.starts", ui, application, text, wait_for)
        ui.click("Automation settings", role=Atspi.Role.UNKNOWN)
        ui.click("Allow definition edits", role=Atspi.Role.TOGGLE_BUTTON)
        wait_for("definition edits enabled", lambda: ui.find(Atspi.Role.TOGGLE_BUTTON, "Allow definition edits").get_state_set().contains(Atspi.StateType.CHECKED))
        ui.click("02 Recipes")
        ui.click("New recipe")
        ui.fill("Recipe name", "Unsaved desktop draft")
        definition_scenario.apply_and_check(cli, change, lab / "0.starts", ui, application, text,
                                            wait_for, "Unsaved desktop draft", button_role=BUTTON_ROLE)
        report["checks"].append("CLI authorization, competing previews and exact retry preserved stale desktop draft without execution")
        ui.click("Cancel")
        ui.click("Discard changes")
        for name, selections in [("UI recipe", services[:2]), ("Agent recipe", services[1:])]:
            ui.click("New recipe")
            ui.fill("Recipe name", name)
            for selection in selections:
                checkbox = wait_for("target " + selection, lambda: ui.find(Atspi.Role.CHECK_BOX, selection, exact=False))
                checkbox.get_action_iface().do_action(0)
            ui.click("Preview recipe")
            ui.click("Apply changes")
            wait_for("saved " + name, lambda: any(g["name"] == name for g in client.tool("handy_snapshot")["config"]["groups"].values()))
            wait_for("desktop saved " + name, lambda: ui.recipe_controls(name, "Run"))
        snapshot = client.tool("handy_snapshot")
        groups = {group["name"]: group["id"] for group in snapshot["config"]["groups"].values()}
        ids = {command["name"]: command["id"] for command in snapshot["config"]["commands"].values()}
        assert not snapshot["activations"], "Definition creation executed services"
        report["checks"].append("UI-created project and both recipes appeared immediately in MCP without executing")

        def states():
            snapshot = client.tool("handy_snapshot")
            return snapshot, {entry["commandId"]: entry["status"] for entry in snapshot["runtime"]}

        def assert_states(expected):
            def match():
                snapshot, statuses = states()
                return snapshot if all(statuses[ids[name]] == state for name, state in expected.items()) else None
            return wait_for("runtime " + repr(expected), match)

        scope = wait_for("UI recipe controls", lambda: ui.recipe_controls("UI recipe", "Run"))
        ui.click("Run", scope)
        assert_states({services[0]: "running", services[1]: "running", services[2]: "stopped"})
        target = {"kind": "group", "id": groups["UI recipe"]}
        wait_for("active desktop UI recipe", lambda: [
            owner["target"] for owner in client.tool("handy_snapshot")["activations"]
            if owner["state"] == "active"
        ] == [target])
        arguments = {"requestId": str(uuid.uuid4()), "expectedSessionId": snapshot["sessionId"],
                     "target": {"kind": "group", "id": groups["Agent recipe"]}}
        agent = client.tool("handy_start", arguments)
        client.operation(agent)
        assert client.tool("handy_start", arguments)["id"] == agent["id"]

        def checkpoint(name, expected):
            snapshot = assert_states(expected)
            ui.click("03 Console", exact=False)
            for service_name, state in expected.items():
                wait_for("UI service " + service_name + " " + state,
                         lambda service_name=service_name, state=state: ui.console_service_state(service_name, state))
            ui_text = text(application)
            assert secret not in ui_text
            (evidence / (name + ".json")).write_text(json.dumps(snapshot, indent=2) + "\n")
            (evidence / (name + "-ui.txt")).write_text(ui_text + "\n")
            subprocess.run((["magick", "import"] if shutil.which("magick") else ["import"]) + ["-display", os.environ["DISPLAY"], "-window", "root", str(evidence / (name + ".png"))],
                           check=True, stderr=native_log)
            return snapshot

        def cli(*arguments, expected=0):
            result = subprocess.run([str(args.binary), "--connection", str(connection_file), *arguments, "--json"],
                                    capture_output=True, text=True, timeout=45)
            assert result.returncode == expected, (arguments, result.returncode, result.stderr, result.stdout)
            envelope = json.loads(result.stdout)
            assert envelope["ok"] == (expected == 0), envelope
            return envelope

        # A standalone bundle is the only file supplied to the recipient runtime.
        exported = cli("recipes", "export", "--recipe", groups["Agent recipe"])["data"]
        bundle = exported["bundle"]
        bundle_text = json.dumps(bundle, separators=(",", ":"), ensure_ascii=False)
        assert sorted(service["name"] for service in bundle["services"]) == sorted(services[1:])
        assert bundle["entry"]["id"] != groups["Agent recipe"]
        assert exported["missingBindings"]
        for local_value in [str(lab), str(service), "/usr/bin/python3", secret, *ids.values()]:
            assert local_value not in bundle_text, "Portable export retained source-only data"
        bundle_path = root / "recipe-transfer.json"
        bundle_path.write_text(bundle_text, encoding="utf-8")
        report["portableTransfer"] = {"bundleBytes": len(bundle_text.encode("utf-8")),
                                      "services": len(bundle["services"])}

        status = cli("status")
        assert status["sessionId"] == snapshot["sessionId"]
        cli_start = cli("start", "--recipe", groups["Agent recipe"], "--session", status["sessionId"],
                        "--request-id", str(uuid.uuid4()), "--wait")
        cli_activation = cli_start["data"]["activationId"]
        both = checkpoint("01-both-recipes", dict.fromkeys(services, "running"))
        lab_resources = cli("labs", "inspect", "--lab", "default", "--resources")["data"]["resources"]
        assert lab_resources["source"] == "recordedLocalState" and lab_resources["liveVerified"] is False
        assert lab_resources["status"] == "inUse", lab_resources
        assert set(ids.values()) <= set(lab_resources["serviceIds"]), lab_resources
        assert lab_resources["serviceIdsTruncated"] is False
        report["checks"].append("CLI lab inspection reported all owned services as recorded local state")
        owners = [activation for activation in both["activations"] if activation["state"] == "active"]
        assert len(owners) == 3 and {owner["actor"]["kind"] for owner in owners} >= {"ui", "mcp"}
        mcp_owners = [owner for owner in owners if owner["actor"]["kind"] == "mcp"]
        assert len(mcp_owners) == 2 and len({owner["actor"]["sessionId"] for owner in mcp_owners}) == 2
        assert cli_activation in {owner["id"] for owner in mcp_owners}
        for index in range(3):
            assert len((lab / (str(index) + ".starts")).read_text().splitlines()) == 1
        report["processLaunchCounts"] = dict.fromkeys(services, 1)
        report["checks"].append("UI, CLI and MCP acquired recipes with distinct agent sessions; all services ran and each process launched once")
        client.close()
        client = McpClient(args.binary, connection_file, native_log)
        assert_states(dict.fromkeys(services, "running"))
        report["checks"].append("MCP retry and reconnect preserved both acquisitions without duplicate processes")
        ui.click("02 Recipes")
        ui.click("Stop", wait_for("UI recipe stop", lambda: ui.recipe_controls("UI recipe", "Stop")))
        ui.click("Release my run")
        checkpoint("02-ui-released", {services[0]: "stopped", services[1]: "running", services[2]: "running"})
        report["checks"].append("UI released its recipe; shared and worker processes remained running for the agent recipe")
        client.operation(client.tool("handy_stop", {"requestId": str(uuid.uuid4()), "expectedSessionId": both["sessionId"],
                                                  "activationId": agent["activationId"]}))
        assert_states({services[0]: "stopped", services[1]: "running", services[2]: "running"})
        cli("stop", "--activation", cli_activation, "--session", status["sessionId"],
            "--request-id", str(uuid.uuid4()), "--wait")
        checkpoint("03-all-released", dict.fromkeys(services, "stopped"))
        report["checks"].append("MCP release retained the CLI acquisition; CLI released the final acquisition and all services stopped")
        pages = []
        while True:
            arguments = {"maxEntries": 2, "maxBytes": 1024}
            if pages:
                arguments["cursor"] = pages[-1]["cursor"]
            page = client.tool("handy_logs", arguments)
            assert len(page["entries"]) <= 2 and secret not in json.dumps(page)
            assert sum(len(json.dumps(entry, separators=(",", ":"), ensure_ascii=False).encode())
                       for entry in page["entries"]) <= 1024
            if pages:
                assert page["cursor"]["sequence"] > pages[-1]["cursor"]["sequence"]
            pages.append(page)
            if not page["hasMore"]:
                break
            assert len(pages) < 100, "Unexpectedly unbounded fixture logs"
        assert len(pages) > 1 and "[redacted]" in json.dumps(pages)
        cli_logs = cli("logs", "--service", ids[services[1]], "--contains", "ready",
                       "--stream", "stdout", "--limit", "10", "--max-bytes", "1024")
        assert cli_logs["data"]["entries"] and secret not in json.dumps(cli_logs)
        assert any("ready" in json.dumps(entry) for entry in cli_logs["data"]["entries"])
        (evidence / "cli-logs.json").write_text(json.dumps(cli_logs, indent=2) + "\n")
        (evidence / "log-pages.json").write_text(json.dumps(pages, indent=2) + "\n")
        report["checks"].append("Bounded log cursors advanced and inherited fixture secret was absent from UI and MCP logs")
        old_connection = json.loads(connection_file.read_text())
        stale_file = root / "stale-connection.json"
        stale_fd = os.open(stale_file, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
        with os.fdopen(stale_fd, "w") as f:
            json.dump(old_connection, f)
        client.close()
        client = None
        tray.quit()
        assert app.wait(timeout=15) == 0
        report["checks"].append("Quit Handy through the native tray menu exited cleanly")
        startup = time.monotonic()
        app = subprocess.Popen([str(args.binary)], stdout=native_log, stderr=native_log)
        application = wait_for("reopened packaged UI", lambda: packaged_application(desktop, app.pid))
        ui = NativeUI(application, args.xdotool)
        wait_for("stack restored", lambda: ui.find(None, "More for Packaged smoke lab"))
        report["restoredProfileMs"] = round(1000 * (time.monotonic() - startup))
        wait_for("automation restored", lambda: ui.find(BUTTON_ROLE, "Disable access"))
        wait_for("reopened automation enabled", connection_file.exists)
        fresh_connection = json.loads(connection_file.read_text())
        assert fresh_connection["token"] != old_connection["token"], "Restart reused an automation credential"
        stale = subprocess.run([str(args.binary), "--connection", str(stale_file), "status", "--json"], capture_output=True, text=True, timeout=15)
        stale_file.unlink()
        expected_stale_code = ("MCP_ACCESS_DENIED" if fresh_connection["endpoint"] == old_connection["endpoint"] else "HANDY_UNAVAILABLE")
        assert stale.returncode == 3 and json.loads(stale.stdout)["error"]["code"] == expected_stale_code, "Old automation connection was not rejected as expected"
        ui.click("Automation settings", role=Atspi.Role.UNKNOWN)
        wait_for("manual edits restored", lambda: ui.find(Atspi.Role.TOGGLE_BUTTON, "Allow definition edits").get_state_set().contains(Atspi.StateType.CHECKED))
        assert not ui.find(Atspi.Role.TOGGLE_BUTTON, "Full agent control").get_state_set().contains(Atspi.StateType.CHECKED)
        report["checks"].append("Restart restored ordinary and manual-edit access with a fresh credential; old credential was rejected")
        client = McpClient(args.binary, connection_file, native_log)
        reopened = client.tool("handy_snapshot")
        assert reopened["config"] == both["config"]
        assert reopened["sessionId"] != both["sessionId"]
        assert all(entry["status"] == "stopped" for entry in reopened["runtime"])
        report["checks"].append("Reopened package retained both recipes, used a new runtime session, and did not restart services")
        client.close()
        client = None
        tray.quit()
        assert app.wait(timeout=15) == 0
        # Launch the same packaged binary against fresh data/config/cache directories.
        recipient = root / "recipient"
        recipient.mkdir()
        recipient_env = os.environ.copy()
        recipient_env.update(XDG_DATA_HOME=str(recipient / "data"),
                             XDG_CONFIG_HOME=str(recipient / "config"),
                             XDG_CACHE_HOME=str(recipient / "cache"))
        recipient_env.pop("HANDY_SMOKE_SECRET")
        connection_file = recipient / "data/app.handy.desktop/ipc/connection.json"
        app = subprocess.Popen([str(args.binary)], env=recipient_env, stdout=native_log, stderr=native_log)
        application = wait_for("fresh recipient packaged UI", lambda: packaged_application(desktop, app.pid))
        ui = NativeUI(application, args.xdotool)
        wait_for("fresh profile has automation disabled", lambda: ui.find(BUTTON_ROLE, "Enable local automation"))
        assert not connection_file.exists(), "Fresh profile inherited automation access"
        ui.click("Enable local automation")
        wait_for("recipient automation enabled", connection_file.exists)
        client = McpClient(args.binary, connection_file, native_log)
        clean = client.tool("handy_snapshot")
        assert not clean["config"]["projects"] and not clean["config"]["commands"]
        assert clean["sessionId"] != reopened["sessionId"]

        input_args = ("recipes", "import", "preview", "--input", str(bundle_path))
        denied = cli(*input_args, expected=3)
        assert denied["error"]["code"] == "DEFINITION_EDITS_DISABLED", denied
        ui.click("Automation settings", role=Atspi.Role.UNKNOWN)
        ui.click("Allow definition edits", role=Atspi.Role.TOGGLE_BUTTON)
        wait_for("recipient edit access enabled", lambda: ui.find(Atspi.Role.TOGGLE_BUTTON, "Allow definition edits").get_state_set().contains(Atspi.StateType.CHECKED))
        preview = cli(*input_args)
        review = preview["data"]
        assert review["additions"] and not review["reused"] and review["missingBindings"]
        assert not client.tool("handy_snapshot")["config"]["commands"]
        apply_args = ("recipes", "import", "apply", "--preview", review["previewId"],
                      "--session", preview["sessionId"], "--config-revision", str(review["configRevision"]),
                      "--request-id", str(uuid.uuid4()))
        applied = cli(*apply_args)
        assert cli(*apply_args) == applied, "Portable retry returned a different mapping"
        mapping = applied["data"]["mapping"]
        local_recipe = mapping[bundle["entry"]["id"]]
        imported = client.tool("handy_snapshot")
        assert set(imported["config"]["commands"]) == {mapping[item["id"]] for item in bundle["services"]}
        assert not imported["activations"]
        assert all(entry["status"] == "stopped" for entry in imported["runtime"])
        ui.click("02 Recipes")
        imported_controls = wait_for("imported recipe on the recipient desktop",
                                     lambda: ui.recipe_controls("Agent recipe", "Run"))
        run_button = ui.find(BUTTON_ROLE, "Run", imported_controls)
        assert not run_button.get_state_set().contains(Atspi.StateType.SENSITIVE)
        blocked = cli("start", "--recipe", local_recipe, "--session", preview["sessionId"],
                      "--request-id", str(uuid.uuid4()), expected=4)
        assert blocked["error"]["code"] == "BINDING_UNRESOLVED", blocked
        assert not client.tool("handy_snapshot")["activations"]
        for index in range(3):
            assert len((lab / (str(index) + ".starts")).read_text().splitlines()) == 1

        report["portableTransfer"].update(importedReusedReceipt=True, startBlockedForBindings=True)
        report["checks"].append("Packaged CLI moved a sanitized recipe to a fresh profile, required edit access, replayed its exact ID mapping and blocked execution with unresolved bindings")
        pregrant = subprocess.run([str(args.binary), "--connection", str(connection_file), "control", "list", "--json"], capture_output=True, text=True, timeout=45)
        assert pregrant.returncode == 3 and json.loads(pregrant.stdout)["error"]["code"] == "FULL_AGENT_CONTROL_DISABLED", pregrant.stdout
        ui.click("Automation settings", role=Atspi.Role.UNKNOWN)
        ui.click("Full agent control", role=Atspi.Role.TOGGLE_BUTTON)
        wait_for("full control enabled", lambda: ui.find(Atspi.Role.TOGGLE_BUTTON, "Full agent control").get_state_set().contains(Atspi.StateType.CHECKED))
        owner_workspace = recipient / "owner-fixture"
        owner_workspace.mkdir()
        report["agentControl"] = agent_scenario.exercise(args.binary, connection_file, owner_workspace)
        workspace_scenario.exercise(args.binary, connection_file, owner_workspace, ui, wait_for, BUTTON_ROLE, Atspi)
        report["checks"].append("32 services searchable by keyboard, detail and logs by pointer, scope and focus retained")
        report["checks"].append("Owner-granted CLI created, trusted, ran, released, updated and removed a fixture without implicit execution")
        ui.click("Full agent control", role=Atspi.Role.TOGGLE_BUTTON)
        wait_for("full control revoked", lambda: not ui.find(Atspi.Role.TOGGLE_BUTTON, "Full agent control").get_state_set().contains(Atspi.StateType.CHECKED))
        revoked = subprocess.run([str(args.binary), "--connection", str(connection_file), "control", "list", "--json"], capture_output=True, text=True, timeout=45)
        assert revoked.returncode == 3 and json.loads(revoked.stdout)["error"]["code"] == "FULL_AGENT_CONTROL_DISABLED", revoked.stdout
        report["checks"].append("Revoked full control denied subsequent CLI discovery")
        ui.click("Full agent control", role=Atspi.Role.TOGGLE_BUTTON)
        wait_for("recipient full control enabled", lambda: ui.find(Atspi.Role.TOGGLE_BUTTON, "Full agent control").get_state_set().contains(Atspi.StateType.CHECKED))
        client.close()
        client = None
        quit_command = [str(args.binary), "--connection", str(connection_file), "control", "quit_handy", "--stdin", "--json"]
        unconfirmed = subprocess.run(quit_command, input="{}", capture_output=True, text=True, timeout=20)
        assert unconfirmed.returncode == 2 and json.loads(unconfirmed.stdout)["error"]["code"] == "CONTROL_CONFIRMATION_REQUIRED", unconfirmed.stdout
        assert app.poll() is None, "Unconfirmed quit stopped the desktop"
        recipient_credential = json.loads(connection_file.read_text())["token"]
        quit_result = subprocess.run(quit_command + ["--confirm"], input="{}", capture_output=True, text=True, timeout=20)
        quit_response = json.loads(quit_result.stdout)
        assert ((quit_result.returncode == 0 and quit_response.get("data", {}).get("accepted") is True)
                or (quit_result.returncode == 3 and quit_response.get("error", {}).get("code") == "HANDY_UNAVAILABLE")), (quit_result.returncode, quit_result.stdout, quit_result.stderr)
        assert app.wait(timeout=15) == 0
        assert not connection_file.exists(), "Quit left the automation connection file behind"
        report["checks"].append("Confirmed owner-granted CLI quit exited the isolated desktop cleanly")
        app = subprocess.Popen([str(args.binary)], env=recipient_env, stdout=native_log, stderr=native_log)
        application = wait_for("recipient reopened", lambda: packaged_application(desktop, app.pid))
        ui = NativeUI(application, args.xdotool)
        wait_for("recipient automation restored", lambda: ui.find(BUTTON_ROLE, "Disable access"))
        wait_for("recipient fresh credential", connection_file.exists)
        assert json.loads(connection_file.read_text())["token"] != recipient_credential
        ui.click("Automation settings", role=Atspi.Role.UNKNOWN)
        wait_for("full control restored", lambda: ui.find(Atspi.Role.TOGGLE_BUTTON, "Full agent control").get_state_set().contains(Atspi.StateType.CHECKED))
        ui.click("Full agent control", role=Atspi.Role.TOGGLE_BUTTON)
        wait_for("restored full grant disabled", lambda: not ui.find(Atspi.Role.TOGGLE_BUTTON, "Full agent control").get_state_set().contains(Atspi.StateType.CHECKED))
        wait_for("manual edit grant remains", lambda: ui.find(Atspi.Role.TOGGLE_BUTTON, "Allow definition edits").get_state_set().contains(Atspi.StateType.CHECKED))
        ui.click("Disable access")
        wait_for("automation explicitly disabled", lambda: ui.find(BUTTON_ROLE, "Enable local automation"))
        assert not connection_file.exists()
        tray.quit()
        assert app.wait(timeout=15) == 0
        app = subprocess.Popen([str(args.binary)], env=recipient_env, stdout=native_log, stderr=native_log)
        application = wait_for("disabled recipient reopened", lambda: packaged_application(desktop, app.pid))
        ui = NativeUI(application, args.xdotool)
        wait_for("disabled automation persists", lambda: ui.find(BUTTON_ROLE, "Enable local automation"))
        assert not connection_file.exists()
        tray.quit()
        assert app.wait(timeout=15) == 0
        report["checks"].append("Full and manual grants survived same-profile restart; explicit disable survived restart without cross-profile inheritance")
        report["passed"] = True
    except Exception:
        if "application" in locals():
            record_stack_editor_controls(application, evidence)
            (evidence / "failure-ui.txt").write_text(text(application))
            subprocess.run((["magick", "import"] if shutil.which("magick") else ["import"]) + ["-display", os.environ["DISPLAY"], "-window", "root", str(evidence / "failure.png")],
                           stderr=native_log)
        raise
    finally:
        if "stale_file" in locals():
            stale_file.unlink(missing_ok=True)
        if app and app.poll() is None:
            try:
                if client is None:
                    client = McpClient(args.binary, connection_file, native_log)
                for activation in client.tool("handy_snapshot")["activations"]:
                    if activation["state"] not in ["stopped", "interrupted"]:
                        client.operation(client.tool("handy_stop", {"requestId": str(uuid.uuid4()),
                                         "expectedSessionId": client.tool("handy_snapshot")["sessionId"], "activationId": activation["id"]}))
            except Exception as cleanup_error:
                report["cleanupError"] = str(cleanup_error)
            finally:
                if app.poll() is None:
                    app.terminate()
                    app.wait(timeout=10)
        if client:
            client.close()
        for process in reversed(processes):
            process.terminate()
            process.wait(timeout=5)
        native_log.close()
        report["fixtureDirectory"] = str(root)
        (evidence / "result.json").write_text(json.dumps(report, indent=2) + "\n")
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path, help="Handy executable extracted from a built Linux package")
    parser.add_argument("--evidence", type=Path, required=True)
    parser.add_argument("--xvfb", type=Path, default=Path(shutil.which("Xvfb") or "/usr/bin/Xvfb"))
    parser.add_argument("--xdotool", type=Path, default=Path(shutil.which("xdotool") or "/usr/bin/xdotool"))
    options = parser.parse_args()
    options.binary = options.binary.resolve()
    run(options)
