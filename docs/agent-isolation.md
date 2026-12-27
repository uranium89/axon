# M5 · Offline process-isolation feasibility (#72)

An ACP callback denial is not an OS sandbox. Do not run the real OpenCode
agent until an execution environment is proven and the executable and
provider are explicitly approved. The cloud computer had bubblewrap
0.12.0 installed, but a minimal private namespace probe failed with
`Failed to create NETLINK_ROUTE socket: Operation not permitted`.
No elevated retry, network-sharing fallback or weakening was attempted.

## Disposable Linux runner proof

The narrowly scoped [offline agent isolation workflow](../.github/workflows/agent-isolation.yml)
uses the existing GitHub-hosted Ubuntu 26.04 runner, whose
[image documentation](https://github.com/actions/runner-images/blob/main/images/ubuntu/Ubuntu2604-Readme.md)
lists Docker and GCC. It uses only the preinstalled local Linux Docker
socket with an empty client config and a scrubbed subprocess environment.
The runtime check rejects local/self-hosted/root runs; it does not
install anything. A static original C fixture is compiled, packed in a
local scratch tar, and imported directly into the local daemon (no
Dockerfile frontend, registry, downloaded base image, pull, push or
artifact upload). The [Docker import](https://docs.docker.com/reference/cli/docker/image/import/)
and [run](https://docs.docker.com/reference/cli/docker/container/run/)
interfaces document these operations. Normal PR jobs still run as before;
this distinct job runs only for fixture/workflow changes or manual
verification. Missing Docker, compiler, namespaces or failed assertions
are actual failures, never a skipped green result.

The trusted harness creates two disposable containers using only the
fixture image ID, `--pull=never`, numeric nonroot uid/gid 65532, read-only
root and a single explicit synthetic workspace read-only bind, dropped
capabilities, no-new-privileges, private PID/IPC/cgroup namespaces,
`--network=none`, bounded tmpfs (4 MiB), PIDs (32), memory/swap (64 MiB),
CPU (0.5), open files (64), zero core size. No privilege, host namespace,
socket mount, home mount, provider, credentials, host environment or
port publication. The [none network driver](https://docs.docker.com/engine/network/drivers/none/)
provides a private loopback. The repository checkout itself is never
mounted. Only synthetic files, local ephemeral canaries and fixed test
argv are exposed to the fixture. The job has contents-read only access,
does not persist checkout credentials, and times out after five minutes.

The actual probe checks nonroot process credentials, effective caps/no
new privileges, PID/net/mount namespace identities vs host; it reads
the selected canary, requires read-only root/workspace even for writable
file permissions, denies access to a symlink pointing at an outside
synthetic host file, the outside file itself, daemon socket, inherited
synthetic environment. It verifies bounded scratch writes and only
loopback interface plus inability to connect to an already listening
host-only loopback port. Nothing contacts an external endpoint from
the container. The second fixture spawns a descendant, returns READY,
and is killed by exact container ID; the harness checks both real host
process identities from Docker top vanished, container stopped, and
removes only the two owned names and locally imported image. No system
prune, no user process or persisted image. A killed container alone is
not counted as child teardown unless both identities were seen and gone.
The three pure Python tests check the scratch tar, intended restrict-only
argv and rejection of unsafe Docker inspection state.

This is a **test fixture**, not the actual Axon launcher, not an agent
container image, not an OCI runtime security audit or proof that any
arbitrary agent is safe. Kernel/daemon and host supervisor are trusted;
the fixture verifies requested resource configuration but does not
stress every limit or attack kernel bugs. It does not test external
provider, credential handling, controlled egress, executable provenance,
real ACP stdin/stdout, editor approval UI, untrusted repository plugins,
save/write workflow, other OS or user's Mac. A process supervisor must
avoid mounting a daemon socket in the agent and must supply only
approved context and synthetic/private workspace data. A worktree alone
does not isolate processes. Any later actual OpenCode integration must
use a separately reviewed, pinned/verified binary and a viable approved
sandbox; no fallback to a host process.

Local verification: original fixture compiled statically with existing
GCC 14.2.0, strict warnings, and the three pure unit tests pass. The local
execution guard correctly rejects the Dot cloud (no container run was
attempted there). Actual isolation and teardown evidence must come from
the exact CI run; the tests cannot be marked passed based on local
compilation or configuration checks alone.

## Approved pinned OpenCode compatibility fixture (#76)

The owner approved an **offline handshake only** on 2026-12-27. The exact
[immutable v2.6.7 release](https://github.com/anomalyco/opencode/releases/tag/v2.6.7)
lists `opencode-linux-x64.tar.gz` (124 MB) and signed release attestation
in its [assets](https://github.com/anomalyco/opencode/releases/expanded_assets/v2.6.7).
Pinned archive SHA-256:
`528ca8f31e1260ac12e3a1898227637fec5254fd0286f0b56dbe740b8ba87217`.
The [tagged source license](https://github.com/anomalyco/opencode/blob/v2.6.7/LICENSE)
is MIT; this is a local test of a third-party release, not distribution
clearance for its bundled components. No binary is committed or
distributed by this repository.

The separate workflow `.github/workflows/opencode-offline.yml` uses the
disposable Ubuntu runner with the same isolation approach proved in #72,
and no push-triggered downloads. The preinstalled official GitHub CLI
must be >=2.93.0 (the
[credential-header advisory](https://github.com/advisories/GHSA-8xvp-7hj6-mcj9)
was patched there). A clean empty CLI config and scrubbed environment
carry no user or provider tokens. The initial anonymous verification
failed before downloading because gh requires authentication; the owner
approved the workflow's short-lived contents-read token solely for
release/asset verification. The host removes it from its process
environment and passes it only to the two patched gh verification
subprocesses, never curl, Docker, the Rust probe or the container.
Verify the signed release first, then download the exact public asset
over HTTPS with explicit size/time bounds, compare its pinned hash, and use
[`gh release verify-asset`](https://cli.github.com/manual/gh_release_verify-asset)
before extraction. Verification failure stops the test, including an
authentication requirement; there is no unsigned fallback. This public
supply-chain verification happens on the runner, before starting any
network-isolated process.

The archive reader bounds entry count/member/total expanded size,
rejects traversal, absolute/duplicate paths, links and special entries,
selects exactly one regular ELF named `opencode`, never uses unrestricted
tar extraction or executes on the host. Other files are not executed or
included. Preinstalled `readelf` inspects the x86-64 interpreter and
explicit NEEDED transitive libraries without launching the target;
the scratch image includes only selected existing system library bytes,
original synthetic identity data and the verified executable. The
container root/workspace are read-only, network mode none, numeric
nonroot, no capabilities/new privileges, private namespaces, empty
workspace, isolated scratch XDG/HOME, no host home/socket or auth, no
port publishing. The OpenCode fixture has a separate bounded profile
(1 GiB memory/swap, 128 PIDs, one CPU, 64 MiB noexec scratch, 256 fds,
rotated local 1 MiB logs, zero core size). This larger profile is not a
measured production resource recommendation. A version-only isolated
process must report 2.6.7, then a separate container runs `opencode acp`.

The host's own compiled Axon `StdioClient` drives Docker attach pipes,
sends only initialize and session/new for the empty workspace; no
authenticate, prompt, provider configuration or model call. It reports
v1 initialization, session ID readiness or an explicit auth-required
limit; unexpected responses fail. Raw messages and stderr are not
printed. The probe closes its owned stdin after the handshake, keeps the
borrowed stdout pipe live for a bounded 1 MiB discard-only drain, and
checks the Docker attachment exit. The outer supervisor enforces 90s,
kills the exact container if needed, checks stopped state and explicit
container exit code, and removes only owned test resources. No image
push, artifact upload, host installation, credential sharing or real
workspace is involved. Production session/auth, permission UX, safe
provider egress, actual approved prompt, process supervision on another
host and distribution still require separate proof/authorization.

### Independent ACP worker deadline (#82)

The Linux host-side `axon_agent::supervisor::DockerLease` is a one-use
attachment supervisor, not a sandbox factory. The trusted host must create
and inspect the exact offline sandbox, with a fresh random ownership label,
immutable full container ID, exclusive ownership and empty dedicated local
Docker configuration. No peer can supply commands, images, mounts, labels
or IDs. The adapter rechecks label, ID and created state before attachment.
The worker owns the ACP pipe endpoints; the supervisor independently
observes the deadline even when the worker blocks reading an ACP frame.
On failure it removes only that owned ephemeral container by full ID,
verifies absence, reaps the attached local Docker CLI and joins the worker.
A cleanup that cannot be verified fails closed; no automatic reuse/retry.
The wall deadline excludes bounded control/cleanup overhead. A clean result
requires actual zero exit for the attachment and container, and bounded
1 MiB discard-only shutdown drain. The host tools use a clean environment,
no raw peer output logs and capped control replies. The fixture's local
Docker logs are independently capped at 1 MiB.

The disposable Linux workflow builds the existing original static C probe
and the Rust supervisor example. It checks wrong-label rejection before
start, then a real synthetic ACP initialize/session-new and clean EOF. A
second isolated fixture reads the actual initialize request, starts a
descendant, and never replies; CI independently observes both host PID
identities while the Rust worker is blocked. The supervisor's timeout
must remove the exact container, reap its attachment and join its worker;
the outer fixture then verifies both process identities disappeared.
The old isolation probe remains unchanged in scope. No downloaded agent,
provider request, actual user file, token, or registry image is involved.
The daemon and command paths are trusted host infrastructure. The production
factory (including daemon recovery, provider credentials, cancellation UI,
platform integration and end-to-end policy enforcement) is still a separate
gate. Do not treat a declared lease as proof of sandbox policy.

## Owner-local offline factory (#94)

Linux trusted host API `OfflineFactory` takes an explicitly trusted **already
local** image content ID (`sha256:<64 lowercase hex>`), fixed absolute
entrypoint and bounded literal argv from the owner configuration, a trusted
local Docker CLI and a dedicated empty mode-0700 config directory. No registry
pull/tag, shell, arbitrary Docker flags, user config/credentials, host mounts,
devices, published ports, provider network or user data. The trusted daemon
must report Linux, memory/swap/CPU/PID limits and builtin/default seccomp; an
unavailable or unsupported daemon refuses. Image OS/identity, declared
volumes/ports and inherited environment are checked before create.

Fresh kernel-random label/name, exact image, explicit `--pull=never`, local
Unix socket and cleared host environment. Container uses numeric nonroot,
readonly root, dropped capabilities, no-new-privileges, isolated PID/IPC/
cgroup/network, 256 MiB memory/swap, 0.5 CPU, 64 PIDs, nofile64/core0,
4 MiB shm, 32 MiB private noexec/nodev/nosuid tmpfs, no restart or healthcheck,
and no daemon logs. Owner only supplies trusted image content; no host
filesystem or provider credentials. Before start verify exact object/label,
image, executable/argv, user, environment, mounts, namespace/security,
resource, port/device and log configuration; then existing one-use supervisor
validates identity again and bounds ACP I/O/lifetime. On clean success remove
exact owned stopped container and verify absence; on failure require verified
supervisor cleanup or explicit recovery label. Ambiguous creation is not
automatically retried. Never remove by name, filter, or prefix in the factory.

Actual gate on disposable GitHub-hosted Linux constructs only an original
local synthetic scratch fixture image, verifies nonroot/seccomp/namespace/
no-mount/no-network filesystem and scratch behavior, performs ACP handshake,
asserts clean removal; rejects an explicitly synthetic inherited-env/volume
image and forces hung worker/descendant deadline with independently observed
process identities gone. No registry images, provider calls, model tokens,
or user workspace/auth. This is an offline foundation, not authorization to
run a real provider or mount a workspace. Requires trusted local daemon,
private config and exclusive ownership; malicious same-UID host/control-plane
operators or host crashes are not isolated by this API.

## Offline profile schema v1 and migration

The explicit local `--offline-agent-config <PATH>` uses a JSON **object**
with the following named fields. New profiles include `"schema_version": 1`
(an integer). Existing named profiles without this field are accepted as
legacy v1; all existing fields and validation rules remain unchanged.

```json
{
  "schema_version": 1,
  "name": "offline-preview",
  "docker": "/absolute/path/to/trusted/docker",
  "private_config": "/absolute/path/to/dedicated-empty-private-config",
  "image": "sha256:<64 lowercase hex of an already local image>",
  "entrypoint": "/absolute/path/inside/the-image",
  "args": ["acp"]
}
```

The sample is illustrative, not a runnable image or credential. For an
existing working profile, make a private backup, add just the integer
schema field, and retain the same approved values. Automatic migration
does not write the profile, acquire credentials, start a worker, or
change Docker state. Explicit null, non-integer/string, duplicate,
unknown fields, positional arrays, and unsupported versions are refused
before factory creation. Invalid and unsupported version errors remain
distinct. Use the corresponding supported Axon binary for a future
schema, rather than deleting or changing its version to bypass checks.

This version is independent of remote wire v1 and native recovery record
V1/V2/V3 formats. Wire messages require exact version and are not silently
downgraded; recovery can decode supported legacy records for explicit
review, not automatically overwrite workspace content. No binary or
transport migration, signing, or release is implied.

The portable editor core owns a digest-bound review coverage guard.
Frontends bind the exact review digest to the laid-out visible-unit count
and mark only actual contiguous rendered units; jumping past an unseen
page is not approval. Layout changes reset coverage even if the unit count
is unchanged. The TUI consumes the approval before dispatch and marks
refusal immediately, so a stale reviewing phase cannot resurrect a used
decision after redraw or resize. A distinct review digest or explicit
new-turn cleanup resets the one-use latch. This is a shared UI guard,
not a replacement for the trusted current-context, revision, exact
digest, permission and sandbox validation. No web/desktop agent worker
or provider access is implied.

The explicit profile reader opens the final Linux file component with
NOFOLLOW, NONBLOCK and CLOEXEC, verifies regular-file identity and
bounded contents against the initial metadata and rechecks both
descriptor and selected name after reading, including a second bounded byte comparison for coarse timestamps. A symlink/FIFO or
replacement refuses before parsing or starting a worker. The parent
directory and mount namespace must still be trusted; this is not
adversarial same-UID or device/mount isolation. No path or raw OS error
is included in profile refusal.
