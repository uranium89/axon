//! Native filesystem, atomic temp+rename save, recovery journal, and clock adapters.
//!
//! Conflict checks compare SHA-256 content hash and byte length before creating
//! the temporary file and again immediately before rename. Because standard
//! Rust does not expose cross-platform `O_NOFOLLOW` + atomic compare-and-swap
//! rename for existing files, a concurrent external writer could still race inside that final
//! window. New files use atomic no-clobber hard-link publication; tests cover conflict detection, symlink rejection, permission
//! preservation, and failed temp-write/rename cleanup.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::sha256::Sha256;
use crate::{
    check_expected, inspect_utf8, validate_path, Clock, ContentHash, Durability, ExpectedState,
    FileSystem, FileVersion, FsError, LoadError, LoadedFile, SaveError, SaveOutcome, SaveRequest,
    SymlinkPolicy,
};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[cfg(target_os = "linux")]
mod bounded_regular;
#[cfg(target_os = "linux")]
pub use bounded_regular::{read_trusted_bounded_regular, BoundedRegularReadError};
mod journal;
mod workspace;
#[cfg(test)]
use crate::{RecoveryEntry, RecoveryError, RecoveryJournal};
pub use journal::{LegacyPayload, NativeRecoveryJournal, MAX_RECOVERY_BYTES};
#[cfg(target_os = "linux")]
pub use journal::{RecoveryCopy, RecoveryCopyError};
pub use workspace::{probe_workspace_text, TextProbe};

/// Native system clock returning milliseconds since the Unix epoch.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    }
}

/// Native filesystem adapter using same-directory temp files and atomic rename.
#[derive(Debug, Default)]
pub struct NativeFileSystem {
    #[cfg(test)]
    fail_before_rename: Option<String>,
}

impl NativeFileSystem {
    pub fn new() -> Self {
        Self::default()
    }

    #[cfg(test)]
    pub(crate) fn set_fail_before_rename(&mut self, msg: impl Into<String>) {
        self.fail_before_rename = Some(msg.into());
    }
}

