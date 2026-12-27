"""Owner-approved pinned offline ACP handshake; disposable Linux CI only."""
import hashlib
import importlib.util
import io
import json
import os
from pathlib import Path, PurePosixPath
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import uuid

ROOT = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("isolation_fixture", ROOT.parent / "isolation" / "run.py")
assert spec and spec.loader
isolation = importlib.util.module_from_spec(spec)
spec.loader.exec_module(isolation)
LocalDocker = isolation.LocalDocker
IMAGE_ID = isolation.IMAGE_ID
CONTAINER_ID = isolation.CONTAINER_ID

TAG = "v2.6.7"
ASSET = "opencode-linux-x64.tar.gz"
URL = f"https://github.com/anomalyco/opencode/releases/download/{TAG}/{ASSET}"
DIGEST = "528ca8f31e1260ac12e3a1898227637fec5254fd0286f0b56dbe740b8ba87217"
MIB = 1024 * 1024
MAX_ARCHIVE = 160 * MIB
MAX_EXPANDED = 1024 * MIB
MAX_MEMBER = 768 * MIB
MAX_ENTRIES = 128
LIBRARY = re.compile(r"[A-Za-z0-9_.+-]+\.so(?:\.[A-Za-z0-9_.+-]+)?")
LINKER = "/lib64/ld-linux-x86-64.so.2"
LIBDIR = "/lib/x86_64-linux-gnu"
SYSTEM_DIRS = (Path("/usr/lib/x86_64-linux-gnu"), Path("/usr/lib64"))
MEMORY = 1024 * MIB
PIDS = 128


def require(ok, description):
    if not ok:
        raise RuntimeError(description)


def checked(command, env, timeout=30):
    # No user/provider secrets or raw peer messages in env or output.
    result = subprocess.run(command, env=env, capture_output=True, timeout=timeout)
    if result.returncode:
        detail = result.stderr.decode("utf-8", "replace")
        if env.get("GH_TOKEN"):
            detail = detail.replace(env["GH_TOKEN"], "[redacted]")
        detail = detail[-1200:].strip()
        raise RuntimeError(f"{Path(command[0]).name} failed ({result.returncode}): {detail}")
    return result.stdout.decode("utf-8", "replace")


def sha256(path):
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def fetch_and_verify(directory, env, ci_token):
    """Preflight verified release using only owner-approved ephemeral CI token."""
    clean = dict(env, GH_CONFIG_DIR=str(directory / "gh-empty"),
                 GH_PROMPT_DISABLED="1", GH_NO_UPDATE_NOTIFIER="1")
    Path(clean["GH_CONFIG_DIR"]).mkdir()
    gh = shutil.which("gh", path=env["PATH"])
    curl = shutil.which("curl", path=env["PATH"])
    require(gh is not None and curl is not None, "preinstalled gh/curl unavailable")
    version = checked([gh, "--version"], clean)
    match = re.search(r"gh version (\d+)\.(\d+)\.(\d+)", version)
    require(match and tuple(map(int, match.groups())) >= (2, 93, 0),
            "gh release verifier too old (requires patched >=2.93.0)")
    require(bool(ci_token), "short-lived read-only GitHub Actions verification token required")
    verify_env = dict(clean, GH_TOKEN=ci_token)
    checked([gh, "release", "verify", TAG, "-R", "anomalyco/opencode"], verify_env, 90)
    print("PASS: signed immutable release attestation verified with CI read-only token", flush=True)
    target = directory / ASSET
    checked([curl, "--fail", "--silent", "--show-error", "--location",
             "--proto", "=https", "--proto-redir", "=https",
             "--max-time", "180", "--max-filesize", str(MAX_ARCHIVE),
             "--output", str(target), URL], clean, 190)
    require(0 < target.stat().st_size <= MAX_ARCHIVE, "unexpected archive length")
    require(sha256(target) == DIGEST, "OpenCode archive SHA-256 mismatch")
    checked([gh, "release", "verify-asset", TAG, str(target), "-R",
             "anomalyco/opencode"], verify_env, 90)
    verify_env.pop("GH_TOKEN")
    print("PASS: pinned archive SHA-256 and signed release asset verified", flush=True)
    return target


