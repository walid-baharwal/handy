#!/usr/bin/python3
import fcntl
import json
import sys
import time
from pathlib import Path

prefix, directory, *args = sys.argv[1:]
assert prefix == "--config"
root = Path(directory)
if args[2:4] == ["image", "build"]:
    # Offline builds must use a fresh, isolated Docker config directory.
    assert root.name.startswith("build-") and not any(root.iterdir())
    assert Path(args[args.index("--iidfile") + 1]).parent == root
    root = Path(__file__).parent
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
unapproved_volume_file = root / "unapproved-image-volume"
declared_image_volume = unapproved_volume_file.read_text().strip() if unapproved_volume_file.is_file() else ""
unexpected_mount_file = root / "unexpected-container-mount"
unexpected_mount_image = unexpected_mount_file.read_text().strip() if unexpected_mount_file.is_file() else ""
state_path = root / "state"
containers = json.loads(state_path.read_text()) if state_path.exists() else {}
network_path = root / "network-state"
networks = json.loads(network_path.read_text()) if network_path.exists() else {}
volume_path = root / "volume-state"
volumes = json.loads(volume_path.read_text()) if volume_path.exists() else {}

def members_of(network):
    members = {}
    for cid, row in containers.items():
        endpoint = row.get("NetworkSettings", {}).get("Networks", {}).get(network["Name"])
        if row["State"]["Running"] and endpoint is not None:
            ip_address = "172.31.240.19" if mode == "relay_wrong_network_endpoint" else endpoint["IPAddress"]
            members[cid] = {"Name": row["Name"].removeprefix("/"), "EndpointID": endpoint["EndpointID"],
                            "IPv4Address": ip_address + "/24"}
    return members

if args == ["info", "--format", "{{.ID}}"]:
    print("fixture-daemon-other" if mode == "changed_engine" else "fixture-daemon")
elif args == ["info", "--format", "{{json .}}"]:
    print(json.dumps({"OSType": "linux", "CpuCfsQuota": mode != "unsupported_limits",
                      "MemoryLimit": mode != "unsupported_limits"}))
elif args == ["version", "--format", "{{.Server.Version}}"]:
    print("27.5.0" if mode == "unsafe_publish_version" else "28.5.2")
elif args[:2] == ["volume", "ls"]:
    assert args[2] == "--filter" and args[4:] == ["--format", "{{.Name}}"]
    for volume in volumes:
        if args[3].removeprefix("name=") in volume:
            print(volume)
elif args[:2] == ["volume", "create"]:
    assert args[2:5] == ["--driver", "local", "--label"]
    assert args[6] == "--label" and args[8] == "--label" and args[10] == "--"
    labels = dict(value.split("=", 1) for value in [args[5], args[7], args[9]])
    name = args[11]
    volumes.setdefault(name, {"Name": name, "Driver": "local", "Scope": "local",
                              "Labels": labels, "Options": None, "CreatedAt": "2026-01-01T00:00:00Z"})
    volume_path.write_text(json.dumps(volumes))
    print(name)
elif args[:3] == ["volume", "inspect", "--"]:
    volume = volumes.get(args[3])
    if volume is None:
        sys.exit(1)
    print(json.dumps([volume]))
elif args[:2] == ["network", "create"]:
    assert args[2:6] == ["--driver", "bridge", "--internal", "--label"]
    assert args[7] == "--label" and args[9] == "--"
    labels = dict(part.split("=", 1) for part in [args[6], args[8]])
    identity = labels["io.handy.network.owner"].replace("-", "")
    network_id = identity * 2
    networks[network_id] = {"Id": network_id, "Name": args[10], "Driver": "bridge",
                            "Scope": "local", "Internal": True, "Ingress": False, "Labels": labels}
    network_path.write_text(json.dumps(networks))
    print(network_id)
elif args[:3] == ["network", "inspect", "--"]:
    network = networks.get(args[3])
    if network is None:
        sys.exit(1)
    print(json.dumps([dict(network, Containers=members_of(network))]))
elif args[:3] == ["network", "ls", "--no-trunc"]:
    assert args[3] == "--filter" and args[5:] == ["--format", "{{.ID}}"]
    network_id = args[4].removeprefix("id=")
    if network_id in networks:
        print(network_id)