impl FileSystem for NativeFileSystem {
    fn stat(&self, path: &str) -> Result<Option<FileVersion>, FsError> {
        validate_path(path).map_err(FsError::InvalidPath)?;
        let p = Path::new(path);
        match fs::metadata(p) {
            Ok(meta) => {
                if !meta.is_file() {
                    return Err(FsError::Io("path must be a regular file".into()));
                }
                let (hash, len) = hash_file(p).map_err(map_fs_io)?;
                Ok(Some(FileVersion {
                    len,
                    hash,
                    readonly: meta.permissions().readonly(),
                    modified_ns: modified_ns(&meta),
                }))
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(map_fs_io(err)),
        }
    }

    fn load(&self, path: &str, max_bytes: Option<u64>) -> Result<LoadedFile, LoadError> {
        validate_path(path).map_err(LoadError::InvalidPath)?;
        let p = Path::new(path);
        let meta = fs::metadata(p).map_err(map_load_io)?;
        if meta.is_dir() {
            return Err(LoadError::IsDirectory);
        }
        if !meta.is_file() {
            return Err(LoadError::Io("path must be a regular file".into()));
        }
        let meta_len = meta.len();
        if let Some(limit) = max_bytes {
            if meta_len > limit {
                return Err(LoadError::TooLarge {
                    len: meta_len,
                    limit,
                });
            }
        }
        let mut file = File::open(p).map_err(map_load_io)?;
        let mut bytes = Vec::new();
        if let Some(limit) = max_bytes {
            let mut limited = (&mut file).take(limit.saturating_add(1));
            limited.read_to_end(&mut bytes).map_err(map_load_io)?;
            if bytes.len() as u64 > limit {
                return Err(LoadError::TooLarge {
                    len: bytes.len() as u64,
                    limit,
                });
            }
        } else {
            file.read_to_end(&mut bytes).map_err(map_load_io)?;
        }
        let decoded = inspect_utf8(&bytes)?;
        let version = FileVersion {
            len: bytes.len() as u64,
            hash: ContentHash::compute(&bytes),
            readonly: meta.permissions().readonly(),
            modified_ns: modified_ns(&meta),
        };
        Ok(LoadedFile {
            path: path.to_owned(),
            decoded,
            version,
        })
    }

    fn load_in_workspace(
        &self,
        root: &Path,
        path: &str,
        max_bytes: u64,
    ) -> Result<LoadedFile, LoadError> {
        validate_path(path).map_err(LoadError::InvalidPath)?;
        workspace::load_workspace_file(root, Path::new(path), path, max_bytes)
    }

    fn save(&mut self, request: &SaveRequest) -> Result<SaveOutcome, SaveError> {
        validate_path(&request.path).map_err(SaveError::InvalidPath)?;
        let target_path = resolve_save_target(Path::new(&request.path), request.symlink_policy)?;
        let parent = target_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        if !parent.exists() {
            return Err(SaveError::ParentNotFound);
        }

        let existing_perms = inspect_target_and_check(&target_path, request.expected)?;
        if let Some(ref perms) = existing_perms {
            if perms.readonly() {
                return Err(SaveError::PermissionDenied(
                    "target file is read-only".into(),
                ));
            }
        }

        let (temp_path, mut temp_file) = create_temp_file(parent, existing_perms.as_ref())?;
        let guard = TempGuard::new(temp_path.clone());

        if let Err(err) = temp_file.write_all(&request.bytes) {
            return Err(SaveError::TempWriteFailed(err.to_string()));
        }
        if let Err(err) = temp_file.flush() {
            return Err(SaveError::TempWriteFailed(err.to_string()));
        }
        if matches!(
            request.durability,
            Durability::SyncFile | Durability::SyncFileAndDir
        ) {
            if let Err(err) = temp_file.sync_all() {
                return Err(SaveError::TempWriteFailed(err.to_string()));
            }
        }
        drop(temp_file);

        // Re-validate immediately before rename to narrow the external-change window.
        let _ = inspect_target_and_check(&target_path, request.expected)?;

        #[cfg(test)]
        if let Some(msg) = self.fail_before_rename.take() {
            return Err(SaveError::RenameFailed(msg));
        }

        if request.expected == ExpectedState::Missing {
            // A second stat cannot make rename no-clobber. Publish the synced
            // same-directory regular inode by atomic hard-link creation; any
            // concurrent entry (including a dangling symlink) wins, unchanged.
            // Unsupported filesystems fail closed; do not fall back to rename.
            publish_new(&temp_path, &target_path)?;
            drop(guard); // remove our temporary name, not the new target
        } else {
            fs::rename(&temp_path, &target_path)
                .map_err(|err| SaveError::RenameFailed(err.to_string()))?;
            guard.defuse();
        }

        if request.durability == Durability::SyncFileAndDir {
            sync_parent_dir(parent);
        }

        let new_meta = fs::metadata(&target_path).map_err(|err| SaveError::Io(err.to_string()))?;
        let version = FileVersion {
            len: request.bytes.len() as u64,
            hash: ContentHash::compute(&request.bytes),
            readonly: new_meta.permissions().readonly(),
            modified_ns: modified_ns(&new_meta),
        };
        Ok(SaveOutcome {
            version,
            bytes_written: version.len,
        })
    }
}

fn publish_new(temp: &Path, target: &Path) -> Result<(), SaveError> {
    fs::hard_link(temp, target).map_err(|err| {
        if err.kind() == io::ErrorKind::AlreadyExists {
            SaveError::RenameFailed("target appeared; new file not overwritten".into())
        } else {
            SaveError::RenameFailed(format!("atomic no-clobber creation unavailable: {err}"))
        }
    })
}

fn resolve_save_target(path: &Path, policy: SymlinkPolicy) -> Result<PathBuf, SaveError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => match policy {
            SymlinkPolicy::Reject => Err(SaveError::SymlinkRejected),
            SymlinkPolicy::Follow => fs::canonicalize(path).map_err(|err| {
                if err.kind() == io::ErrorKind::NotFound {
                    SaveError::ParentNotFound
                } else {
                    map_save_io(err)
                }
            }),
        },
        Ok(meta) if meta.is_dir() => Err(SaveError::IsDirectory),
        Ok(_) => Ok(path.to_path_buf()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(path.to_path_buf()),
        Err(err) => Err(map_save_io(err)),
    }
}

fn inspect_target_and_check(
    target_path: &Path,
    expected: ExpectedState,
) -> Result<Option<fs::Permissions>, SaveError> {
    match fs::symlink_metadata(target_path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(SaveError::SymlinkRejected);
            }
            if meta.is_dir() {
                return Err(SaveError::IsDirectory);
            }
            if !meta.is_file() {
                return Err(SaveError::InvalidPath(
                    "target must be a regular file".into(),
                ));
            }
            let (hash, len) = hash_file(target_path).map_err(map_save_io)?;
            let actual = FileVersion {
                len,
                hash,
                readonly: meta.permissions().readonly(),
                modified_ns: modified_ns(&meta),
            };
            check_expected(expected, Some(actual))?;
            Ok(Some(meta.permissions()))
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            check_expected(expected, None)?;
            Ok(None)
        }
        Err(err) => Err(map_save_io(err)),
    }
}

