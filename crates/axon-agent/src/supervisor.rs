//! Linux, one-use lifecycle supervision for a trusted host-created and
//! policy-inspected offline container. Not a sandbox factory or provider
//! authorization. Never expose this API or Docker access to the agent.
use crate::stdio::StdioClient;
use serde_json::Value;
use std::io::{self, Read};
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const TICK: Duration = Duration::from_millis(10);
const CONTROL: Duration = Duration::from_secs(5);
const REAP: Duration = Duration::from_secs(3);
const OUTPUT_LIMIT: usize = 512;
const TAIL_LIMIT: usize = 1 << 20;
const MAX_WALL: Duration = Duration::from_secs(120);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    InvalidLease,
    Preflight,
    Spawn,
    Worker,
    TailLimit,
    AttachmentExit,
    ContainerExit,
    TimedOut,
    Cancelled,
    CleanupUnverified,
}

/// Explicit trusted-owner hard cancellation. No protocol callback can obtain
/// this token; cancellation removes the exact owned sandbox independently.
#[derive(Clone, Default)]
pub struct Cancellation(Arc<AtomicBool>);
impl Cancellation {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

fn lowercase_hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn reap(child: &mut Child) -> bool {
    if matches!(child.try_wait(), Ok(Some(_))) {
        return true;
    }
    let _ = child.kill();
    let until = Instant::now() + REAP;
    while Instant::now() < until {
        if matches!(child.try_wait(), Ok(Some(_))) {
            return true;
        }
        thread::sleep(TICK);
    }
    false
}

fn finish<T>(handle: JoinHandle<T>) -> Option<T> {
    let until = Instant::now() + REAP;
    while !handle.is_finished() && Instant::now() < until {
        thread::sleep(TICK);
    }
    if handle.is_finished() {
        handle.join().ok()
    } else {
        None
    }
}

/// Retains at most the cap plus one byte to detect overflow, no raw logging.
/// Docker control commands and their local attachment are trusted host tools,
/// not commands supplied by peer messages.
fn bounded_control(command: Command) -> Result<String, Failure> {
    bounded_control_limit(command, OUTPUT_LIMIT)
}

fn bounded_control_limit(mut command: Command, cap: usize) -> Result<String, Failure> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| Failure::Preflight)?;
    let Some(stdout) = child.stdout.take() else {
        return Err(if reap(&mut child) {
            Failure::Preflight
        } else {
            Failure::CleanupUnverified
        });
    };
    let reader = thread::Builder::new().spawn(move || {
        let mut data = Vec::with_capacity(cap + 1);
        stdout.take((cap + 1) as u64).read_to_end(&mut data)?;
        Ok::<_, io::Error>(data)
    });
    let reader = match reader {
        Ok(reader) => reader,
        Err(_) => {
            return Err(if reap(&mut child) {
                Failure::Preflight
            } else {
                Failure::CleanupUnverified
            })
        }
    };
    let until = Instant::now() + CONTROL;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() < until => thread::sleep(TICK),
            _ => break None,
        }
    };
    let reaped = status.is_some() || reap(&mut child);
    let bytes = finish(reader);
    if !reaped || bytes.is_none() {
        return Err(Failure::CleanupUnverified);
    }
    let bytes = bytes
        .ok_or(Failure::Preflight)?
        .map_err(|_| Failure::Preflight)?;
    if !status.is_some_and(|status| status.success()) || bytes.len() > cap {
        return Err(Failure::Preflight);
    }
    String::from_utf8(bytes).map_err(|_| Failure::Preflight)
}

