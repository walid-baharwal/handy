#!/usr/bin/env python3
"""Disposable CI control: replace one Compose service without replacing its peers."""
import hashlib
import os
import pathlib
import subprocess
import tempfile
import time
import uuid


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
    with tempfile.TemporaryDirectory(prefix="handy-compose-control-") as temp:
        root = pathlib.Path(temp)
        compose = root / "compose.yaml"
        compose.write_text('''services:
  api:
    image: ${API_IMAGE}
    command: ["sh", "-c", "mkdir -p /www; echo $$API_REVISION > /www/index.html; httpd -f -p 8080 -h /www"]
    environment:
      API_REVISION: ${API_REVISION}
  worker:
    image: busybox:1.36
    command: ["sh", "-c", "sleep 600"]
  db:
    image: busybox:1.36
    command: ["sh", "-c", "sleep 600"]
    volumes:
      - db-data:/data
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
        try:
            dc("pull")
            dc("up", "-d")
            request("baseline")
            before = {service: dc("ps", "-q", service) for service in ("api", "worker", "db")}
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
            baseline_image = run(["docker", "inspect", "--format", "{{.Image}}", before["api"]], env=env, cwd=root)
            if not all(before.values()):
                raise RuntimeError("missing initial container identity")
            env["API_REVISION"] = "candidate"
            env["API_IMAGE"] = "busybox:1.37"
            dc("pull", "api")
            dc("up", "-d", "--no-deps", "--force-recreate", "api")
            request("candidate")
            after = {service: dc("ps", "-q", service) for service in before}
            assert after["api"] != before["api"]
            candidate_image = run(["docker", "inspect", "--format", "{{.Image}}", after["api"]], env=env, cwd=root)
            assert candidate_image != baseline_image
            assert after["worker"] == before["worker"] and after["db"] == before["db"]
            assert dc("exec", "-T", "db", "cat", "/data/marker") == marker
            env["API_REVISION"] = "baseline"
            env["API_IMAGE"] = "busybox:1.36"
            dc("up", "-d", "--no-deps", "--force-recreate", "api")
            request("baseline")
            restored_api = dc("ps", "-q", "api")
            assert run(["docker", "inspect", "--format", "{{.Image}}", restored_api], env=env, cwd=root) == baseline_image
            assert dc("ps", "-q", "worker") == before["worker"]
            assert dc("ps", "-q", "db") == before["db"]
            assert dc("exec", "-T", "db", "cat", "/data/marker") == marker
            assert hashlib.sha256(compose.read_bytes()).hexdigest() == baseline
            print("Compose control passed: switch, reconnect, retained peers and data, restore and unchanged baseline")
        finally:
            subprocess.run([*command, "down", "--volumes", "--remove-orphans"], cwd=root, env=env, check=False, timeout=90)


if __name__ == "__main__":
    main()
