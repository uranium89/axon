# Local recovery journal integrity (M6)

Recovery is explicitly opt-in. The native journal adapter itself never
opens or writes a recorded source path. Linux has the separately confirmed
terminal preview described below; other interfaces have no automatic recovery.

## Record format and limits

`AXONREC3` uses the existing little-endian V2 header layout: 8-byte magic,
u64 timestamp, tagged 32-byte base SHA-256, tagged u64 base length, u32 key
and path lengths, u64 payload length, then exact key, path, and UTF-8 bytes.
The final 32 bytes are SHA-256 of **all preceding bytes**, including the
metadata. This detects accidental corruption, not forgery by the owner.
The key must match the requested filename. Key (128 bytes), path (4096 bytes)
and payload (128 MiB) are bounded; directory listing stops after 4096 entries; malformed tags, inconsistent base metadata,
invalid UTF-8/NUL, trailing bytes and truncated records fail closed.
BOM/CRLF are preserved byte-for-byte. Checkpoint returns the payload hash
as before; the on-disk trailer is the full record hash.

V1/V2 only checked the payload and cannot be trusted to restore the original
target or base identity. Normal load reports `LegacyUnverified`; it does not
delete or upgrade the old record. The explicit `load_legacy_payload` API
checks structure/key/payload checksum and returns **only** payload bytes.
An importing UI must ask the owner to choose a new target; do not reuse
unverified metadata. Corrupt/legacy records cannot be silently replaced
by checkpoint calls. Explicit clear is a separate operation.

## Storage and threat limits

On Unix a new directory is created at mode 0700 (parent must exist).
Existing directories must already be owner-owned, mode 0700; no chmod of
existing directories, symlinks or other paths. Open a pinned no-follow
directory descriptor and check its identity before operations. Use
descriptor-relative non-follow I/O, owner-only regular single-link
checkpoint files, exclusive temporary creation, file sync, atomic rename,
and directory sync. A partial temporary file is not a valid checkpoint.
An error before rename retains the previous checkpoint; after rename or
removal, a failed durability/identity check is explicitly
`MutationUnverified` (re-read; do not blindly retry or restore).
The Linux terminal preview acquires a cooperative process-lifetime exclusive
directory lease; the general journal port does not force that policy on all
callers. Use trusted parent directories. This does not protect against a
malicious same-user process.

Windows uses owner-selected trusted private ACL directories, reparse-point
rejection and path/creation-time checks, bounded reads and replacement after
file sync. It does not yet enforce ACL ownership/single-link identity or
directory-handle relative operations; do not present it as equivalent to the
Unix isolation guarantee. Windows-specific secure opt-in UI is gated on that
work. No public network or automatic transmission. macOS runtime checks are
not claimed until owner testing.

## Validation

Tests mutate each byte and truncate every offset of a synthetic record;
exercise oversized sparse file refusal, malformed fields with recomputed
checksums, legacy salvage, key mismatch, temporary partial records,
replacement refusal, Unix link/FIFO/directory replacement and permissions,
and real native core restore after reopen with external source conflict.
No real user data or automatic source write is used.

## Linux terminal preview (#104)

`axon --recovery-dir /trusted/private/state /absolute/project/file.txt`
explicitly opts in for one existing writable regular file (no final symlink).
The state directory must be separate from the source, have a trusted existing
parent, and be owner-only; the running editor holds an exclusive cooperative
directory lease. Existing checkpoint prompts before terminal mode: path,
exact byte count/digest, original base and current disk identities; type
`RESTORE` to open a recovered **unsaved RAM** buffer, or Enter to leave both
source and checkpoint unchanged. If disk changed, ordinary save retains its
conflict check against the original base. No automatic source save or
unverified legacy migration. File switching is disabled in this preview.
Offline agent/read-only modes and non-Linux are not combined with this mode.

After edits settle for 300 ms a worker receives a cheap rope snapshot and
serializes, checksums and atomically checkpoints off the frame thread.
One outstanding job; status shows pending/writing/last acknowledged revision
or error. Edits since the latest verified checkpoint, or during a crash
mid-write, may not be recoverable. Clean successful save or explicitly
confirmed discard clears only after ordered worker completion; I/O error or
crash retains the last valid snapshot. Failure pauses checkpointing rather
than pretending success. No automatic network or provider operation.

### Keep and export a recovery copy (#106)

When a dirty revision is **verified**, F5 reviews leaving the editor without
saving or deleting the record; F4 confirms, Esc cancels. Resize invalidates
the review. This provides a normal exit after a save conflict, rather than
having to force-terminate or discard the unsaved data.

```sh
axon --recovery-list /trusted/private/state
axon --recovery-copy /trusted/private/state KEY /chosen/existing-parent/new-file.txt
axon --legacy-recovery-copy /trusted/private/state KEY /chosen/existing-parent/salvage.txt
```

Normal copy validates V3; explicit legacy copy exposes only the payload and
never treats recorded metadata as an authorized path. Review exact payload
size/hash, full record identity, chosen new destination and review digest;
type EXPORT to publish, Enter to cancel. The Linux copy uses a pinned
directory, anonymous same-directory file, file sync and verified procfs
descriptor-relative no-clobber publication. Existing paths (including
dangling symlinks) are refused even if they appear after review. A verified
V3 original target is refused even if deleted. The source and journal are
retained; no automatic migration/clear. If the filesystem cannot create
anonymous files or procfs is unavailable, fail closed, with no named-temp
fallback. A post-publication durability error explicitly tells the owner
to inspect the new file before retrying.
