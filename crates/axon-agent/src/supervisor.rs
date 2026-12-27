//! Linux, one-use lifecycle supervision for a trusted host-created and
//! policy-inspected offline container. Not a sandbox factory or provider
//! authorization. Never expose this API or Docker access to the agent.
use crate::stdio::StdioClient;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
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
    CleanupUnverified,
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
fn bounded_control(mut command: Command) -> Result<String, Failure> {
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
        let mut data = Vec::with_capacity(OUTPUT_LIMIT + 1);
        stdout
            .take((OUTPUT_LIMIT + 1) as u64)
            .read_to_end(&mut data)?;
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
    if !status.is_some_and(|status| status.success()) || bytes.len() > OUTPUT_LIMIT {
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
        let mut command = Command::new(&self.docker);
        command
            .arg("--config")
            .arg(&self.config)
            .args(["--host", "unix:///var/run/docker.sock"])
            .env_clear()
            .env("PATH", "/usr/local/bin:/usr/bin:/bin")
            .env("HOME", &self.config)
            .env("LANG", "C");
        command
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
    fn bounded_tail_never_retains_peer_text() {
        assert_eq!(drain_tail(Cursor::new(vec![0; TAIL_LIMIT])), Ok(()));
        assert_eq!(drain_tail(repeat(b'x')), Err(Failure::TailLimit));
    }
}
