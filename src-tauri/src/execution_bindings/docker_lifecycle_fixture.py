#!/usr/bin/python3
import fcntl
import json
import sys
from pathlib import Path

prefix, directory, *args = sys.argv[1:]
assert prefix == "--config"
root = Path(directory)
lock = (root / "fixture-lock").open("a")
fcntl.flock(lock.fileno(), fcntl.LOCK_EX)
with (root / "calls").open("a") as calls:
    calls.write(json.dumps(args[2:] if args[0] == "--host" else args) + "\n")

if args == ["context", "inspect", "--", "fixture"]:
    print(json.dumps([{"Name": "fixture", "Endpoints": {
        "docker": {"Host": "unix:///tmp/handy-test-does-not-open-docker.sock"}
    }}]))
    sys.exit(0)

assert args[:2] == ["--host", "unix:///tmp/handy-test-does-not-open-docker.sock"]
args = args[2:]
mode = (root / "mode").read_text()
old = "sha256:" + "1" * 64
new = "sha256:" + "2" * 64
repository = "ghcr.io/handy-fixtures/database" if mode.startswith("portable_") else "registry.example.test/handy/service"
pin = repository + "@sha256:" + "3" * 64
state_path = root / "state"
containers = json.loads(state_path.read_text()) if state_path.exists() else {}
if args == ["info", "--format", "{{.ID}}"]:
    print("fixture-daemon-other" if mode == "changed_engine" else "fixture-daemon")
elif args == ["info", "--format", "{{json .}}"]:
    print(json.dumps({"OSType": "linux", "CpuCfsQuota": mode != "unsupported_limits",
                      "MemoryLimit": mode != "unsupported_limits"}))
elif args[:5] == ["stats", "--no-stream", "--no-trunc", "--format", "{{json .}}"]:
    assert args[5] == "--" and args[6] in containers
    print(json.dumps({"ID": args[6], "CPUPerc": "12.50%", "MemUsage": "1.5MiB / 5MiB"}))
elif args[:3] == ["container", "ls", "--all"]:
    assert args[3:5] == ["--no-trunc", "--filter"] and args[6:] == ["--format", "{{.ID}}"]
    container_id = args[5].removeprefix("id=")
    if container_id in containers:
        print(container_id)
elif args[:3] == ["compose", "--project-name", "handy-fixture"]:
    assert args[7:] == ["config", "--no-interpolate", "--no-env-resolution", "--format", "json"]
    print(json.dumps({"services": {"api": {"image": old, "network_mode": "none"},
                                    "neighbor": {"image": new, "network_mode": "none"}}}))
elif args[:3] == ["image", "inspect", "--"]:
    reference = args[3]
    assert reference in (old, new, pin)
    if reference == pin and mode == "portable_missing":
        sys.exit(1)
    image_id = new if reference == pin else reference
    print(json.dumps([{"Id": image_id, "Os": "linux", "Architecture": "amd64",
                       "RepoDigests": [pin] if image_id == new and mode != "wrong_manifest" else []}]))
elif args[:2] == ["image", "pull"]:
    assert args == ["image", "pull", "--quiet", "--platform", "linux/amd64", "--", pin]
elif args[:2] == ["container", "run"]:
    assert args[2:6] == ["--detach", "--pull=never", "--network=none", "--name"]
    assert args[7] == args[9] == "--label"
    marker = args.index("--")
    assert args[marker + 1] in (old, new)
    labels = {}
    limits = {}
    for flag, value in zip(args[7:marker:2], args[8:marker:2]):
        if flag == "--label":
            key, label = value.split("=", 1)
            labels[key] = label
        elif flag == "--cpus":
            whole, fraction = value.split(".")
            assert len(fraction) == 3
            limits["NanoCpus"] = int(whole) * 10**9 + int(fraction) * 10**6
        elif flag == "--memory":
            limits["Memory"] = int(value)
        else:
            raise AssertionError(flag)
    generation = labels["io.handy.generation"]
    assert args[6] == "handy-" + generation
    if mode == "mixed_lab" or mode.startswith("portable_"):
        identity = generation.replace("-", "")
        assert len(identity) == 32 and all(char in "0123456789abcdef" for char in identity)
        container_id = identity * 2
    else:
        assert generation[0] in ("a", "b", "c", "d")
        container_id = generation[0] * 64
    running = not ((mode == "exits" and generation[0] == "b")
                   or mode in ("one_shot_success", "one_shot_failure"))
    containers[container_id] = {
        "Id": container_id,
        "Image": args[marker + 1],
        "Config": {"Labels": labels},
        "HostConfig": limits if mode != "unapplied_limits" else {},
        "State": {"Running": running,
                  "Status": "running" if running else "exited",
                  "ExitCode": 7 if mode == "one_shot_failure" else 0},
    }
    state_path.write_text(json.dumps(containers))
    if mode == "unconfirmed" and generation[0] == "b":
        sys.exit(2)
    print(container_id)
elif args[:3] == ["container", "inspect", "--"]:
    container = containers[args[3]]
    if mode == "changed_identity":
        container["Config"]["Labels"]["io.handy.generation"] = "expired"
    print(json.dumps([container]))
elif args[:5] == ["container", "stop", "--time", "3", "--"]:
    containers[args[5]]["State"]["Running"] = False
    state_path.write_text(json.dumps(containers))
elif args[:3] == ["container", "logs", "--tail"]:
    assert args[4] == "--" and args[5] in containers
    print("fixture stdout")
    print("fixture stderr", file=sys.stderr)
elif args[:3] == ["container", "rm", "--"]:
    assert not containers[args[3]]["State"]["Running"]
    del containers[args[3]]
    state_path.write_text(json.dumps(containers))
else:
    sys.exit(99)
