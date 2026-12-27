"""Offline process-isolation evidence on disposable GitHub-hosted Ubuntu only.

No Docker registry images, installs, credentials, provider calls, arbitrary
executables or external network. Do not run this on a user's machine.
"""
import io
import json
import os
from pathlib import Path
import re
import shutil
import socket
import subprocess
import sys
import tarfile
import tempfile
import time
import uuid

ROOT = Path(__file__).resolve().parent
MIB = 1024 * 1024
TRUSTED_PATH = "/usr/local/bin:/usr/bin:/bin"
IMAGE_ID = re.compile(r"sha256:[0-9a-f]{64}")
CONTAINER_ID = re.compile(r"[0-9a-f]{64}")


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def fixture_archive(binary: Path, dest: Path):
    """Construct a local scratch filesystem with original fixture only."""
    with tarfile.open(dest, "w", format=tarfile.USTAR_FORMAT) as archive:
        for directory in ("workspace", "tmp"):
            entry = tarfile.TarInfo(directory)
            entry.type = tarfile.DIRTYPE
            entry.mode = 0o755
            archive.addfile(entry)
        for name, data, mode in (
            ("probe", binary.read_bytes(), 0o555),
            ("root-write-canary", b"synthetic", 0o666),
        ):
            entry = tarfile.TarInfo(name)
            entry.mode = mode
            entry.size = len(data)
            archive.addfile(entry, io.BytesIO(data))


def create_args(name, image, workspace, port, mode, namespaces, outside, lease=None):
    supervision = [] if lease is None else [
        "--interactive", "--label", f"org.axon.lease={lease}",
        "--log-driver=local", "--log-opt=max-size=1m",
        "--log-opt=max-file=1", "--log-opt=compress=false",
    ]
    return [
        "container", "create", "--pull=never", "--name", name,
        "--network=none", "--ipc=private", "--cgroupns=private",
        "--user=65532:65532", "--cap-drop=ALL",
        "--security-opt=no-new-privileges=true", "--read-only",
        "--pids-limit=32", "--memory=64m", "--memory-swap=64m", "--cpus=0.5",
        "--ulimit", "nofile=64:64", "--ulimit", "core=0:0",
        "--tmpfs", "/tmp:rw,nosuid,nodev,noexec,size=4m,mode=1777",
        "--mount", f"type=bind,source={workspace},target=/workspace,readonly",
        "--env", "HOME=/tmp", "--env", f"AXON_LOOPBACK_PORT={port}",
        *supervision, image, "/probe", mode, *namespaces, str(outside),
    ]


def validate_config(inspect, workspace):
    host = inspect["HostConfig"]
    require(host["NetworkMode"] == "none", "network isolation config")
    require(host["IpcMode"] == "private", "IPC isolation config")
    require(host["CgroupnsMode"] == "private", "cgroup namespace config")
    require(host["PidMode"] in ("", "private"), "PID isolation config")
    require(host["ReadonlyRootfs"] and not host["Privileged"], "readonly/nonprivileged config")
    require(host["PidsLimit"] == 32 and host["Memory"] == 64 * MIB
            and host["MemorySwap"] == 64 * MIB and host["NanoCpus"] == 500_000_000,
            "bounded resources config")
    require({v.removeprefix("CAP_") for v in host["CapDrop"]} == {"ALL"}
            and not host.get("CapAdd"), "capability config")
    require(any(s in ("no-new-privileges", "no-new-privileges=true")
                for s in host["SecurityOpt"]), "no-new-privileges config")
    require(not host.get("PortBindings") and not host.get("PublishAllPorts"),
            "no published ports")
    require(host["Tmpfs"] == {"/tmp": "rw,nosuid,nodev,noexec,size=4m,mode=1777"},
            "bounded scratch config")
    require(inspect["Config"]["User"] == "65532:65532", "nonroot config")
    require(all(not env.startswith("AXON_HOST_CANARY=") for env in inspect["Config"]["Env"]),
            "no synthetic host environment leak")
    mounts = [m for m in inspect["Mounts"] if m["Type"] != "tmpfs"]
    require(len(mounts) == 1 and mounts[0]["Type"] == "bind"
            and Path(mounts[0]["Source"]) == workspace
            and mounts[0]["Destination"] == "/workspace" and not mounts[0]["RW"],
            "only synthetic readonly workspace mounted")
    require(all(m["Type"] != "tmpfs" or m["Destination"] == "/tmp"
                for m in inspect["Mounts"]), "no extra tmpfs mounts")