fn hash_file(path: &Path) -> io::Result<(ContentHash, u64)> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 8192];
    let mut total = 0u64;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total = total.saturating_add(n as u64);
    }
    Ok((hasher.finalize(), total))
}

fn create_temp_file(
    dir: &Path,
    existing_perms: Option<&fs::Permissions>,
) -> Result<(PathBuf, File), SaveError> {
    let pid = std::process::id();
    for _ in 0..64 {
        let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let candidate = dir.join(format!(".axon-tmp-{pid}-{seq}"));
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            if let Some(perms) = existing_perms {
                opts.mode(perms.mode());
            } else {
                opts.mode(0o644);
            }
        }
        match opts.open(&candidate) {
            Ok(file) => {
                if let Some(perms) = existing_perms {
                    // Apply original permissions explicitly in case umask masked mode bits.
                    let _ = fs::set_permissions(&candidate, perms.clone());
                }
                return Ok((candidate, file));
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(map_save_io(err)),
        }
    }
    Err(SaveError::TempWriteFailed(
        "could not allocate unique temporary file".into(),
    ))
}

#[cfg(unix)]
fn sync_parent_dir(dir: &Path) {
    if let Ok(handle) = File::open(dir) {
        let _ = handle.sync_all();
    }
}

#[cfg(not(unix))]
fn sync_parent_dir(_dir: &Path) {}

fn modified_ns(meta: &fs::Metadata) -> Option<u128> {
    meta.modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_nanos())
}

fn map_fs_io(err: io::Error) -> FsError {
    if err.kind() == io::ErrorKind::PermissionDenied {
        FsError::PermissionDenied(err.to_string())
    } else {
        FsError::Io(err.to_string())
    }
}

fn map_load_io(err: io::Error) -> LoadError {
    match err.kind() {
        io::ErrorKind::NotFound => LoadError::NotFound,
        io::ErrorKind::PermissionDenied => LoadError::PermissionDenied(err.to_string()),
        _ => LoadError::Io(err.to_string()),
    }
}

fn map_save_io(err: io::Error) -> SaveError {
    match err.kind() {
        io::ErrorKind::PermissionDenied => SaveError::PermissionDenied(err.to_string()),
        _ => SaveError::Io(err.to_string()),
    }
}

struct TempGuard {
    path: PathBuf,
    active: bool,
}

impl TempGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, active: true }
    }

    fn defuse(mut self) {
        self.active = false;
    }
}

