#!/usr/bin/env python3
"""Disposable CI control: replace one Compose service without replacing its peers."""
import hashlib
import os
import pathlib
import socket
import subprocess
import tempfile
import time
import uuid
import urllib.request


def run(args, *, env, cwd, timeout=90):
    return subprocess.run(args, cwd=cwd, env=env, check=True, capture_output=True, text=True, timeout=timeout).stdout.strip()


def main():
    project = f"handy-control-{os.environ['GITHUB_RUN_ID']}-{os.environ.get('GITHUB_RUN_ATTEMPT', '1')}"
    env = os.environ.copy()
    # The control must use the runner's local engine, never an inherited remote endpoint.
    env.pop("DOCKER_HOST", None)
    env.pop("DOCKER_CONTEXT", None)
    env["COMPOSE_PROJECT_NAME"] = project
    env["API_REVISION"] = "baseline"
    env["API_IMAGE"] = "busybox:1.36"
    # Allocate a loopback-only control port; the engine must retain it across replacements.
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as reservation:
        reservation.bind(("127.0.0.1", 0))
        gateway_port = reservation.getsockname()[1]
    env["GATEWAY_PORT"] = str(gateway_port)
    with tempfile.TemporaryDirectory(prefix="handy-compose-control-") as temp:
        root = pathlib.Path(temp)
        compose = root / "compose.yaml"
        compose.write_text('''services:
  api:
    image: ${API_IMAGE}
    command: ['sh', '-c', 'mkdir -p /www; until wget -qO /tmp/marker http://db:8081/marker; do sleep 1; done; until wget -qO /tmp/secret http://secrets:8082/value; do sleep 1; done; test -s /tmp/secret || exit 1; printf "%s:%s:secret-ok" "$$API_REVISION" "$$(cat /tmp/marker)" > /www/index.html; httpd -f -p 8080 -h /www']
    environment:
      API_REVISION: ${API_REVISION}
    ports:
      - "127.0.0.1:${GATEWAY_PORT}:8080"
  worker:
    image: busybox:1.36
    command: ["sh", "-c", "sleep 600"]
  db:
    image: busybox:1.36
    command: ["sh", "-c", "httpd -f -p 8081 -h /data"]
    volumes:
      - db-data:/data
  secrets:
    image: busybox:1.36
    command: ["sh", "-c", "mkdir -p /secret; head -c 16 /dev/urandom | base64 > /secret/value; httpd -f -p 8082 -h /secret"]
volumes:
  db-data: {}
''', encoding="utf-8")
        baseline = hashlib.sha256(compose.read_bytes()).hexdigest()
        command = ["docker", "compose", "-f", str(compose)]
        def dc(*args):
            return run([*command, *args], env=env, cwd=root)
        def request(expected):
            deadline = time.monotonic() + 30
            while time.monotonic() < deadline:
                try:
                    if dc("exec", "-T", "worker", "wget", "-qO-", "http://api:8080/") == expected:
                        return
                except (subprocess.CalledProcessError, subprocess.TimeoutExpired):
                    pass
                time.sleep(0.5)
            raise RuntimeError(f"worker did not observe {expected}")
        def host_request(expected):
            deadline = time.monotonic() + 30
            while time.monotonic() < deadline:
                try:
                    with urllib.request.urlopen(f"http://127.0.0.1:{gateway_port}/", timeout=2) as response:
                        if response.read(256).decode().strip() == expected:
                            return
                except (OSError, TimeoutError):
                    pass
                time.sleep(0.5)
            raise RuntimeError(f"loopback gateway did not observe {expected}")
        try:
            dc("pull")
            dc("up", "-d")
            marker = uuid.uuid4().hex
            deadline = time.monotonic() + 30
            while True:
                try:
                    dc("exec", "-T", "db", "true")
                    break
                except (subprocess.CalledProcessError, subprocess.TimeoutExpired):
                    if time.monotonic() >= deadline:
                        raise RuntimeError("database fixture did not start")
                    time.sleep(0.5)
            dc("exec", "-T", "db", "sh", "-c", f"printf %s {marker} > /data/marker")
            request(f"baseline:{marker}:secret-ok")
            host_request(f"baseline:{marker}:secret-ok")
            before = {service: dc("ps", "-q", service) for service in ("api", "worker", "db", "secrets")}
            baseline_image = run(["docker", "inspect", "--format", "{{.Image}}", before["api"]], env=env, cwd=root)
            if not all(before.values()):
                raise RuntimeError("missing initial container identity")
            env["API_REVISION"] = "candidate"
            env["API_IMAGE"] = "busybox:1.37"
            dc("pull", "api")
            dc("up", "-d", "--no-deps", "--force-recreate", "api")
            request(f"candidate:{marker}:secret-ok")
            host_request(f"candidate:{marker}:secret-ok")
            after = {service: dc("ps", "-q", service) for service in before}
            assert after["api"] != before["api"]
            candidate_image = run(["docker", "inspect", "--format", "{{.Image}}", after["api"]], env=env, cwd=root)
            assert candidate_image != baseline_image
            assert after["worker"] == before["worker"] and after["db"] == before["db"] and after["secrets"] == before["secrets"]
            assert dc("exec", "-T", "db", "cat", "/data/marker") == marker
            env["API_REVISION"] = "baseline"
            env["API_IMAGE"] = "busybox:1.36"
            dc("up", "-d", "--no-deps", "--force-recreate", "api")
            request(f"baseline:{marker}:secret-ok")
            host_request(f"baseline:{marker}:secret-ok")
            restored_api = dc("ps", "-q", "api")
            assert run(["docker", "inspect", "--format", "{{.Image}}", restored_api], env=env, cwd=root) == baseline_image
            assert dc("ps", "-q", "worker") == before["worker"]
            assert dc("ps", "-q", "db") == before["db"]
            assert dc("ps", "-q", "secrets") == before["secrets"]
            assert dc("exec", "-T", "db", "cat", "/data/marker") == marker
            assert hashlib.sha256(compose.read_bytes()).hexdigest() == baseline
            print("Compose control passed: switch, reconnect, retained peers and data, restore and unchanged baseline")
        finally:
            subprocess.run([*command, "down", "--volumes", "--remove-orphans"], cwd=root, env=env, check=False, timeout=90)


if __name__ == "__main__":
    main()
