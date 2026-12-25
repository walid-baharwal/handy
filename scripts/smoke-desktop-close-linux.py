#!/usr/bin/python3
"""Check close recovery in a fresh Xvfb and D-Bus session without touching desktop state."""

import argparse
import ctypes
import json
import os
from pathlib import Path
import runpy
import select
import shutil
import signal
import subprocess
import sys
import tempfile
import time

smoke = runpy.run_path(str(Path(__file__).with_name("smoke-packaged-linux.py")))


def close_window(window):
    # WM_DELETE_WINDOW is the same request the desktop window manager sends.
    class ClientMessage(ctypes.Structure):
        _fields_ = [
            ("type", ctypes.c_int), ("serial", ctypes.c_ulong),
            ("send_event", ctypes.c_int), ("display", ctypes.c_void_p),
            ("window", ctypes.c_ulong), ("message_type", ctypes.c_ulong),
            ("format", ctypes.c_int), ("data", ctypes.c_long * 5),
        ]

    class Event(ctypes.Union):
        _fields_ = [("client", ClientMessage), ("padding", ctypes.c_long * 24)]

    x11 = ctypes.CDLL("libX11.so.6")
    x11.XOpenDisplay.argtypes = [ctypes.c_char_p]
    x11.XOpenDisplay.restype = ctypes.c_void_p
    x11.XInternAtom.argtypes = [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_int]
    x11.XInternAtom.restype = ctypes.c_ulong
    x11.XSendEvent.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.c_int,
                              ctypes.c_long, ctypes.POINTER(Event)]
    x11.XCloseDisplay.argtypes = [ctypes.c_void_p]
    display = x11.XOpenDisplay(None)
    assert display, "Could not open the fixture display"
    try:
        protocols = x11.XInternAtom(display, b"WM_PROTOCOLS", 0)
        delete = x11.XInternAtom(display, b"WM_DELETE_WINDOW", 0)
        event = Event(client=ClientMessage(33, 0, 1, display, int(window), protocols, 32))
        event.client.data[0] = delete
        assert x11.XSendEvent(display, int(window), 0, 0, ctypes.byref(event))
    finally:
        x11.XCloseDisplay(display)


def run_isolated(arguments):
    root = Path(tempfile.mkdtemp(prefix="handy-close-smoke-"))
    runtime = root / "run"
    runtime.mkdir(mode=0o700)
    home = root / "home"
    home.mkdir(mode=0o700)
    environment = {
        **os.environ,
        "HOME": str(home),
        "XDG_RUNTIME_DIR": str(runtime),
        "XDG_DATA_HOME": str(root / "data"),
        "XDG_CONFIG_HOME": str(root / "config"),
        "XDG_CACHE_HOME": str(root / "cache"),
    }
    try:
        subprocess.run(
            ["dbus-run-session", "--", sys.executable, "-u", str(Path(__file__).resolve()),
             *arguments, "--fixture-directory", str(root)],
            env=environment, check=True,
        )
    finally:
        # The session owns the document portal. Its mount can outlive the
        # desktop process briefly and cannot be traversed by shutil.rmtree.
        mount = runtime / "doc"
        limit = time.monotonic() + 10
        while os.path.ismount(mount):
            if time.monotonic() >= limit:
                raise RuntimeError(f"Fixture document portal did not unmount: {mount}")
            time.sleep(0.1)
        shutil.rmtree(root)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--xvfb", type=Path, default=Path("/usr/bin/Xvfb"))
    parser.add_argument("--xdotool", type=Path, default=Path("/usr/bin/xdotool"))
    parser.add_argument("--fixture-directory", type=Path, help=argparse.SUPPRESS)
    args = parser.parse_args()
    if args.fixture_directory is None:
        run_isolated(sys.argv[1:])
    else:
        run_scenario(args, args.fixture_directory)