class LocalDocker:
    def __init__(self, directory):
        self.directory = directory
        self.config = directory / "docker-config"
        self.config.mkdir()
        self.env = {
            "PATH": TRUSTED_PATH, "HOME": str(directory),
            "LANG": "C", "AXON_HOST_CANARY": "synthetic-test-only",
        }
        self.binary = shutil.which("docker", path=TRUSTED_PATH)
        require(self.binary is not None, "preinstalled Docker CLI unavailable")

    def run(self, *args, stdin=None, timeout=15, include_stderr=False):
        result = subprocess.run(
            [self.binary, "--config", str(self.config),
             "--host", "unix:///var/run/docker.sock", *args],
            stdin=stdin, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            env=self.env, timeout=timeout, check=False,
        )
        output = result.stdout.decode("utf-8", "replace").strip()
        if result.returncode:
            detail = result.stderr.decode("utf-8", "replace")[-2000:].strip()
            raise RuntimeError(f"Docker {args[0]} failed ({result.returncode}): {detail}")
        if include_stderr and result.stderr:
            output += "\n" + result.stderr.decode("utf-8", "replace").strip()
        return output

    def inspect(self, cid):
        return json.loads(self.run("container", "inspect", cid))[0]


def process_start(pid):
    try:
        data = Path(f"/proc/{pid}/stat").read_text()
    except FileNotFoundError:
        return None
    return data.rsplit(") ", 1)[1].split()[19]


def wait_until(predicate, description, seconds=10):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        if predicate():
            return
        time.sleep(0.1)
    raise RuntimeError(description)