impl Drop for TempGuard {
    fn drop(&mut self) {
        if self.active {
            let _ = fs::remove_file(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::LineEnding;

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let pid = std::process::id();
            let path = std::env::temp_dir().join(format!("axon-platform-{label}-{pid}-{seq}"));
            fs::create_dir_all(&path).unwrap();
            Self { path }
        }

        fn join(&self, name: &str) -> PathBuf {
            self.path.join(name)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn has_temp_leftovers(dir: &Path) -> bool {
        fs::read_dir(dir).unwrap().filter_map(Result::ok).any(|e| {
            e.file_name()
                .to_str()
                .is_some_and(|n| n.starts_with(".axon-tmp-"))
        })
    }

    #[test]
    fn atomic_new_publication_refuses_concurrent_entry_even_after_precheck() {
        let dir = TempDir::new("no-clobber");
        let target = dir.join("new.txt");
        let temp = dir.join("synced-temp");
        fs::write(&temp, b"draft").unwrap();
        inspect_target_and_check(&target, ExpectedState::Missing).unwrap();
        fs::write(&target, b"external").unwrap();
        assert!(publish_new(&temp, &target).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"external");
        assert_eq!(fs::read(&temp).unwrap(), b"draft");
        fs::remove_file(&target).unwrap();
        publish_new(&temp, &target).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"draft");
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let dangling = dir.join("dangling");
            symlink(dir.join("missing"), &dangling).unwrap();
            assert!(publish_new(&temp, &dangling).is_err());
            assert!(fs::symlink_metadata(&dangling)
                .unwrap()
                .file_type()
                .is_symlink());
        }
    }

    #[test]
    fn native_save_create_crlf_bom_and_conflict_detection() {
        let dir = TempDir::new("conflict");
        let file = dir.join("note.txt");
        let file_str = file.to_str().unwrap();
        let mut fs_adapter = NativeFileSystem::new();

        let initial = b"\xef\xbb\xbfalpha\r\nbeta\r\n";
        let outcome = fs_adapter
            .save(&SaveRequest {
                path: file_str.into(),
                bytes: initial.to_vec(),
                expected: ExpectedState::Missing,
                symlink_policy: SymlinkPolicy::Reject,
                durability: Durability::SyncFileAndDir,
            })
            .unwrap();
        assert_eq!(outcome.bytes_written, initial.len() as u64);

        // Saving with ExpectedState::Missing again must fail without overwriting.
        let err = fs_adapter
            .save(&SaveRequest {
                path: file_str.into(),
                bytes: b"overwrite".to_vec(),
                expected: ExpectedState::Missing,
                symlink_policy: SymlinkPolicy::Reject,
                durability: Durability::SyncFile,
            })
            .unwrap_err();
        assert!(matches!(err, SaveError::Conflict(_)));

        let loaded = fs_adapter.load(file_str, None).unwrap();
        assert!(loaded.decoded.has_bom);
        assert_eq!(loaded.decoded.line_ending, LineEnding::Crlf);
        assert_eq!(loaded.decoded.text.as_bytes(), initial);

        // External write invalidates saved hash.
        fs::write(&file, b"\xef\xbb\xbfexternal\r\n").unwrap();
        let err = fs_adapter
            .save(&SaveRequest {
                path: file_str.into(),
                bytes: b"\xef\xbb\xbfstale\r\n".to_vec(),
                expected: ExpectedState::Unchanged {
                    hash: loaded.version.hash,
                    len: loaded.version.len,
                },
                symlink_policy: SymlinkPolicy::Reject,
                durability: Durability::SyncFile,
            })
            .unwrap_err();
        assert!(matches!(err, SaveError::Conflict(_)));
        assert_eq!(fs::read(&file).unwrap(), b"\xef\xbb\xbfexternal\r\n");
        assert!(!has_temp_leftovers(&dir.path));
    }

    #[test]
    fn native_save_failure_preserves_original_and_cleans_temp() {
        let dir = TempDir::new("rename-fail");
        let file = dir.join("keep.txt");
        let file_str = file.to_str().unwrap();
        fs::write(&file, b"original-bytes\r\n").unwrap();

        let mut fs_adapter = NativeFileSystem::new();
        let v = fs_adapter.stat(file_str).unwrap().unwrap();
        fs_adapter.set_fail_before_rename("simulated rename failure");

        let err = fs_adapter
            .save(&SaveRequest {
                path: file_str.into(),
                bytes: b"replacement".to_vec(),
                expected: ExpectedState::Unchanged {
                    hash: v.hash,
                    len: v.len,
                },
                symlink_policy: SymlinkPolicy::Reject,
                durability: Durability::SyncFile,
            })
            .unwrap_err();
        assert_eq!(
            err,
            SaveError::RenameFailed("simulated rename failure".into())
        );
        assert_eq!(fs::read(&file).unwrap(), b"original-bytes\r\n");
        assert!(!has_temp_leftovers(&dir.path));
    }

    #[test]
    fn native_save_rejects_missing_parent_directory_and_invalid_encoding_load() {
        let dir = TempDir::new("errors");
        let mut fs_adapter = NativeFileSystem::new();

        let missing_parent = dir.join("no-such-dir").join("a.txt");
        assert_eq!(
            fs_adapter.save(&SaveRequest {
                path: missing_parent.to_str().unwrap().into(),
                bytes: b"x".to_vec(),
                expected: ExpectedState::Missing,
                symlink_policy: SymlinkPolicy::Reject,
                durability: Durability::SyncFile,
            }),
            Err(SaveError::ParentNotFound)
        );

        assert_eq!(
            fs_adapter.save(&SaveRequest {
                path: dir.path.to_str().unwrap().into(),
                bytes: b"x".to_vec(),
                expected: ExpectedState::Missing,
                symlink_policy: SymlinkPolicy::Reject,
                durability: Durability::SyncFile,
            }),
            Err(SaveError::IsDirectory)
        );

        let bad_utf8 = dir.join("invalid.txt");
        fs::write(&bad_utf8, [b'o', b'k', 0xff]).unwrap();
        assert_eq!(
            fs_adapter.load(bad_utf8.to_str().unwrap(), None),
            Err(LoadError::InvalidUtf8 { valid_up_to: 2 })
        );
        // Invalid file remains unmodified on disk.
        assert_eq!(fs::read(&bad_utf8).unwrap(), vec![b'o', b'k', 0xff]);
    }

    #[cfg(unix)]
    #[test]
    fn native_save_preserves_permissions_and_handles_symlinks() {
        use std::os::unix::fs::{symlink, PermissionsExt};

        let dir = TempDir::new("unix");
        let target = dir.join("script.sh");
        let link = dir.join("script-link.sh");
        fs::write(&target, b"#!/bin/sh\necho old\n").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o751)).unwrap();
        symlink(&target, &link).unwrap();