fn drain_tail(mut stdout: impl Read) -> Result<(), Failure> {
    let mut chunk = [0_u8; 8192];
    let mut remaining = TAIL_LIMIT;
    loop {
        let limit = chunk.len().min(remaining + 1);
        match stdout.read(&mut chunk[..limit]) {
            Ok(0) => return Ok(()),
            Ok(n) if n <= remaining => remaining -= n,
            Ok(_) => return Err(Failure::TailLimit),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return Err(Failure::Worker),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ContainerState {
    Created,
    CleanExit,
    Other,
}

fn state(line: &str, id: &str, lease: &str) -> Result<ContainerState, Failure> {
    let fields: Vec<_> = line.split_ascii_whitespace().collect();
    match fields.as_slice() {
        [actual_id, actual_lease, status, running, pid, code]
            if *actual_id == id && *actual_lease == lease =>
        {
            Ok(match (*status, *running, *pid, *code) {
                ("created", "false", "0", "0") => ContainerState::Created,
                ("exited", "false", "0", "0") => ContainerState::CleanExit,
                _ => ContainerState::Other,
            })
        }
        _ => Err(Failure::InvalidLease),
    }
}

/// The local trusted host must independently create and inspect the container
/// against its full filesystem/network/resource policy, with a fresh random
/// ownership label and fixed exact ID, and grant exclusive one-use ownership.
/// This adapter checks identity/state again before attach; it never accepts
/// peer-provided IDs, mounts, image names, config credentials or commands.
/// A full sandbox factory, daemon recovery and real model opt-in are separate.
pub struct DockerLease {
    docker: PathBuf,
    config: PathBuf,
    id: String,
    lease: String,
}

impl DockerLease {
    pub fn from_inspected(
        docker: &Path,
        config: &Path,
        id: &str,
        lease: &str,
    ) -> Result<Self, Failure> {
        if !matches!(
            docker.to_str(),
            Some("/usr/bin/docker" | "/usr/local/bin/docker")
        ) || !config.is_absolute()
            || config.file_name().and_then(|s| s.to_str()) != Some("docker-config")
            || !lowercase_hex(id, 64)
            || !lowercase_hex(lease, 32)
        {
            return Err(Failure::InvalidLease);
        }
        // Explicit empty local configuration only. Host owns this directory;
        // no user's Docker configuration, contexts or registry secrets.
        if !std::fs::symlink_metadata(config).is_ok_and(|m| m.is_dir())
            || !std::fs::read_dir(config).is_ok_and(|mut entries| entries.next().is_none())
        {
            return Err(Failure::InvalidLease);
        }
        let this = Self {
            docker: docker.into(),
            config: config.into(),
            id: id.into(),
            lease: lease.into(),
        };
        if this.inspect()? != ContainerState::Created {
            return Err(Failure::InvalidLease);
        }
        Ok(this)
    }

    fn command(&self) -> Command {
        host_command(&self.docker, &self.config)
    }

    fn inspect(&self) -> Result<ContainerState, Failure> {
        let mut cmd = self.command();
        cmd.args(["container", "inspect", "--format",
            "{{.Id}} {{index .Config.Labels \"org.axon.lease\"}} {{.State.Status}} {{.State.Running}} {{.State.Pid}} {{.State.ExitCode}}",
            &self.id]);
        let line = bounded_control(cmd)?;
        state(&line, &self.id, &self.lease)
    }

    fn remove_owned(&self) -> bool {
        // Only after successful validated one-use ownership. Full immutable
        // ID, never a basename/name/prefix, prune, or arbitrary signal.
        let mut rm = self.command();
        rm.args(["container", "rm", "--force", &self.id]);
        let removed = bounded_control(rm);
        let mut list = self.command();
        list.args(["container", "ls", "--all", "--no-trunc", "--filter"])
            .arg(format!("id={}", self.id))
            .args(["--format", "{{.ID}}"]);
        // Absence alone is not success if the control CLI itself could not
        // be reaped/verified.
        removed != Err(Failure::CleanupUnverified)
            && bounded_control(list).is_ok_and(|out| out.trim().is_empty())
    }

    /// Blocking host supervisor, never a render/UI handler. The worker may
    /// block on ACP indefinitely; a separate supervisor checks its wall
    /// deadline and removes the exact owned container on any failure. The
    /// deadline excludes bounded cleanup (control/reap budgets). Success
    /// requires normal attachment AND container exit, plus a complete bounded
    /// discard-only EOF drain. Cancellation of a real session is separate.
    /// No automatic retry; CleanupUnverified means do not reuse the runtime
    /// until the trusted host has explicitly recovered it.
    pub fn run<T, F>(self, wall: Duration, work: F) -> Result<T, Failure>
    where
        T: Send + 'static,
        F: for<'a> FnOnce(StdioClient<&'a mut ChildStdout, ChildStdin>) -> Result<T, Failure>
            + Send
            + 'static,
    {
        self.run_cancellable(wall, Cancellation::default(), work)
    }

    pub fn run_cancellable<T, F>(
        self,
        wall: Duration,
        cancellation: Cancellation,
        work: F,
    ) -> Result<T, Failure>
    where
        T: Send + 'static,
        F: for<'a> FnOnce(StdioClient<&'a mut ChildStdout, ChildStdin>) -> Result<T, Failure>
            + Send
            + 'static,
    {
        // Recheck already accepted ownership before touching the container.
        // Any unexpected state means exclusive ownership is not established.
        if self.inspect() != Ok(ContainerState::Created) {
            return Err(Failure::CleanupUnverified);
        }
        if wall.is_zero() || wall > MAX_WALL {
            return Err(if self.remove_owned() {
                Failure::InvalidLease
            } else {
                Failure::CleanupUnverified
            });
        }
        if cancellation.is_cancelled() {
            return Err(if self.remove_owned() {
                Failure::Cancelled
            } else {
                Failure::CleanupUnverified
            });
        }
        let until = Instant::now() + wall;
        let child = self
            .command()
            .args(["container", "start", "--attach", "--interactive", &self.id])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn();
        let mut child = match child {
            Ok(child) => child,
            Err(_) => {
                return Err(if self.remove_owned() {
                    Failure::Spawn
                } else {
                    Failure::CleanupUnverified
                })
            }
        };
        let (Some(stdin), Some(mut stdout)) = (child.stdin.take(), child.stdout.take()) else {
            let removed = self.remove_owned();
            let reaped = reap(&mut child);
            return Err(if removed && reaped {
                Failure::Spawn
            } else {
                Failure::CleanupUnverified
            });
        };
        let worker = thread::Builder::new().spawn(move || {
            let result = work(StdioClient::new(&mut stdout, stdin))?;
            // StdioClient has dropped stdin; retain stdout until the peer
            // exits instead of breaking its final writes. No bytes retained.
            drain_tail(&mut stdout)?;
            Ok::<T, Failure>(result)
        });
        let mut worker = match worker {
            Ok(worker) => Some(worker),
            Err(_) => {
                let removed = self.remove_owned();
                let reaped = reap(&mut child);
                return Err(if removed && reaped {
                    Failure::Spawn
                } else {
                    Failure::CleanupUnverified
                });
            }
        };
        let mut result = None;
        let mut status: Option<ExitStatus> = None;
        let failure = loop {
            if cancellation.is_cancelled() {
                break Failure::Cancelled;
            }
            if Instant::now() >= until {
                break Failure::TimedOut;
            }
            if worker.as_ref().is_some_and(|w| w.is_finished()) {
                let Some(handle) = worker.take() else {
                    break Failure::Worker;
                };
                match handle.join() {
                    Ok(Ok(value)) => result = Some(value),
                    Ok(Err(error)) => break error,
                    Err(_) => break Failure::Worker,
                }
            }
            if status.is_none() {
                match child.try_wait() {
                    Ok(Some(exit)) => status = Some(exit),
                    Ok(None) => (),
                    Err(_) => break Failure::AttachmentExit,
                }
            }
            if status.is_some_and(|exit| !exit.success()) {
                break Failure::AttachmentExit;
            }
            if status.is_some() && result.is_some() {
                match self.inspect() {
                    Ok(ContainerState::CleanExit) => return result.ok_or(Failure::Worker),
                    _ => break Failure::ContainerExit,
                }
            }
            thread::sleep(TICK);
        };
        cancellation.cancel();
        // Remove first to close the real sandbox's pipes, then ensure the
        // attach process is reaped even if the daemon cannot be reached.
        let removed = self.remove_owned();
        let reaped = reap(&mut child);
        let joined = worker.is_none_or(|handle| finish(handle).is_some());
        Err(if removed && reaped && joined {
            failure
        } else {
            Failure::CleanupUnverified
        })
    }
}

const FACTORY_LABEL: &str = "org.axon.factory";
const FACTORY_VERSION: &str = "offline-v1";
const SCRATCH: &str = "rw,nosuid,nodev,noexec,size=32m,mode=1777";
const INSPECT_LIMIT: usize = 64 << 10;
const INSPECT_FORMAT: &str = r#"{"id":{{json .Id}},"image":{{json .Image}},"name":{{json .Name}},"path":{{json .Path}},"args":{{json .Args}},"config":{{json .Config}},"host":{{json .HostConfig}},"mounts":{{json .Mounts}},"state":{{json .State}}}"#;
const IMAGE_FORMAT: &str = r#"{"id":{{json .Id}},"os":{{json .Os}},"config":{{json .Config}}}"#;

fn host_command(docker: &Path, config: &Path) -> Command {
    let mut command = Command::new(docker);
    command
        .arg("--config")
        .arg(config)
        .args(["--host", "unix:///var/run/docker.sock"])
        .env_clear()
        .env("PATH", "/usr/local/bin:/usr/bin:/bin")
        .env("HOME", config)
        .env("LANG", "C");
    command
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FactoryError {
    InvalidConfig,
    UnsupportedDaemon,
    ImageInspect,
    ImageRejected,
    PolicyRejected(PolicyMismatch),
    Supervision(Failure),
    /// Nonsecret ownership label for explicit trusted-host recovery. Never
    /// retry an ambiguously created object or remove one lacking exact label.
    CleanupUnverified {
        lease: String,
    },
}

/// Redacted reason class; never includes an environment value or raw daemon reply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PolicyMismatch {
    Inspect,
    Create,
    Lease,
    Identity,
    Process,
    Environment,
    Lifecycle,
    Namespace,
    Resources,
    Security,
    Mounts,
    Logging,
    ExtraHost,
}

/// Trusted local configuration only; never construct from ACP messages.
/// No credentials, volumes, ports, network, arbitrary Docker flags or shell.
pub struct OfflineFactory {
    docker: PathBuf,
    config: PathBuf,
    image: String,
    entrypoint: String,
    arguments: Vec<String>,
}

fn empty_private_config(path: &Path) -> bool {
    path.is_absolute()
        && path.file_name().and_then(|s| s.to_str()) == Some("docker-config")
        && std::fs::symlink_metadata(path)
            .is_ok_and(|m| m.is_dir() && m.permissions().mode() & 0o077 == 0)
        && std::fs::read_dir(path).is_ok_and(|mut entries| entries.next().is_none())
}

fn fresh_lease() -> Result<String, FactoryError> {
    // Kernel CSPRNG in the trusted host namespace; no time/PID fallback.
    let mut source =
        std::fs::File::open("/dev/urandom").map_err(|_| FactoryError::InvalidConfig)?;
    if !source
        .metadata()
        .is_ok_and(|m| m.file_type().is_char_device())
    {
        return Err(FactoryError::InvalidConfig);
    }
    let mut bytes = [0u8; 16];
    source
        .read_exact(&mut bytes)
        .map_err(|_| FactoryError::InvalidConfig)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

fn empty(value: &Value) -> bool {
    value.is_null()
        || value.as_array().is_some_and(Vec::is_empty)
        || value.as_object().is_some_and(serde_json::Map::is_empty)
}

fn exact_strings(value: &Value, expected: &[&str]) -> bool {
    let Some(values) = value.as_array() else {
        return false;
    };
    values.len() == expected.len()
        && expected
            .iter()
            .all(|s| values.iter().filter(|v| v.as_str() == Some(*s)).count() == 1)
}

fn permitted_image_env(value: &Value) -> bool {
    if value.is_null() {
        return true;
    }
    let Some(values) = value.as_array() else {
        return false;
    };
    let mut names = std::collections::BTreeSet::new();
    values.iter().all(|v| {
        v.as_str()
            .and_then(|s| s.split_once('='))
            .is_some_and(|(name, _)| matches!(name, "PATH" | "HOME" | "LANG") && names.insert(name))
    })
}

fn image_policy(value: &Value, image: &str) -> bool {
    value["id"] == image
        && value["os"] == "linux"
        && value["config"].is_object()
        && empty(&value["config"]["Volumes"])
        && empty(&value["config"]["ExposedPorts"])
        && permitted_image_env(&value["config"]["Env"])
}

fn owned_id(value: &Value, name: &str, label: &str) -> Option<String> {
    let id = value["id"].as_str()?;
    if lowercase_hex(id, 64)
        && value["name"] == format!("/{name}")
        && value["config"]["Labels"]["org.axon.lease"] == label
        && value["config"]["Labels"][FACTORY_LABEL] == FACTORY_VERSION
    {
        Some(id.into())
    } else {
        None
    }
}

fn created_policy(
    value: &Value,
    id: &str,
    image: &str,
    name: &str,
    label: &str,
    entry: &str,
    args: &[String],
) -> Result<(), PolicyMismatch> {
    let c = &value["config"];
    let h = &value["host"];
    let s = &value["state"];
    let env = ["PATH=/usr/local/bin:/usr/bin:/bin", "HOME=/tmp", "LANG=C"];
    let args_value = serde_json::json!(args);
    let security = h["SecurityOpt"].as_array().is_some_and(|v| {
        v.len() == 1
            && matches!(
                v[0].as_str(),
                Some("no-new-privileges" | "no-new-privileges=true")
            )
    });
    let mounts = value["mounts"].as_array().is_some_and(|m| {
        m.iter()
            .all(|v| v["Type"] == "tmpfs" && v["Destination"] == "/tmp")
    });
    let limits = h["Ulimits"].as_array().is_some_and(|v| {
        v.len() == 2
            && v.iter()
                .any(|u| u["Name"] == "nofile" && u["Soft"] == 64 && u["Hard"] == 64)
            && v.iter()
                .any(|u| u["Name"] == "core" && u["Soft"] == 0 && u["Hard"] == 0)
    });
    let masked = h["MaskedPaths"].as_array().is_some_and(|v| {
        ["/proc/kcore", "/proc/keys", "/sys/firmware"]
            .iter()
            .all(|path| v.iter().any(|item| item.as_str() == Some(*path)))
    });
    let readonly = h["ReadonlyPaths"].as_array().is_some_and(|v| {
        ["/proc/sys", "/proc/sysrq-trigger"]
            .iter()
            .all(|path| v.iter().any(|item| item.as_str() == Some(*path)))
    });
    if owned_id(value, name, label).as_deref() != Some(id) || value["image"] != image {
        return Err(PolicyMismatch::Identity);
    }
    if value["path"] != entry
        || value["args"] != args_value
        || c["Entrypoint"] != serde_json::json!([entry])
        || c["Cmd"] != args_value
        || c["User"] != "65532:65532"
        || c["WorkingDir"] != "/tmp"
        || c["OpenStdin"] != true
        || c["Tty"] != false
    {
        return Err(PolicyMismatch::Process);
    }
    if !exact_strings(&c["Env"], &env) || !empty(&c["Volumes"]) || !empty(&c["ExposedPorts"]) {
        return Err(PolicyMismatch::Environment);
    }
    if !(c["Healthcheck"].is_null() || c["Healthcheck"]["Test"] == serde_json::json!(["NONE"]))
        || s["Status"] != "created"
        || s["Running"] != false
        || s["Pid"] != 0
        || h["RestartPolicy"]["Name"] != "no"
        || h["AutoRemove"] != false
        || !(h["Init"].is_null() || h["Init"] == false)
    {
        return Err(PolicyMismatch::Lifecycle);
    }
    if h["Runtime"] != "runc"
        || h["NetworkMode"] != "none"
        || h["IpcMode"] != "private"
        || h["CgroupnsMode"] != "private"
        || !matches!(h["PidMode"].as_str(), Some("" | "private"))
        || !matches!(h["UTSMode"].as_str(), Some("" | "private"))
        || h["UsernsMode"] != ""
    {
        return Err(PolicyMismatch::Namespace);
    }
    if h["Memory"] != 268435456
        || h["MemorySwap"] != 268435456
        || h["PidsLimit"] != 64
        || h["NanoCpus"] != 500000000
        || h["ShmSize"] != 4194304
        || !limits
    {
        return Err(PolicyMismatch::Resources);
    }
    if !masked
        || !readonly
        || h["ReadonlyRootfs"] != true
        || h["Privileged"] != false
        || !security
        || !h["CapDrop"]
            .as_array()
            .is_some_and(|v| v.len() == 1 && matches!(v[0].as_str(), Some("ALL" | "CAP_ALL")))
    {
        return Err(PolicyMismatch::Security);
    }
    if h["Tmpfs"] != serde_json::json!({"/tmp":SCRATCH}) || !mounts {
        return Err(PolicyMismatch::Mounts);
    }
    if h["LogConfig"]["Type"] != "none" || !empty(&h["LogConfig"]["Config"]) {
        return Err(PolicyMismatch::Logging);
    }
    if h["PublishAllPorts"] != false
        || ![
            "CapAdd",
            "Binds",
            "Devices",
            "DeviceRequests",
            "DeviceCgroupRules",
            "PortBindings",
            "Mounts",
            "VolumesFrom",
            "ExtraHosts",
            "Links",
            "GroupAdd",
            "Dns",
            "DnsOptions",
            "DnsSearch",
            "Sysctls",
        ]
        .iter()
        .all(|k| empty(&h[*k]))
    {
        return Err(PolicyMismatch::ExtraHost);
    }
    Ok(())
}

impl OfflineFactory {
    pub fn new(
        docker: &Path,
        config: &Path,
        image: &str,
        entrypoint: &str,
        arguments: &[String],
    ) -> Result<Self, FactoryError> {
        if !matches!(
            docker.to_str(),
            Some("/usr/bin/docker" | "/usr/local/bin/docker")
        ) || !empty_private_config(config)
            || !image
                .strip_prefix("sha256:")
                .is_some_and(|s| lowercase_hex(s, 64))
            || !entrypoint.starts_with('/')
            || entrypoint.len() > 256
            || entrypoint[1..].split('/').any(|p| {
                p.is_empty()
                    || matches!(p, "." | "..")
                    || !p
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
            })
            || arguments.len() > 16
            || arguments
                .iter()
                .any(|a| a.len() > 512 || !a.bytes().all(|b| b.is_ascii_graphic() || b == b' '))
            || arguments.iter().map(String::len).sum::<usize>() > 4096
        {
            return Err(FactoryError::InvalidConfig);
        }
        Ok(Self {
            docker: docker.into(),
            config: config.into(),
            image: image.into(),
            entrypoint: entrypoint.into(),
            arguments: arguments.to_vec(),
        })
    }
    /// Already owner-supplied exact local image and command for a review UI;
    /// config directory and control socket are deliberately not included.
    pub fn review_identity(&self) -> (&str, &str, &[String]) {
        (&self.image, &self.entrypoint, &self.arguments)
    }
    fn command(&self) -> Command {
        host_command(&self.docker, &self.config)
    }
    fn inspect(&self, id: &str) -> Result<Value, Failure> {
        let mut cmd = self.command();
        cmd.args(["container", "inspect", "--format", INSPECT_FORMAT, id]);
        serde_json::from_str(&bounded_control_limit(cmd, INSPECT_LIMIT)?)
            .map_err(|_| Failure::Preflight)
    }
    fn preflight(&self) -> Result<(), FactoryError> {
        if !empty_private_config(&self.config) {
            return Err(FactoryError::InvalidConfig);
        }
        let mut cmd = self.command();
        cmd.args(["info","--format","{{.OSType}} {{.MemoryLimit}} {{.SwapLimit}} {{.CPUCfsQuota}} {{.PidsLimit}} {{json .SecurityOptions}}"]);
        let out = bounded_control(cmd).map_err(|_| FactoryError::UnsupportedDaemon)?;
        let Some(security) = out.trim().strip_prefix("linux true true true true ") else {
            return Err(FactoryError::UnsupportedDaemon);
        };
        let options: Vec<String> =
            serde_json::from_str(security).map_err(|_| FactoryError::UnsupportedDaemon)?;
        if !options
            .iter()
            .any(|s| s == "name=seccomp,profile=builtin" || s == "name=seccomp,profile=default")
        {
            return Err(FactoryError::UnsupportedDaemon);
        }
        let mut cmd = self.command();
        cmd.args(["image", "inspect", "--format", IMAGE_FORMAT, &self.image]);
        let image: Value = serde_json::from_str(
            &bounded_control_limit(cmd, INSPECT_LIMIT).map_err(|_| FactoryError::ImageInspect)?,
        )
        .map_err(|_| FactoryError::ImageInspect)?;
        if !image_policy(&image, &self.image) {
            return Err(FactoryError::ImageRejected);
        }
        Ok(())
    }
    fn create(&self, name: &str, label: &str) -> Result<String, Failure> {
        let mut cmd = self.command();
        cmd.args([
            "container",
            "create",
            "--pull=never",
            "--name",
            name,
            "--label",
        ])
        .arg(format!("org.axon.lease={label}"))
        .args([
            "--label",
            "org.axon.factory=offline-v1",
            "--interactive",
            "--runtime=runc",
            "--network=none",
            "--ipc=private",
            "--cgroupns=private",
            "--user=65532:65532",
            "--cap-drop=ALL",
            "--security-opt=no-new-privileges=true",
            "--read-only",
            "--pids-limit=64",
            "--memory=256m",
            "--memory-swap=256m",
            "--cpus=0.5",
            "--shm-size=4m",
            "--ulimit",
            "nofile=64:64",
            "--ulimit",
            "core=0:0",
            "--tmpfs",
        ])
        .arg(format!("/tmp:{SCRATCH}"))
        .args([
            "--env",
            "PATH=/usr/local/bin:/usr/bin:/bin",
            "--env",
            "HOME=/tmp",
            "--env",
            "LANG=C",
            "--log-driver=none",
            "--restart=no",
            "--no-healthcheck",
            "--workdir=/tmp",
            "--entrypoint",
            &self.entrypoint,
            &self.image,
        ])
        .args(&self.arguments);
        let out = bounded_control(cmd)?;
        let id = out.trim();
        if !lowercase_hex(id, 64) {
            return Err(Failure::Preflight);
        }
        Ok(id.into())
    }

    fn absence(&self, id: &str) -> bool {
        let mut cmd = self.command();
        cmd.args(["container", "ls", "--all", "--no-trunc", "--filter"])
            .arg(format!("id={id}"))
            .args(["--format", "{{.ID}}"]);
        bounded_control(cmd).is_ok_and(|s| s.trim().is_empty())
    }

    /// Only a validated exact identity can be removed. Never remove by name,
    /// label filter or prefix; anonymous volumes created by a rejected image
    /// are owned by this exact object.
    fn cleanup(&self, id: &str, name: &str, label: &str) -> bool {
        if self.absence(id) {
            return true;
        }
        if self
            .inspect(id)
            .ok()
            .and_then(|v| owned_id(&v, name, label))
            .as_deref()
            != Some(id)
        {
            return false;
        }
        let mut cmd = self.command();
        cmd.args(["container", "rm", "--force", "--volumes", id]);
        let result = bounded_control(cmd);
        result != Err(Failure::CleanupUnverified) && self.absence(id)
    }

    /// Blocking trusted owner operation. Never a UI or protocol callback.
    /// Explicit local image only and no real provider/network/auth. On any
    /// ambiguous creation/cleanup the label is returned; do not auto retry.
    pub fn run<T, F>(self, wall: Duration, work: F) -> Result<T, FactoryError>
    where
        T: Send + 'static,
        F: for<'a> FnOnce(StdioClient<&'a mut ChildStdout, ChildStdin>) -> Result<T, Failure>
            + Send
            + 'static,
    {
        self.run_cancellable(wall, Cancellation::default(), work)
    }

    pub fn run_cancellable<T, F>(
        self,
        wall: Duration,
        cancellation: Cancellation,
        work: F,
    ) -> Result<T, FactoryError>
    where
        T: Send + 'static,
        F: for<'a> FnOnce(StdioClient<&'a mut ChildStdout, ChildStdin>) -> Result<T, Failure>
            + Send
            + 'static,
    {
        if wall.is_zero() || wall > MAX_WALL {
            return Err(FactoryError::InvalidConfig);
        }
        if cancellation.is_cancelled() {
            return Err(FactoryError::Supervision(Failure::Cancelled));
        }
        self.preflight()?;
        if cancellation.is_cancelled() {
            return Err(FactoryError::Supervision(Failure::Cancelled));
        }
        let label = fresh_lease()?;
        let name = format!("axon-offline-{label}");
        let uncertain = || FactoryError::CleanupUnverified {
            lease: label.clone(),
        };
        let id = match self.create(&name, &label) {
            Ok(id) => id,
            Err(_) => {
                // A timed out daemon create may still commit later. Never
                // assume absence from a failed command, or retry it.
                if let Some(id) = self
                    .inspect(&name)
                    .ok()
                    .and_then(|v| owned_id(&v, &name, &label))
                {
                    if self.cleanup(&id, &name, &label) {
                        return Err(FactoryError::PolicyRejected(PolicyMismatch::Create));
                    }
                }
                return Err(uncertain());
            }
        };
        let accepted = self
            .inspect(&id)
            .map_err(|_| PolicyMismatch::Inspect)
            .and_then(|v| {
                created_policy(
                    &v,
                    &id,
                    &self.image,
                    &name,
                    &label,
                    &self.entrypoint,
                    &self.arguments,
                )
            });
        if let Err(reason) = accepted {
            return Err(if self.cleanup(&id, &name, &label) {
                FactoryError::PolicyRejected(reason)
            } else {
                uncertain()
            });
        }
        let lease = match DockerLease::from_inspected(&self.docker, &self.config, &id, &label) {
            Ok(lease) => lease,
            Err(_) => {
                return Err(if self.cleanup(&id, &name, &label) {
                    FactoryError::PolicyRejected(PolicyMismatch::Lease)
                } else {
                    uncertain()
                })
            }
        };
        let outcome = lease.run_cancellable(wall, cancellation, work);
        if matches!(outcome, Err(Failure::CleanupUnverified)) {
            return Err(uncertain());
        }
        // The existing supervisor cleans failed runs and independently
        // verifies clean exit; the factory also removes successful containers.
        if !self.cleanup(&id, &name, &label) {
            return Err(uncertain());
        }
        outcome.map_err(FactoryError::Supervision)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{repeat, Cursor};

    #[test]
    fn exact_lease_identity_and_exit_status() {
        let id = "a".repeat(64);
        let lease = "b".repeat(32);
        assert_eq!(
            state(&format!("{id} {lease} created false 0 0\n"), &id, &lease),
            Ok(ContainerState::Created)
        );
        assert_eq!(
            state(&format!("{id} {lease} exited false 0 0"), &id, &lease),
            Ok(ContainerState::CleanExit)
        );
        for suffix in [
            "exited false 0 137",
            "running true 2 0",
            "exited true 0 0",
            "exited false 1 0",
        ] {
            assert_eq!(
                state(&format!("{id} {lease} {suffix}"), &id, &lease),
                Ok(ContainerState::Other)
            );
        }
        assert_eq!(
            state(&format!("{id} bad created false 0 0"), &id, &lease),
            Err(Failure::InvalidLease)
        );
        assert!(!lowercase_hex("-foo", 4));
        assert!(!lowercase_hex(&"A".repeat(64), 64));
    }

    #[test]
    fn factory_image_and_created_policy_are_fail_closed() {
        let image = format!("sha256:{}", "a".repeat(64));
        let id = "b".repeat(64);
        let label = "c".repeat(32);
        let name = format!("axon-offline-{label}");
        let args = vec!["acp".to_owned()];
        let good = serde_json::json!({
            "id":id,"image":image,"name":format!("/{name}"),"path":"/probe","args":["acp"],
            "config":{"Labels":{"org.axon.lease":label,"org.axon.factory":"offline-v1"},
                "Entrypoint":["/probe"],"Cmd":["acp"],"User":"65532:65532","WorkingDir":"/tmp",
                "OpenStdin":true,"Tty":false,"Env":["PATH=/usr/local/bin:/usr/bin:/bin","HOME=/tmp","LANG=C"],
                "Volumes":null,"ExposedPorts":null,"Healthcheck":{"Test":["NONE"]}},
            "host":{"Runtime":"runc","NetworkMode":"none","IpcMode":"private","CgroupnsMode":"private",
                "PidMode":"","UTSMode":"","UsernsMode":"","ReadonlyRootfs":true,"Privileged":false,
                "Memory":268435456,"MemorySwap":268435456,"PidsLimit":64,"NanoCpus":500000000,
                "ShmSize":4194304,"Ulimits":[{"Name":"nofile","Soft":64,"Hard":64},{"Name":"core","Soft":0,"Hard":0}],
                "SecurityOpt":["no-new-privileges=true"],"CapDrop":["ALL"],"CapAdd":null,
                "Tmpfs":{"/tmp":SCRATCH},"LogConfig":{"Type":"none","Config":{}},"RestartPolicy":{"Name":"no"},
                "PublishAllPorts":false,"AutoRemove":false,"Binds":null,"Devices":null,"DeviceRequests":null,
                "PortBindings":null,"Mounts":null,"VolumesFrom":null,"Init":null,"MaskedPaths":["/proc/kcore","/proc/keys","/sys/firmware"],"ReadonlyPaths":["/proc/sys","/proc/sysrq-trigger"]},
            "mounts":[],"state":{"Status":"created","Running":false,"Pid":0}
        });
        let check =
            |v: &Value| created_policy(v, &id, &image, &name, &label, "/probe", &args).is_ok();
        assert!(check(&good));
        for (section, key, untrusted) in [
            ("host", "NetworkMode", serde_json::json!("host")),
            ("host", "PidMode", serde_json::json!("host")),
            ("host", "Privileged", serde_json::json!(true)),
            ("host", "ReadonlyRootfs", serde_json::json!(false)),
            ("host", "Memory", serde_json::json!(0)),
            ("host", "PidsLimit", serde_json::json!(-1)),
            (
                "host",
                "SecurityOpt",
                serde_json::json!(["seccomp=unconfined"]),
            ),
            ("host", "CapAdd", serde_json::json!(["SYS_ADMIN"])),
            ("host", "Binds", serde_json::json!(["/:/host"])),
            ("host", "Devices", serde_json::json!([{}])),
            ("host", "LogConfig", serde_json::json!({"Type":"json-file"})),
            ("host", "Tmpfs", serde_json::json!({"/tmp":"rw"})),
            ("config", "Env", serde_json::json!(["SECRET=synthetic"])),
            ("config", "Volumes", serde_json::json!({"/secret":{}})),
            ("config", "Entrypoint", serde_json::json!(["/bin/sh"])),
            (
                "config",
                "Healthcheck",
                serde_json::json!({"Test":["CMD","other"]}),
            ),
            ("state", "Status", serde_json::json!("running")),
        ] {
            let mut bad = good.clone();
            bad[section][key] = untrusted;
            assert!(!check(&bad), "{section}/{key}");
        }
        let mut bad = good.clone();
        bad["mounts"] = serde_json::json!([{"Type":"bind","Destination":"/host"}]);
        assert!(!check(&bad));
        let mut bad = good.clone();
        bad["config"]["Labels"]["org.axon.lease"] = serde_json::json!("wrong");
        assert!(owned_id(&bad, &name, &label).is_none() && !check(&bad));
        let image_config = serde_json::json!({"id":image,"os":"linux","config":{}});
        assert!(image_policy(&image_config, &image));
        let mut bad = image_config.clone();
        bad["config"]["Env"] = serde_json::json!(["AXON_FORBIDDEN=synthetic"]);
        assert!(!image_policy(&bad, &image));
        let mut bad = image_config.clone();
        bad["config"]["Volumes"] = serde_json::json!({"/data":{}});
        assert!(!image_policy(&bad, &image));
    }

    #[test]
    fn factory_config_refuses_tags_shell_paths_and_nonprivate_config() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!(
            "axon-factory-config-test-{}",
            fresh_lease().unwrap()
        ));
        let config = root.join("docker-config");
        std::fs::create_dir_all(&config).unwrap();
        std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o700)).unwrap();
        let docker = Path::new("/usr/bin/docker");
        let image = format!("sha256:{}", "a".repeat(64));
        assert!(OfflineFactory::new(docker, &config, &image, "/probe", &["acp".into()]).is_ok());
        assert!(OfflineFactory::new(docker, &config, "latest", "/probe", &[]).is_err());
        assert!(OfflineFactory::new(docker, &config, &image, "/bin/../sh", &[]).is_err());
        assert!(OfflineFactory::new(docker, &config, &image, "/bin/sh;cmd", &[]).is_err());
        assert!(
            OfflineFactory::new(docker, &config, &image, "/probe", &["bad\narg".into()]).is_err()
        );
        std::fs::write(config.join("config.json"), b"synthetic").unwrap();
        assert!(OfflineFactory::new(docker, &config, &image, "/probe", &[]).is_err());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn bounded_tail_never_retains_peer_text() {
        assert_eq!(drain_tail(Cursor::new(vec![0; TAIL_LIMIT])), Ok(()));
        assert_eq!(drain_tail(repeat(b'x')), Err(Failure::TailLimit));
    }
}