def extract_executable(archive, target):
    """Read only one exact basename; never use tar.extract/extractall."""
    paths = set()
    total = 0
    selected = False
    with tarfile.open(archive, "r|gz") as bundle:
        for index, member in enumerate(bundle, 1):
            require(index <= MAX_ENTRIES, "archive entry budget")
            name = member.name
            path = PurePosixPath(name)
            require(0 < len(name) <= 512 and not path.is_absolute()
                    and ".." not in path.parts and "\\" not in name
                    and all(ord(char) >= 32 and ord(char) != 127 for char in name),
                    "unsafe archive path")
            require(path not in paths, "duplicate archive path")
            paths.add(path)
            require(member.isdir() or (member.isreg() and not member.sparse),
                    "nonregular archive entry")
            require(0 <= member.size <= MAX_MEMBER, "archive member cap")
            total += member.size
            require(total <= MAX_EXPANDED, "archive expanded cap")
            if member.isreg() and path.name == "opencode":
                require(not selected and member.size > 0, "ambiguous/empty executable")
                source = bundle.extractfile(member)
                require(source is not None, "missing executable bytes")
                with source, target.open("xb") as output:
                    shutil.copyfileobj(source, output, length=MIB)
                require(target.stat().st_size == member.size, "truncated executable")
                selected = True
    require(selected, "release archive has no exact opencode executable")
    with target.open("rb") as handle:
        require(handle.read(4) == b"\x7fELF", "expected ELF executable")
    target.chmod(0o555)
    print(f"PASS: selected one ELF executable from {len(paths)} safe archive entries", flush=True)


def system_library(path):
    actual = path.resolve(strict=True)
    require(actual.is_file() and any(actual.is_relative_to(root) for root in SYSTEM_DIRS),
            "runtime library must be preinstalled in trusted system directory")
    return actual


def read_elf(path, env):
    readelf = shutil.which("readelf", path=env["PATH"])
    require(readelf is not None, "preinstalled readelf required")
    text = checked([readelf, "-h", "-l", "-d", "-W", str(path)], env)
    require("ELF64" in text and "Advanced Micro Devices X86-64" in text,
            "non-Linux x86-64 ELF")
    interpreters = re.findall(r"\[Requesting program interpreter: ([^\]]+)\]", text)
    require(len(interpreters) <= 1 and all(v == LINKER for v in interpreters),
            "unsupported ELF interpreter")
    needed = re.findall(r"\(NEEDED\).*Shared library: \[([^\]]+)\]", text)
    require(all(LIBRARY.fullmatch(name) for name in needed),
            "unsafe library dependency name")
    return interpreters, needed


def runtime_libraries(executable, env):
    # No ldd, no execution before provenance/sandbox. Only exact ELF NEEDED
    # transitives searched in known local system directories.
    result = {}
    interpreters, needed = read_elf(executable, env)
    if interpreters:
        result[LINKER] = system_library(Path(LINKER))
        _, extra = read_elf(result[LINKER], env)
        needed += extra
    visited = set()
    while needed:
        name = needed.pop()
        if name in visited:
            continue
        visited.add(name)
        require(len(visited) <= 64, "runtime dependency count")
        located = Path(LIBDIR) / name
        require(located.is_file(), "required preinstalled runtime library unavailable: " + name)
        actual = system_library(located)
        result[f"{LIBDIR}/{name}"] = actual
        _, extra = read_elf(actual, env)
        needed.extend(extra)
    require(sum(path.stat().st_size for path in result.values()) <= 256 * MIB,
            "runtime dependency byte cap")
    print(f"PASS: selected {len(result)} existing ELF runtime files; no external runtime install", flush=True)
    return result