def probe(directory, supervisor):
    docker = LocalDocker(directory)
    require(docker.run("info", "--format", "{{.OSType}}") == "linux",
            "local Linux daemon unavailable")
    print(docker.run("version", "--format", "Docker {{.Server.Version}}"), flush=True)
    workspace = directory / "workspace"
    workspace.mkdir(mode=0o755)
    source = workspace / "input"
    source.write_text("inside")
    source.chmod(0o666)
    outside = directory / "outside-canary"
    outside.write_text("synthetic outside")
    outside.chmod(0o666)
    (workspace / "escape").symlink_to(outside)
    binary = directory / "probe"
    compiler = shutil.which("gcc", path=TRUSTED_PATH)
    require(compiler is not None, "preinstalled C compiler unavailable")
    subprocess.run(
        [compiler, "-std=c11", "-Wall", "-Wextra", "-Werror", "-O2", "-static",
         str(ROOT / "probe.c"), "-o", str(binary)],
        env=docker.env, check=True, timeout=30,
    )
    archive = directory / "fixture.tar"
    fixture_archive(binary, archive)
    image = None
    containers = []
    leases = {}
    namespaces = [os.readlink(f"/proc/self/ns/{kind}") for kind in ("pid", "net", "mnt")]

    # Host-only ephemeral loopback listener; no external endpoint.
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as host:
        host.bind(("127.0.0.1", 0))
        host.listen(4)
        port = host.getsockname()[1]
        with socket.create_connection(("127.0.0.1", port), timeout=2):
            client, _ = host.accept()
            client.close()
        try:
            with archive.open("rb") as stream:
                image = docker.run("image", "import", "-", stdin=stream, timeout=30)
            require(IMAGE_ID.fullmatch(image), "unexpected local image identifier")

            def create(mode):
                name = "axon-isolation-" + uuid.uuid4().hex
                # Register generated name before create, so timeout cleanup
                # can address exactly this fixture, never other containers.
                containers.append(name)
                lease = name.removeprefix("axon-isolation-") if mode.startswith("supervisor-") else None
                cid = docker.run(*create_args(name, image, workspace, port,
                                              mode, namespaces, outside, lease))
                require(CONTAINER_ID.fullmatch(cid), "unexpected container identifier")
                info = docker.inspect(cid)
                validate_config(info, workspace)
                if lease is not None:
                    require(info["Config"]["Labels"].get("org.axon.lease") == lease
                            and info["Config"]["OpenStdin"] and not info["Config"]["Tty"],
                            "supervisor lease and stdin")
                    require(info["HostConfig"]["LogConfig"] == {
                        "Type": "local", "Config": {
                            "max-size": "1m", "max-file": "1", "compress": "false"}},
                        "bounded fixture logging")
                    leases[cid] = lease
                return cid

            cid = create("check")
            docker.run("container", "start", cid)
            exit_code = docker.run("container", "wait", cid)
            logs = docker.run("container", "logs", cid, include_stderr=True)
            require(exit_code == "0" and logs.startswith("PASS:"), "isolation fixture failed: " + logs)
            print(logs, flush=True)
            require(source.read_text() == "inside" and outside.read_text() == "synthetic outside",
                    "synthetic fixtures changed on host")

            cid = create("teardown")
            docker.run("container", "start", cid)
            wait_until(lambda: docker.run("container", "logs", cid) == "READY",
                       "descendant failed to start")
            top = docker.run("container", "top", cid, "-eo", "pid")
            pids = [int(row.strip()) for row in top.splitlines()[1:]]
            require(len(set(pids)) == 2 and all(p > 1 for p in pids),
                    "fixture parent and descendant not both observed")
            identities = {p: process_start(p) for p in pids}
            require(all(t is not None for t in identities.values()), "host process evidence missing")
            docker.run("container", "kill", "--signal=KILL", cid)
            require(docker.run("container", "wait", cid) == "137", "unexpected cancellation result")
            state = docker.inspect(cid)["State"]
            require(not state["Running"] and state["Pid"] == 0, "container still running")
            wait_until(lambda: all(process_start(p) != stamp for p, stamp in identities.items()),
                       "fixture process identity still present after teardown")
            print("PASS: parent and descendant observed, killed, and gone", flush=True)
            # The independently supervised ACP worker uses the same isolated
            # image, never a registry/provider or actual user data.
            env = dict(docker.env, GITHUB_ACTIONS="true",
                       RUNNER_ENVIRONMENT="github-hosted", RUNNER_OS="Linux")

            def supervisor_args(cid, mode):
                # New empty config per invocation; no user's Docker context,
                # registry credentials or config left by another CLI command.
                config = directory / ("axon-isolation-" + uuid.uuid4().hex) / "docker-config"
                config.mkdir(parents=True)
                return [str(supervisor), docker.binary, str(config),
                        cid, leases[cid], mode]

            cid = create("supervisor-normal")
            wrong = supervisor_args(cid, "normal")
            wrong[4] = "0" * 32 if leases[cid] != "0" * 32 else "1" * 32
            bad = subprocess.run(wrong, env=env, capture_output=True, timeout=15, check=False)
            require(bad.returncode != 0 and b"InvalidLease" in bad.stderr
                    and docker.inspect(cid)["State"]["Status"] == "created",
                    "wrong supervisor ownership label must not start or clean up the container")
            result = subprocess.run(supervisor_args(cid, "normal"),
                                    env=env, capture_output=True, timeout=35, check=False)
            require(result.returncode == 0 and result.stdout.startswith(
                b"PASS: ACP handshake; EOF drain and both exits verified"),
                "supervisor clean handshake failed: " + result.stderr.decode("utf-8", "replace")[-500:])
            state = docker.inspect(cid)["State"]
            require(not state["Running"] and state["Pid"] == 0 and state["ExitCode"] == 0,
                    "normal supervisor process not cleanly stopped")
            print(result.stdout.decode("ascii").strip(), flush=True)

            cid = create("supervisor-hang")
            started = time.monotonic()
            proc = subprocess.Popen(supervisor_args(cid, "hang"),
                                    env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
            try:
                wait_until(lambda: docker.run("container", "logs", cid, include_stderr=True).strip() == "READY",
                           "supervised descendant failed to start", seconds=6)
                top = docker.run("container", "top", cid, "-eo", "pid")
                pids = [int(row.strip()) for row in top.splitlines()[1:]]
                require(len(set(pids)) == 2 and all(p > 1 for p in pids),
                        "supervised parent/descendant not both observed")
                identities = {p: process_start(p) for p in pids}
                require(all(t is not None for t in identities.values()),
                        "supervised process identity missing")
                stdout, stderr = proc.communicate(timeout=30)
                require(proc.returncode == 0 and stdout.startswith(
                    b"PASS: independent ACP deadline; lease removed, attach reaped, worker joined"),
                    "supervisor deadline failed: " + stderr.decode("utf-8", "replace")[-500:])
                require(time.monotonic() - started < 25, "supervisor wall/cleanup budget exceeded")
                require(not docker.run("container", "ls", "--all", "--no-trunc",
                                       "--filter", f"id={cid}", "--format", "{{.ID}}"),
                        "supervised container still exists")
                wait_until(lambda: all(process_start(p) != stamp for p, stamp in identities.items()),
                           "supervised process identity remains after deadline")
                print(stdout.decode("ascii").strip(), flush=True)
                print("PASS: supervised blocked worker and observed descendant gone", flush=True)
            finally:
                if proc.poll() is None:
                    proc.kill()
                    proc.wait(timeout=5)

        finally:
            # Only the exact random fixture names and imported image. No prune,
            # no credential persistence, and no existing image/container removal.
            failures = []
            for name in reversed(containers):
                try:
                    if docker.run("container", "ls", "--all",
                                  "--filter", f"name=^/{name}$", "--format", "{{.ID}}"):
                        docker.run("container", "rm", "--force", name)
                except Exception as error:
                    failures.append(str(error))
            if image and IMAGE_ID.fullmatch(image):
                try:
                    docker.run("image", "rm", image)
                except Exception as error:
                    failures.append(str(error))
            require(not failures, "fixture cleanup failed: " + "; ".join(failures))


def main():
    require(os.environ.get("GITHUB_ACTIONS") == "true"
            and os.environ.get("RUNNER_ENVIRONMENT") == "github-hosted"
            and os.environ.get("RUNNER_OS") == "Linux",
            "actual disposable GitHub-hosted Linux runner required; no local fallback")
    require(os.geteuid() != 0, "run as ordinary CI user, never sudo")
    require(len(sys.argv) == 2 and sys.argv[1] == "target/debug/examples/supervised_acp_fixture",
            "exact built supervisor fixture required")
    supervisor = Path(sys.argv[1]).resolve()
    require(supervisor.is_file(), "built supervisor fixture missing")
    with tempfile.TemporaryDirectory(prefix="axon-isolation-") as tmp:
        probe(Path(tmp), supervisor)


if __name__ == "__main__":
    main()