elif args[:3] == ["network", "rm", "--"]:
    network_id = args[3]
    network = networks.get(network_id)
    if network is None or members_of(network):
        sys.exit(1)
    del networks[network_id]
    network_path.write_text(json.dumps(networks))
    print(network_id)
elif args[:5] == ["stats", "--no-stream", "--no-trunc", "--format", "{{json .}}"]:
    assert args[5] == "--" and args[6] in containers
    print(json.dumps({"ID": args[6], "CPUPerc": "12.50%", "MemUsage": "1.5MiB / 5MiB"}))
elif args[:3] == ["container", "ls", "--all"]:
    assert args[3:5] == ["--no-trunc", "--filter"] and args[6:] == ["--format", "{{.ID}}"]
    if args[5].startswith("volume="):
        volume_name = args[5].removeprefix("volume=")
        for container_id, row in containers.items():
            if any(mount.get("Name") == volume_name for mount in row.get("Mounts", [])):
                print(container_id)
    else:
        container_id = args[5].removeprefix("id=")
        if container_id in containers:
            print(container_id)
elif args[:3] == ["compose", "--project-name", "handy-fixture"]:
    assert args[7:] == ["config", "--no-interpolate", "--no-env-resolution", "--format", "json"]
    print(json.dumps({"services": {"api": {"image": old, "network_mode": "none"},
                                    "neighbor": {"image": new, "network_mode": "none"}}}))
elif args[:2] == ["image", "build"] and mode == "portable_build":
    import io
    import tarfile
    assert "--network=none" in args and "--pull=false" in args and args[-1] == "-"
    with tarfile.open(fileobj=io.BytesIO(sys.stdin.buffer.read()), mode="r:") as archive:
        assert archive.extractfile("README").read() == b"FROM scratch"
    Path(args[args.index("--iidfile") + 1]).write_text(old)