def run_scenario(args, root):
    processes = []
    managed_process = None
    try:
        xvfb = subprocess.Popen([str(args.xvfb), "-displayfd", "1", "-screen", "0",
                                 "1440x1000x24", "-nolisten", "tcp"],
                                stdout=subprocess.PIPE, text=True)
        processes.append(xvfb)
        number = xvfb.stdout.readline().strip()
        assert number, "Xvfb failed to provide a display"
        os.environ.update(DISPLAY=":" + number, GDK_BACKEND="x11",
                          NO_AT_BRIDGE="0", GTK_MODULES="atk-bridge", LIBGL_ALWAYS_SOFTWARE="1")
        os.environ.pop("WAYLAND_DISPLAY", None)
        subprocess.run(["dbus-update-activation-environment", "DISPLAY", "XDG_RUNTIME_DIR", "GDK_BACKEND"],
                       check=True, timeout=10)
        for command in [["/usr/libexec/at-spi-bus-launcher", "--launch-immediately"],
                        ["/usr/libexec/at-spi2-registryd"]]:
            processes.append(subprocess.Popen(command))
        desktop = smoke["Atspi"].get_desktop(0)
        wait_for = smoke["wait_for"]

        def visible():
            return subprocess.run([str(args.xdotool), "search", "--onlyvisible", "--name", "^Handy$"],
                                  capture_output=True, text=True, timeout=5).stdout.split()

        def launch():
            app = subprocess.Popen([str(args.binary)])
            processes.append(app)
            application = wait_for("native Handy application", lambda: smoke["packaged_application"](desktop, app.pid))
            return app, smoke["NativeUI"](application, args.xdotool), wait_for("visible window", visible)[0]

        def status(connection):
            result = subprocess.run([str(args.binary), "--connection", str(connection), "status", "--json"],
                                    capture_output=True, text=True, timeout=15)
            assert result.returncode == 0 and json.loads(result.stdout)["ok"], "Automation unavailable after close"
            return json.loads(result.stdout)["sessionId"]

        def open_tray(tray):
            service, path = wait_for("native tray item", lambda: tray.items[-1] if tray.items else None)
            gio, glib = smoke["Gio"], smoke["GLib"]
            menu = tray.connection.call_sync(service, path, "org.freedesktop.DBus.Properties", "Get",
                glib.Variant("(ss)", ("org.kde.StatusNotifierItem", "Menu")), None, gio.DBusCallFlags.NONE, 3000, None).unpack()[0]
            layout = tray.connection.call_sync(service, menu, "com.canonical.dbusmenu", "GetLayout",
                glib.Variant("(iias)", (0, -1, ["label"])), None, gio.DBusCallFlags.NONE, 3000, None).unpack()[1]
            item = next(item for item in layout[2] if item[1].get("label") == "Open Handy")
            tray.connection.call_sync(service, menu, "com.canonical.dbusmenu", "Event",
                glib.Variant("(isvu)", (item[0], "clicked", glib.Variant("s", ""), 0)), None, gio.DBusCallFlags.NONE, 3000, None)

        app, ui, window = launch()
        connection = root / "data/app.handy.desktop/ipc/connection.json"
        wait_for("automation initially off", lambda: ui.find(smoke["BUTTON_ROLE"], "Enable local automation"))
        assert not connection.exists(), "Fresh profile unexpectedly enabled automation"
        service = root / "service.py"
        marker = root / "fixture.pid"
        service.write_text("import os, pathlib, time\n"
                           f"pathlib.Path({str(marker)!r}).write_text(str(os.getpid()))\n"
                           "while True: time.sleep(1)\n")
        ui.click("Add a stack", pointer=True)
        ui.fill("Stack folder", str(root))
        ui.fill("Stack name", "No-tray fixture")
        ui.click("＋ Add manually")
        ui.fill("Command name", "Managed close fixture")
        ui.fill("Start executable", "/usr/bin/python3")
        ui.fill("Start arguments as a JSON array", json.dumps([str(service)]))
        ui.click("Preview stack")
        ui.click("Apply changes")
        ui.click("Run stack")
        wait_for("owned service started", marker.exists)
        initial_pid = int(marker.read_text())
        managed_process = os.pidfd_open(initial_pid)
        service_exit = select.poll()
        service_exit.register(managed_process, select.POLLIN)
        close_window(window)
        # Xvfb has no window manager, so a minimize request leaves the window mapped.
        # An unconditional hide, by contrast, unmaps it and strands the running instance.
        time.sleep(1)
        assert app.poll() is None, "Close stopped the Handy runtime"
        assert window in visible(), "Close hid the only Handy window without a tray host"
        assert not service_exit.poll(0), "Close stopped the managed service"
        second = subprocess.run([str(args.binary)], capture_output=True, text=True, timeout=15)
        assert second.returncode == 0, "Second invocation did not reopen the existing no-tray instance"
        assert app.poll() is None and int(marker.read_text()) == initial_pid and not service_exit.poll(0), "Second invocation replaced the managed service"
        assert window in visible(), "Second invocation did not restore the no-tray window"
        assert not connection.exists(), "Relaunch unexpectedly enabled automation"
        ui.click("Enable local automation")
        wait_for("automation connection", connection.exists)
        original_session = status(connection)
        close_window(window)
        assert app.poll() is None and window in visible() and not service_exit.poll(0)
        second_with_access = subprocess.run([str(args.binary)], capture_output=True, text=True, timeout=15)
        assert second_with_access.returncode == 0, "Second no-tray invocation failed with automation enabled"
        assert window in visible() and int(marker.read_text()) == initial_pid and not service_exit.poll(0)
        assert status(connection) == original_session
        ui.click("Handy app", role=smoke["Atspi"].Role.UNKNOWN)
        ui.click("Quit Handy")
        assert app.wait(timeout=15) == 0, "Explicit no-tray quit failed"
        assert service_exit.poll(5_000), "Explicit Quit left the managed service running"
        print("No tray host: Close kept Handy recoverable, automation connected, and in-window Quit exited cleanly.")
        os.close(managed_process)
        managed_process = None
        marker.unlink()

        tray = smoke["TrayHost"]()
        app, ui, window = launch()
        wait_for("native tray registration", lambda: tray.items)
        wait_for("automation restored", lambda: ui.find(smoke["BUTTON_ROLE"], "Disable access"))
        wait_for("automation connection restored", connection.exists)
        ui.click("Run stack")
        wait_for("owned service restarted", marker.exists)
        second_pid = int(marker.read_text())
        managed_process = os.pidfd_open(second_pid)
        initial_session = status(connection)
        service_exit = select.poll()
        service_exit.register(managed_process, select.POLLIN)
        close_window(window)
        wait_for("close-to-tray", lambda: window not in visible())
        assert app.poll() is None, "Close stopped Handy despite a live tray host"
        assert not service_exit.poll(0), "Close stopped the managed service"
        assert status(connection) == initial_session
        assert window not in visible(), "CLI status unexpectedly raised the hidden window"
        second = subprocess.run([str(args.binary)], capture_output=True, text=True, timeout=15)
        assert second.returncode == 0, "Second invocation did not reopen the tray instance"
        wait_for("second invocation reopened window", lambda: window in visible())
        assert status(connection) == initial_session
        close_window(window)
        wait_for("second close-to-tray", lambda: window not in visible())
        open_tray(tray)
        wait_for("tray reopened window", lambda: window in visible())
        assert status(connection) == initial_session
        assert int(marker.read_text()) == second_pid and not service_exit.poll(0), "Reopen replaced the service"
        ui.click("Disable access")
        wait_for("automation disabled", lambda: ui.find(smoke["BUTTON_ROLE"], "Enable local automation"))
        assert not connection.exists(), "Explicit disable left automation available"
        close_window(window)
        wait_for("closed without automation", lambda: window not in visible())
        second_without_access = subprocess.run([str(args.binary)], capture_output=True, text=True, timeout=15)
        assert second_without_access.returncode == 0, "Second invocation failed while automation was disabled"
        wait_for("window reopened without automation", lambda: window in visible())
        assert app.poll() is None and int(marker.read_text()) == second_pid and not service_exit.poll(0)
        assert not connection.exists(), "Relaunch enabled automation unexpectedly"
        ui.click("Enable local automation")
        wait_for("automation re-enabled", connection.exists)
        assert status(connection) == initial_session
        tray.quit()
        assert app.wait(timeout=15) == 0, "Tray Quit failed"
        assert service_exit.poll(5_000), "Tray Quit left the managed service running"
        print("Confirmed tray host: Close preserved service and automation; Open restored window; Quit exited cleanly.")
    finally:
        if managed_process is not None:
            try:
                signal.pidfd_send_signal(managed_process, signal.SIGTERM)
            except ProcessLookupError:
                pass
            finally:
                os.close(managed_process)
        for process in reversed(processes):
            if process.poll() is None:
                process.terminate()
                try:
                    process.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait(timeout=3)


if __name__ == "__main__":
    main()
