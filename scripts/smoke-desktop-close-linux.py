#!/usr/bin/python3
"""Check close recovery in a fresh Xvfb and D-Bus session without touching desktop state."""

import argparse
import ctypes
import json
import os
from pathlib import Path
import runpy
import select
import signal
import subprocess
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


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--xvfb", type=Path, default=Path("/usr/bin/Xvfb"))
    parser.add_argument("--xdotool", type=Path, default=Path("/usr/bin/xdotool"))
    args = parser.parse_args()
    processes = []
    managed_process = None
    with tempfile.TemporaryDirectory(prefix="handy-close-smoke-") as temporary:
        root = Path(temporary)
        (root / "run").mkdir(mode=0o700)
        try:
            xvfb = subprocess.Popen([str(args.xvfb), "-displayfd", "1", "-screen", "0",
                                     "1440x1000x24", "-nolisten", "tcp"],
                                    stdout=subprocess.PIPE, text=True)
            processes.append(xvfb)
            number = xvfb.stdout.readline().strip()
            assert number, "Xvfb failed to provide a display"
            os.environ.update(DISPLAY=":" + number, XDG_RUNTIME_DIR=str(root / "run"),
                              XDG_DATA_HOME=str(root / "data"), XDG_CONFIG_HOME=str(root / "config"),
                              XDG_CACHE_HOME=str(root / "cache"), GDK_BACKEND="x11",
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

            app, ui, window = launch()
            service = root / "service.py"
            marker = root / "fixture.pid"
            service.write_text("import os, pathlib, time\n"
                               f"pathlib.Path({str(marker)!r}).write_text(str(os.getpid()))\n"
                               "while True: time.sleep(1)\n")
            ui.click("Add a stack", pointer=True)
            ui.fill("Project folder", str(root))
            ui.fill("Project name", "No-tray fixture")
            ui.click("＋ Add manually")
            ui.fill("Command name", "Managed close fixture")
            ui.fill("Start executable", "/usr/bin/python3")
            ui.fill("Start arguments as a JSON array", json.dumps([str(service)]))
            ui.click("Preview project")
            ui.click("Apply changes")
            ui.click("Run stack")
            wait_for("owned service started", marker.exists)
            managed_process = os.pidfd_open(int(marker.read_text()))
            service_exit = select.poll()
            service_exit.register(managed_process, select.POLLIN)
            close_window(window)
            # Xvfb has no window manager, so a minimize request leaves the window mapped.
            # An unconditional hide, by contrast, unmaps it and strands the running instance.
            time.sleep(1)
            assert app.poll() is None, "Close stopped the Handy runtime"
            assert window in visible(), "Close hid the only Handy window without a tray host"
            assert not service_exit.poll(0), "Close stopped the managed service"
            ui.click("Handy app", role=smoke["Atspi"].Role.UNKNOWN)
            ui.click("Quit Handy")
            assert app.wait(timeout=15) == 0, "Explicit no-tray quit failed"
            assert service_exit.poll(5_000), "Explicit Quit left the managed service running"
            print("No tray host: Close kept Handy recoverable and in-window Quit exited cleanly.")

            tray = smoke["TrayHost"]()
            app, _, window = launch()
            wait_for("native tray registration", lambda: tray.items)
            close_window(window)
            wait_for("close-to-tray", lambda: window not in visible())
            assert app.poll() is None, "Close stopped Handy despite a live tray host"
            tray.quit()
            assert app.wait(timeout=15) == 0, "Tray Quit failed"
            print("Confirmed tray host: Close hid the window and tray Quit exited cleanly.")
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