elif args[:3] == ["image", "inspect", "--format"]:
    if mode.startswith("stop_timeout"):
        # Model startup/preflight latency on slower CI hosts.
        time.sleep(1)
    assert args[3:5] == ["{{json .Config.Volumes}}", "--"] and args[5] in (old, new)
    print(json.dumps({"/image-cache": {}} if args[5] == declared_image_volume else None))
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
    assert args[2:4] == ["--detach", "--pull=never"]
    detached = args[4] == "--network=none"
    name_index = 5 if detached else 4
    assert args[name_index] == "--name"
    marker = args.index("--")
    assert args[marker + 1] in (old, new)
    labels = {}
    limits = {}
    network_id = None
    alias = None
    env = {}
    mounts = []
    port_bindings = {}
    for flag, value in zip(args[name_index + 2:marker:2], args[name_index + 3:marker:2]):
        if flag == "--label":
            key, label = value.split("=", 1)
            labels[key] = label
        elif flag == "--cpus":
            whole, fraction = value.split(".")
            assert len(fraction) == 3
            limits["NanoCpus"] = int(whole) * 10**9 + int(fraction) * 10**6
        elif flag == "--memory":
            limits["Memory"] = int(value)
        elif flag == "--network":
            network_id = value
        elif flag == "--network-alias":
            alias = value
        elif flag == "--env":
            key, setting = value.split("=", 1)
            env[key] = setting
        elif flag == "--env-file":
            for line in Path(value).read_text().splitlines():
                key, setting = line.split("=", 1)
                env[key] = setting
        elif flag == "--publish":
            host, host_port, key = value.split(":")
            assert host == "127.0.0.1" and key.endswith("/tcp")
            port_bindings[key] = [{"HostIp": host, "HostPort": host_port}]
        elif flag == "--mount":
            terms = dict(part.split("=", 1) if "=" in part else (part, True) for part in value.split(","))
            if terms["type"] == "volume":
                assert terms["source"] in volumes and "volume-nocopy" in terms
                mounts.append({"Type": "volume", "Source": "/opaque-volume", "Name": terms["source"],
                               "Destination": terms["target"], "RW": True})
            else:
                assert terms["type"] == "bind" and "readonly" in terms
                mounts.append({"Type": "bind", "Source": terms["source"], "Destination": terms["target"], "RW": False})
        else:
            raise AssertionError(flag)
    generation = labels["io.handy.generation"]
    name = args[name_index + 1]
    assert name == "handy-" + generation
    attachments = {}
    if detached:
        assert network_id is None and alias is None and not env
    else:
        network = networks[network_id]
        assert alias
        attachments[network["Name"]] = {"NetworkID": network_id, "Aliases": [alias], "DNSNames": [name, alias],
                                        "EndpointID": generation.replace("-", "") * 2,
                                        "IPAddress": "203.0.113.8" if mode == "relay_untrusted_address" else "172.31.240.18"}
        if mode == "relay_unexpected_publish":
            port_bindings["8080/tcp"] = [{"HostIp": "0.0.0.0", "HostPort": "8080"}]
    if mode == "mixed_lab" or mode.startswith("portable_"):
        identity = generation.replace("-", "")
        assert len(identity) == 32 and all(char in "0123456789abcdef" for char in identity)
        container_id = identity * 2
    else:
        assert generation[0] in ("a", "b", "c", "d")
        container_id = generation[0] * 64
    running = not ((mode == "exits" and generation[0] == "b")
                   or mode in ("one_shot_success", "one_shot_failure"))
    if (args[marker + 1] in (declared_image_volume, unexpected_mount_image)
            and not any(mount["Destination"] == "/image-cache" for mount in mounts)):
        mounts.append({"Type": "volume", "Name": "anonymous-image-volume", "Source": "/opaque-anonymous",
                       "Destination": "/image-cache", "RW": True})
    host_config = dict(limits, PortBindings=port_bindings) if mode != "unapplied_limits" else {}
    if mode != "relay_missing_publish_all":
        host_config["PublishAllPorts"] = mode == "relay_publish_all"
    containers[container_id] = {
        "Id": container_id,
        "Image": args[marker + 1],
        "Config": {"Labels": labels, "Env": [f"{key}={value}" for key, value in env.items()]},
        "Name": "/" + name,
        "NetworkSettings": {"Networks": attachments, "Ports": port_bindings},
        "HostConfig": host_config,
        "Mounts": mounts,
        "State": {"Running": running,
                  "Status": "running" if running else "exited",
                  "ExitCode": 7 if mode == "one_shot_failure" else 0},
    }
    state_path.write_text(json.dumps(containers))
    if mode == "unconfirmed" and generation[0] == "b":
        sys.exit(2)
    print(container_id)
elif args[:3] == ["container", "inspect", "--format"]:
    assert args[4] == "--" and "Config.Env" not in args[3]
    container = containers.get(args[5])
    if container is None:
        sys.exit(1)
    if mode == "changed_identity":
        container["Config"]["Labels"]["io.handy.generation"] = "expired"
    evidence = dict(container, Config={"Labels": container["Config"]["Labels"]})
    gateway_probe = root / "gateway-mount-inspected"
    late_gateway_drift = mode == "gateway_mount_drift" and gateway_probe.exists()
    if mode == "gateway_mount_drift":
        gateway_probe.touch()
    if (root / "unexpected-observed-volume").is_file() or late_gateway_drift:
        evidence["Mounts"] = [*evidence["Mounts"], {"Type": "volume", "Name": "unknown-volume",
                              "Source": "/opaque-unknown", "Destination": "/unreviewed", "RW": True}]
    print(json.dumps(evidence))
elif args[:5] == ["container", "stop", "--time", "3", "--"]:
    if mode.startswith("stop_timeout"):
        # Keep the stop pending past the real per-command deadline.
        time.sleep(30)
    containers[args[5]]["State"]["Running"] = False
    state_path.write_text(json.dumps(containers))
elif args[:3] == ["container", "wait", "--"]:
    container = containers[args[3]]
    if mode == "stop_timeout_exit_confirmed":
        container["State"].update(Running=False, Status="exited", ExitCode=137)
        state_path.write_text(json.dumps(containers))
    elif mode != "stop_timeout_exit_unconfirmed":
        raise AssertionError(mode)
    print(137)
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