        let mut fs_adapter = NativeFileSystem::new();
        let target_v = fs_adapter.stat(target.to_str().unwrap()).unwrap().unwrap();

        // Default Reject refuses symlink without touching target.
        assert_eq!(
            fs_adapter.save(&SaveRequest {
                path: link.to_str().unwrap().into(),
                bytes: b"#!/bin/sh\necho no\n".to_vec(),
                expected: ExpectedState::Unchanged {
                    hash: target_v.hash,
                    len: target_v.len,
                },
                symlink_policy: SymlinkPolicy::Reject,
                durability: Durability::SyncFile,
            }),
            Err(SaveError::SymlinkRejected)
        );
        assert_eq!(fs::read(&target).unwrap(), b"#!/bin/sh\necho old\n");

        // Explicit Follow updates target atomically and preserves executable mode bits.
        fs_adapter
            .save(&SaveRequest {
                path: link.to_str().unwrap().into(),
                bytes: b"#!/bin/sh\necho new\n".to_vec(),
                expected: ExpectedState::Unchanged {
                    hash: target_v.hash,
                    len: target_v.len,
                },
                symlink_policy: SymlinkPolicy::Follow,
                durability: Durability::SyncFile,
            })
            .unwrap();
        assert!(fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(fs::read(&target).unwrap(), b"#!/bin/sh\necho new\n");
        let mode = fs::metadata(&target).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o751);

        // Read-only file fails save without altering contents.
        fs::set_permissions(&target, fs::Permissions::from_mode(0o444)).unwrap();
        let updated_v = fs_adapter.stat(target.to_str().unwrap()).unwrap().unwrap();
        assert!(matches!(
            fs_adapter.save(&SaveRequest {
                path: target.to_str().unwrap().into(),
                bytes: b"nope".to_vec(),
                expected: ExpectedState::Unchanged {
                    hash: updated_v.hash,
                    len: updated_v.len,
                },
                symlink_policy: SymlinkPolicy::Reject,
                durability: Durability::SyncFile,
            }),
            Err(SaveError::PermissionDenied(_))
        ));
        assert_eq!(fs::read(&target).unwrap(), b"#!/bin/sh\necho new\n");
        // Restore writable mode so TempDir cleanup succeeds everywhere.
        fs::set_permissions(&target, fs::Permissions::from_mode(0o644)).unwrap();
    }

    #[test]
    fn native_recovery_journal_round_trip_and_corruption_check() {
        let dir = TempDir::new("journal");
        let mut journal = NativeRecoveryJournal::open(dir.join("recovery")).unwrap();

        let entry = RecoveryEntry {
            doc_key: "main.rs-01".into(),
            target_path: "/repo/src/main.rs".into(),
            base_hash: Some(ContentHash::compute(b"fn main() {}")),
            base_len: Some(12),
            bytes: b"\xef\xbb\xbffn main() {}\r\n".to_vec(),
            created_at_ms: 1_700_000_000_000,
        };
        let hash = journal.checkpoint(&entry).unwrap();
        assert_eq!(hash, ContentHash::compute(&entry.bytes));
        assert_eq!(journal.list_keys().unwrap(), vec!["main.rs-01".to_owned()]);
        assert_eq!(journal.load("main.rs-01").unwrap(), Some(entry));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir_mode = fs::metadata(dir.join("recovery"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            let file_mode = fs::metadata(dir.join("recovery").join("main.rs-01.axonrec"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(dir_mode, 0o700);
            assert_eq!(file_mode, 0o600);
        }

        // Corrupt a byte in the checkpoint file and ensure load reports Corrupt.
        let rec_path = dir.join("recovery").join("main.rs-01.axonrec");
        let mut corrupted = fs::read(&rec_path).unwrap();
        let last = corrupted.len() - 1;
        corrupted[last] ^= 0xff;
        fs::write(&rec_path, corrupted).unwrap();
        assert!(matches!(
            journal.load("main.rs-01"),
            Err(RecoveryError::Corrupt(_))
        ));

        // Traversal key rejected.
        assert!(matches!(
            journal.load("../escape"),
            Err(RecoveryError::InvalidKey(_))
        ));

        journal.clear("main.rs-01").unwrap();
        assert_eq!(journal.load("main.rs-01").unwrap(), None);
    }
}
