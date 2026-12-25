#!/usr/bin/env python3
"""Linux bridge for one already-created Compose service on the local Docker socket."""
import argparse
import http.client
import json
import re
import signal
import socket
import sys
import threading
import urllib.parse


class LocalDocker(http.client.HTTPConnection):
    def connect(self):
        self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.sock.settimeout(1.5)
        self.sock.connect("/var/run/docker.sock")


def request(path, *, mutate=False):
    engine = LocalDocker("localhost")
    try:
        engine.request("POST" if mutate else "GET", "/v1.44/containers/" + path)
        result = engine.getresponse()
        # POST start returns 304 if someone else already started this ID.
        # That is observation, never authority to stop.
        if result.status != (204 if mutate else 200):
            raise ValueError("Docker did not confirm the exact operation")
        if not mutate:
            return json.load(result)
    finally:
        engine.close()


def observe(project, service):
    labels = {"com.docker.compose.project": project, "com.docker.compose.service": service}
    query = urllib.parse.urlencode({
        "all": "1",
        "filters": json.dumps({"label": [f"{k}={v}" for k, v in labels.items()]}),
    })
    rows = request("json?" + query)
    if len(rows) != 1 or not re.fullmatch("[a-f0-9]{64}", rows[0]["Id"]):
        raise ValueError("Expected a single existing instance")
    identity = rows[0]["Id"]
    container = request(identity + "/json")
    actual = container["Config"]["Labels"]
    if container["Id"] != identity or any(actual.get(k) != v for k, v in labels.items()):
        raise ValueError("Instance changed")
    if actual.get("com.docker.compose.oneoff", "").lower() != "false":
        raise ValueError("Not a regular Compose service")
    state = container["State"]
    if state["Status"] not in ("running", "created", "exited"):
        raise ValueError("Service state is uncertain")
    return identity, state["StartedAt"], state["Status"] == "running"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=("status", "run"))
    parser.add_argument("project")
    parser.add_argument("service")
    args = parser.parse_args()
    done = threading.Event()
    if args.action == "run":
        for sig in (signal.SIGINT, signal.SIGTERM):
            signal.signal(sig, lambda *_: done.set())
    identity, previous, running = observe(args.project, args.service)
    if args.action == "status":
        return 0 if running else 1
    if running or done.is_set():
        return 2
    request(identity + "/start", mutate=True)
    owned = observe(args.project, args.service)
    if owned[0] != identity or owned[1] == previous or not owned[2]:
        raise ValueError("Start not verified")
    print("Verified the running Compose service", flush=True)
    while True:
        done.wait(2)
        if observe(args.project, args.service) != owned:
            raise ValueError("Service changed")
        if done.is_set():
            request(identity + "/stop?t=1", mutate=True)
            return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, http.client.HTTPException, ValueError, TypeError, KeyError, IndexError, AttributeError):
        print("Cannot verify the exact local Compose instance. Check Docker and service state.", file=sys.stderr)
        sys.exit(2)
