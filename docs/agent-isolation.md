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