def scratch_archive(executable, libraries, target):
    entries = {"/opencode": executable, **libraries}
    directories = {"workspace", "tmp", "etc"}
    for file in entries:
        directories.update(str(parent).lstrip("/") for parent in PurePosixPath(file).parents
                           if str(parent) != "/")
    with tarfile.open(target, "w", format=tarfile.USTAR_FORMAT) as tar:
        for name in sorted(directories):
            entry = tarfile.TarInfo(name)
            entry.type = tarfile.DIRTYPE
            entry.mode = 0o755
            tar.addfile(entry)
        for name, path in sorted(entries.items()):
            entry = tarfile.TarInfo(name.lstrip("/"))
            entry.size = path.stat().st_size
            entry.mode = 0o555
            with path.open("rb") as data:
                tar.addfile(entry, data)
        # Original synthetic numeric identity, no host account/config copy.
        for name, data in {
            "etc/passwd": b"agent:x:65532:65532:Offline Agent:/tmp:/nonexistent\n",
            "etc/group": b"agent:x:65532:\n",
        }.items():
            entry = tarfile.TarInfo(name)
            entry.size = len(data)
            entry.mode = 0o444
            tar.addfile(entry, io.BytesIO(data))


def create_args(name, image, workspace, command, interactive):
    result = [
        "container", "create", "--pull=never", "--name", name,
        "--network=none", "--ipc=private", "--cgroupns=private",
        "--user=65532:65532", "--cap-drop=ALL",
        "--security-opt=no-new-privileges=true", "--read-only",
        f"--pids-limit={PIDS}", "--memory=1g", "--memory-swap=1g", "--cpus=1.0",
        "--ulimit", "nofile=256:256", "--ulimit", "core=0:0",
        "--log-driver=local", "--log-opt", "max-size=1m", "--log-opt", "max-file=1",
        "--log-opt", "compress=false",
        "--tmpfs", "/tmp:rw,nosuid,nodev,noexec,size=64m,mode=1777",
        "--mount", f"type=bind,source={workspace},target=/workspace,readonly",
        "--workdir=/workspace",
        "--env", "HOME=/tmp", "--env", "XDG_CONFIG_HOME=/tmp/config",
        "--env", "XDG_DATA_HOME=/tmp/data", "--env", "XDG_CACHE_HOME=/tmp/cache",
        "--env", "XDG_STATE_HOME=/tmp/state",
        "--env", "OPENCODE_DISABLE_AUTOUPDATE=1",
        "--env", "OPENCODE_DISABLE_MODELS_FETCH=1",
    ]
    if interactive:
        result.extend(["--interactive", "--attach=stdin", "--attach=stdout", "--attach=stderr"])
    return result + [image, "/opencode", command]


