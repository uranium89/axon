//! Linux-only, read-only workspace capability. The trusted supervisor must
//! supply the root descriptor and a private mount/user namespace. This is not
//! an authentication API or a substitute for process isolation.
use axon_platform::{inspect_utf8, ContentHash, DecodedText};
use rustix::fs::{fstatfs, openat, openat2, Mode, OFlags, ResolveFlags, PROC_SUPER_MAGIC};
use std::fs::{File, Metadata};
use std::io::Read;
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;

pub const MAX_PATH_BYTES: usize = 1024;
pub const MAX_READ_BYTES: usize = 1 << 20;

/// Fixed error classes intentionally omit host paths, OS messages and content.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadError {
    BadRoot,
    InvalidPath,
    Unsupported,
    Denied,
    NotRegular,
    MultipleLinks,
    TooLarge,
    InvalidText,
    Changed,
}

#[derive(PartialEq, Eq)]
pub struct Snapshot {
    pub decoded: DecodedText,
    pub hash: ContentHash,
}

// A snapshot may contain user source. Avoid accidental disclosure via logs.
impl std::fmt::Debug for Snapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Snapshot").finish_non_exhaustive()
    }
}

/// Root identity is a pinned directory, not a pathname. Only the trusted host
/// may construct it. No caller-supplied procfs path or filesystem write API.
pub struct WorkspaceRoot {
    root: File,
    proc_fds: File,
}

impl WorkspaceRoot {
    pub fn from_trusted_directory(root: File) -> Result<Self, ReadError> {
        if !root.metadata().map_err(|_| ReadError::BadRoot)?.is_dir() {
            return Err(ReadError::BadRoot);
        }
        // The supervisor owns the mount namespace. Verify /proc/self/fd is
        // actually procfs, pin it, and fail closed if not available.
        let proc_fds = File::open("/proc/self/fd").map_err(|_| ReadError::Unsupported)?;
        if !proc_fds
            .metadata()
            .map_err(|_| ReadError::Unsupported)?
            .is_dir()
            || fstatfs(&proc_fds)
                .map_err(|_| ReadError::Unsupported)?
                .f_type
                != PROC_SUPER_MAGIC
        {
            return Err(ReadError::Unsupported);
        }
        Ok(Self { root, proc_fds })
    }

    /// Read only an existing, regular, singly-linked UTF-8 file. No automatic
    /// retry, canonicalize fallback, path-based reopen, or unbounded allocation.
    pub fn read(&self, logical_path: &str, limit: usize) -> Result<Snapshot, ReadError> {
        validate(logical_path)?;
        if limit > MAX_READ_BYTES {
            return Err(ReadError::TooLarge);
        }

        // O_PATH inspects even a FIFO/device without starting I/O on it.
        // Do not set O_NOFOLLOW here: with O_PATH it could return a descriptor
        // to the final symlink rather than rejecting it.
        let fd = openat2(
            &self.root,
            logical_path,
            OFlags::PATH | OFlags::CLOEXEC,
            Mode::empty(),
            ResolveFlags::BENEATH
                | ResolveFlags::NO_SYMLINKS
                | ResolveFlags::NO_MAGICLINKS
                | ResolveFlags::NO_XDEV,
        )
        .map_err(|e| match e {
            rustix::io::Errno::NOSYS | rustix::io::Errno::INVAL => ReadError::Unsupported,
            _ => ReadError::Denied,
        })?;
        let pinned = File::from(fd);
        let first = metadata(&pinned, limit)?;

        // Reopen the exact pinned regular inode via this process's verified
        // procfs descriptor table. The path is our live fd number, never client
        // input; keeping pinned alive prevents number reuse. Unlike a second
        // workspace path lookup, a concurrent symlink swap cannot redirect it.
        let readable = openat(
            &self.proc_fds,
            pinned.as_raw_fd().to_string().as_str(),
            OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|_| ReadError::Denied)?;
        let mut readable = File::from(readable);
        let before = metadata(&readable, limit)?;
        unchanged(&first, &before)?;
        let mut bytes = Vec::new();
        (&mut readable)
            .take(limit as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| ReadError::Denied)?;
        if bytes.len() > limit {
            return Err(ReadError::TooLarge);
        }
        let after = metadata(&readable, limit)?;
        unchanged(&before, &after)?;
        if bytes.len() as u64 != after.len() {
            return Err(ReadError::Changed);
        }
        let decoded = inspect_utf8(&bytes).map_err(|_| ReadError::InvalidText)?;
        Ok(Snapshot {
            decoded,
            hash: ContentHash::compute(&bytes),
        })
    }
}

fn validate(path: &str) -> Result<(), ReadError> {
    if path.is_empty()
        || path.len() > MAX_PATH_BYTES
        || path
            .chars()
            .any(|ch| ch.is_control() || matches!(ch, '\\' | ':'))
        || path
            .split('/')
            .any(|part| part.is_empty() || matches!(part, "." | ".."))
    {
        return Err(ReadError::InvalidPath);
    }
    Ok(())
}

fn metadata(file: &File, limit: usize) -> Result<Metadata, ReadError> {
    let m = file.metadata().map_err(|_| ReadError::Denied)?;
    if !m.is_file() {
        return Err(ReadError::NotRegular);
    }
    if m.nlink() != 1 {
        return Err(ReadError::MultipleLinks);
    }
    if m.len() > limit as u64 {
        return Err(ReadError::TooLarge);
    }
    Ok(m)
}

// Detect observed concurrent changes, not a proof of a coherent snapshot from
// a hostile external writer (the mount/process policy must exclude one).
fn unchanged(a: &Metadata, b: &Metadata) -> Result<(), ReadError> {
    if (
        a.dev(),
        a.ino(),
        a.len(),
        a.nlink(),
        a.mtime(),
        a.mtime_nsec(),
        a.ctime(),
        a.ctime_nsec(),
    ) != (
        b.dev(),
        b.ino(),
        b.len(),
        b.nlink(),
        b.mtime(),
        b.mtime_nsec(),
        b.ctime(),
        b.ctime_nsec(),
    ) {
        return Err(ReadError::Changed);
    }
    Ok(())
}