def validate_container(info, workspace, command, interactive):
    host = info["HostConfig"]
    cfg = info["Config"]
    require(host["NetworkMode"] == "none" and host["ReadonlyRootfs"]
            and not host["Privileged"] and host["IpcMode"] == "private"
            and host["PidMode"] in ("", "private") and host["CgroupnsMode"] == "private",
            "unsafe network/namespace/rootfs settings")
    require({v.removeprefix("CAP_") for v in host["CapDrop"]} == {"ALL"}
            and not host.get("CapAdd")
            and any(opt in ("no-new-privileges", "no-new-privileges=true")
                    for opt in host["SecurityOpt"]), "unsafe capabilities")
    require(host["PidsLimit"] == PIDS and host["Memory"] == MEMORY
            and host["MemorySwap"] == MEMORY and host["NanoCpus"] == 1_000_000_000,
            "resource limits")
    require(host["LogConfig"]["Type"] == "local"
            and host["LogConfig"]["Config"] == {"max-size": "1m", "max-file": "1", "compress": "false"},
            "bounded container logs")
    require(host["Tmpfs"] == {"/tmp": "rw,nosuid,nodev,noexec,size=64m,mode=1777"}
            and not host.get("PortBindings") and not host.get("PublishAllPorts"),
            "unsafe scratch/ports")
    require(cfg["User"] == "65532:65532" and cfg["WorkingDir"] == "/workspace"
            and cfg["Cmd"] == ["/opencode", command] and not cfg.get("Entrypoint")
            and cfg["OpenStdin"] == interactive and not cfg["Tty"]
            and (not interactive or (cfg["AttachStdin"] and cfg["StdinOnce"])),
            "unsafe agent identity/command")
    allowed = {"PATH", "HOME", "XDG_CONFIG_HOME", "XDG_DATA_HOME",
               "XDG_CACHE_HOME", "XDG_STATE_HOME", "OPENCODE_DISABLE_AUTOUPDATE",
               "OPENCODE_DISABLE_MODELS_FETCH"}
    require(all(var.split("=", 1)[0] in allowed for var in cfg["Env"]),
            "unexpected environment in agent")
    mounts = [m for m in info["Mounts"] if m["Type"] != "tmpfs"]
    require(len(mounts) == 1 and mounts[0]["Type"] == "bind"
            and Path(mounts[0]["Source"]) == workspace
            and mounts[0]["Destination"] == "/workspace" and not mounts[0]["RW"],
            "unexpected host mount")


def validate_version_output(log):
    # The tagged CLI delegates --version to Effect's CLI runtime; it may
    # include the program name or render on stderr. Only a standalone
    # exact version line is evidence, never a loose substring in a log.
    clean = re.sub(r"\x1b\[[0-9;]*m", "", log)
    pattern = re.compile(
        r"(?i)(?:opencode(?: version)?[ :]+)?v?(\d{1,3}\.\d{1,3}\.\d{1,3})(?:[ ]+(?:\(latest\)|latest))?"
    )
    versions = [match.group(1) for line in clean.splitlines()
                if (match := pattern.fullmatch(line.strip()))]
    if versions != [TAG.removeprefix("v")]:
        # Report only recognized version-shaped tokens, not arbitrary peer
        # text, control escapes or paths (no model or credentials were used).
        candidates = sorted(set(re.findall(r"(?<![\w.])v?(\d{1,3}\.\d{1,3}\.\d{1,3})(?![\w.])", clean)))[:6]
        raise RuntimeError("unexpected OpenCode version output; standalone matches="
                           + str(versions[:6]) + "; candidate versions=" + str(candidates)
                           + f"; output bytes={len(log.encode('utf-8'))}")


def version_failure(log):
    """Classify a bounded no-credentials version probe without printing logs."""
    missing = re.search(r"error while loading shared libraries: ([A-Za-z0-9_.+-]+):", log)
    if missing and len(missing.group(1)) <= 128 and LIBRARY.fullmatch(missing.group(1)):
        return "missing runtime library " + missing.group(1)
    lowered = log.lower()
    for pattern, label in (
        ("permission denied", "permission denied"),
        ("read-only file system", "write against readonly root"),
        ("no such file or directory", "missing runtime file"),
        ("out of memory", "memory limit"),
        ("illegal instruction", "incompatible CPU instruction"),
        ("broken pipe", "broken pipe during output"),
        ("epipe", "broken pipe during output"),
    ):
        if pattern in lowered:
            return label
    return "unclassified runtime failure (raw output withheld)"


def run(probe, directory, ci_token):
    docker = LocalDocker(directory)
    require(docker.run("info", "--format", "{{.OSType}}") == "linux", "Linux Docker unavailable")
    archive = fetch_and_verify(directory, docker.env, ci_token)
    del ci_token
    executable = directory / "opencode"
    extract_executable(archive, executable)
    libraries = runtime_libraries(executable, docker.env)
    rootfs = directory / "scratch.tar"
    scratch_archive(executable, libraries, rootfs)
    workspace = directory / "workspace"
    workspace.mkdir(mode=0o755)
    image = None
    names = []
    try:
        with rootfs.open("rb") as stream:
            image = docker.run("image", "import", "-", stdin=stream, timeout=90)
        require(IMAGE_ID.fullmatch(image), "invalid scratch image ID")

        def create(command, interactive=False):
            name = "axon-opencode-" + uuid.uuid4().hex
            names.append(name)
            cid = docker.run(*create_args(name, image, workspace, command, interactive))
            require(CONTAINER_ID.fullmatch(cid), "invalid container ID")
            validate_container(docker.inspect(cid), workspace, command, interactive)
            return cid

        version_id = create("--version")
        docker.run("container", "start", version_id)
        exit_code = docker.run("container", "wait", version_id)
        if exit_code != "0":
            logs = docker.run("container", "logs", version_id, include_stderr=True)
            raise RuntimeError(f"version probe exited {exit_code}: {version_failure(logs)}")
        version = docker.run("container", "logs", version_id, include_stderr=True)
        validate_version_output(version)
        print("PASS: actual container binary reports OpenCode " + TAG, flush=True)

        cid = create("acp", True)
        # Actual Axon Rust stdio adapter on Docker's attached stdin/stdout.
        # Explicitly propagate only the two public CI flags into trusted probe.
        env = dict(docker.env, RUNNER_ENVIRONMENT="github-hosted", GITHUB_ACTIONS="true")
        require(docker.binary in ("/usr/bin/docker", "/usr/local/bin/docker"),
                "unexpected local Docker executable")
        try:
            subprocess.run([str(probe), docker.binary, str(docker.config), cid],
                           env=env, check=True, timeout=90)
        finally:
            state = docker.inspect(cid)["State"]
            if state["Running"]:
                docker.run("container", "kill", "--signal=KILL", cid)
                docker.run("container", "wait", cid)
            state = docker.inspect(cid)["State"]
            require(not state["Running"] and state["Pid"] == 0, "agent container still running")
            print(f"ACP fixture stopped: container exit code {state['ExitCode']}", flush=True)
            if state["ExitCode"] != 0:
                logs = docker.run("container", "logs", cid, include_stderr=True)
                print("ACP exit classification: " + version_failure(logs), flush=True)
        require(state["ExitCode"] == 0, "agent container exited nonzero after handshake")
        print("PASS: ACP fixture container stopped cleanly; no provider call", flush=True)
        require(not list(workspace.iterdir()), "synthetic workspace unexpectedly changed")
    finally:
        failures = []
        for name in reversed(names):
            try:
                if docker.run("container", "ls", "--all", "--filter",
                              f"name=^/{name}$", "--format", "{{.ID}}"):
                    docker.run("container", "rm", "--force", name)
            except Exception as error:
                failures.append(str(error))
        if image and IMAGE_ID.fullmatch(image):
            try:
                docker.run("image", "rm", image)
            except Exception as error:
                failures.append(str(error))
        require(not failures, "cleanup failed: " + "; ".join(failures))


def main():
    require(os.environ.get("GITHUB_ACTIONS") == "true"
            and os.environ.get("RUNNER_ENVIRONMENT") == "github-hosted"
            and os.environ.get("RUNNER_OS") == "Linux" and os.geteuid() != 0,
            "disposable GitHub-hosted nonroot Linux CI required")
    require(len(sys.argv) == 2, "need trusted Axon probe binary path")
    probe = Path(sys.argv[1]).resolve(strict=True)
    require(probe.is_file() and probe.name == "opencode_offline_probe",
            "expected trusted compiled Axon probe")
    # Remove from parent environment at entry; only the two verified gh
    # subprocesses receive this ephemeral token through a separate env map.
    ci_token = os.environ.pop("GH_TOKEN", None)
    require(bool(ci_token), "approved CI release-verification token missing")
    with tempfile.TemporaryDirectory(prefix="axon-opencode-offline-", dir="/tmp") as tmp:
        run(probe, Path(tmp), ci_token)


if __name__ == "__main__":
    main()
