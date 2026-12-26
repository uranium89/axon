//! Native filesystem, atomic temp+rename save, recovery journal, and clock adapters.
//!
//! Conflict checks compare SHA-256 content hash and byte length before creating
//! the temporary file and again immediately before rename. Because standard
//! Rust does not expose cross-platform `O_NOFOLLOW` + atomic compare-and-swap
//! rename, a concurrent external writer could still race inside that final
//! window; tests cover conflict detection, symlink rejection, permission
//! preservation, and failed temp-write/rename cleanup.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::sha256::Sha256;
use crate::{
    check_expected, inspect_utf8, validate_path, validate_recovery_key, Clock, ContentHash,
    Durability, ExpectedState, FileSystem, FileVersion, FsError, LoadError, LoadedFile,
    RecoveryEntry, RecoveryError, RecoveryJournal, SaveError, SaveOutcome, SaveRequest,
    SymlinkPolicy,
};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

const JOURNAL_MAGIC: &[u8; 8] = b"AXONREC1";
const JOURNAL_MAGIC_V2: &[u8; 8] = b"AXONREC2";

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
                if meta.is_dir() {
                    return Err(FsError::Io("path is a directory".into()));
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

        fs::rename(&temp_path, &target_path)
            .map_err(|err| SaveError::RenameFailed(err.to_string()))?;
        guard.defuse();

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

/// Native crash-recovery journal storing atomic checkpoints inside a state directory.
#[derive(Debug)]
pub struct NativeRecoveryJournal {
    dir: PathBuf,
}

impl NativeRecoveryJournal {
    /// Open or create a workspace recovery directory (mode `0o700` on Unix).
    pub fn open(dir: impl Into<PathBuf>) -> Result<Self, RecoveryError> {
        let dir = dir.into();
        if !dir.exists() {
            fs::create_dir_all(&dir).map_err(map_recovery_io)?;
        }
        set_private_dir_mode(&dir)?;
        Ok(Self { dir })
    }

    fn entry_path(&self, doc_key: &str) -> Result<PathBuf, RecoveryError> {
        validate_recovery_key(doc_key)?;
        Ok(self.dir.join(format!("{doc_key}.axonrec")))
    }
}

impl RecoveryJournal for NativeRecoveryJournal {
    fn checkpoint(&mut self, entry: &RecoveryEntry) -> Result<ContentHash, RecoveryError> {
        let dest = self.entry_path(&entry.doc_key)?;
        let encoded = encode_recovery_entry(entry)?;
        let hash = ContentHash::compute(&entry.bytes);

        let (temp_path, mut temp_file) =
            create_private_temp_file(&self.dir).map_err(map_recovery_io)?;
        let guard = TempGuard::new(temp_path.clone());
        temp_file.write_all(&encoded).map_err(map_recovery_io)?;
        temp_file.flush().map_err(map_recovery_io)?;
        temp_file.sync_all().map_err(map_recovery_io)?;
        drop(temp_file);

        fs::rename(&temp_path, &dest).map_err(map_recovery_io)?;
        guard.defuse();
        sync_parent_dir(&self.dir);
        Ok(hash)
    }

    fn load(&self, doc_key: &str) -> Result<Option<RecoveryEntry>, RecoveryError> {
        let path = self.entry_path(doc_key)?;
        let bytes = match fs::read(&path) {
            Ok(b) => b,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(map_recovery_io(err)),
        };
        decode_recovery_entry(&bytes).map(Some)
    }

    fn clear(&mut self, doc_key: &str) -> Result<(), RecoveryError> {
        let path = self.entry_path(doc_key)?;
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(map_recovery_io(err)),
        }
    }

    fn list_keys(&self) -> Result<Vec<String>, RecoveryError> {
        let mut keys = Vec::new();
        for item in fs::read_dir(&self.dir).map_err(map_recovery_io)? {
            let entry = item.map_err(map_recovery_io)?;
            let name = entry.file_name();
            if let Some(stem) = name.to_str().and_then(|s| s.strip_suffix(".axonrec")) {
                if validate_recovery_key(stem).is_ok() {
                    keys.push(stem.to_owned());
                }
            }
        }
        keys.sort();
        Ok(keys)
    }
}

fn encode_recovery_entry(entry: &RecoveryEntry) -> Result<Vec<u8>, RecoveryError> {
    let key_bytes = entry.doc_key.as_bytes();
    let path_bytes = entry.target_path.as_bytes();
    let key_len = u32::try_from(key_bytes.len())
        .map_err(|_| RecoveryError::InvalidKey("key too large".into()))?;
    let path_len = u32::try_from(path_bytes.len())
        .map_err(|_| RecoveryError::Io("target path too large".into()))?;
    let data_len = u64::try_from(entry.bytes.len())
        .map_err(|_| RecoveryError::Io("recovery payload too large".into()))?;

    let payload_hash = ContentHash::compute(&entry.bytes);
    let mut out = Vec::with_capacity(
        8 + 8
            + 1
            + 32
            + 1
            + 8
            + 4
            + 4
            + 8
            + key_bytes.len()
            + path_bytes.len()
            + entry.bytes.len()
            + 32,
    );
    out.extend_from_slice(JOURNAL_MAGIC_V2);
    out.extend_from_slice(&entry.created_at_ms.to_le_bytes());
    match entry.base_hash {
        Some(h) => {
            out.push(1);
            out.extend_from_slice(h.as_bytes());
        }
        None => {
            out.push(0);
            out.extend_from_slice(&[0u8; 32]);
        }
    }
    match entry.base_len {
        Some(len) => {
            out.push(1);
            out.extend_from_slice(&len.to_le_bytes());
        }
        None => {
            out.push(0);
            out.extend_from_slice(&0u64.to_le_bytes());
        }
    }
    out.extend_from_slice(&key_len.to_le_bytes());
    out.extend_from_slice(&path_len.to_le_bytes());
    out.extend_from_slice(&data_len.to_le_bytes());
    out.extend_from_slice(key_bytes);
    out.extend_from_slice(path_bytes);
    out.extend_from_slice(&entry.bytes);
    out.extend_from_slice(payload_hash.as_bytes());
    Ok(out)
}

fn decode_recovery_entry(bytes: &[u8]) -> Result<RecoveryEntry, RecoveryError> {
    const V1_HEADER_LEN: usize = 8 + 8 + 1 + 32 + 4 + 4 + 8;
    const V2_HEADER_LEN: usize = 8 + 8 + 1 + 32 + 1 + 8 + 4 + 4 + 8;
    const TRAILER_LEN: usize = 32;
    if bytes.len() < V1_HEADER_LEN + TRAILER_LEN {
        return Err(RecoveryError::Corrupt("truncated recovery record".into()));
    }
    let is_v2 = match &bytes[..8] {
        m if m == JOURNAL_MAGIC_V2 => true,
        m if m == JOURNAL_MAGIC => false,
        _ => return Err(RecoveryError::Corrupt("invalid recovery magic".into())),
    };
    let header_len = if is_v2 { V2_HEADER_LEN } else { V1_HEADER_LEN };
    if bytes.len() < header_len + TRAILER_LEN {
        return Err(RecoveryError::Corrupt("truncated recovery record".into()));
    }
    let created_at_ms = u64::from_le_bytes(
        bytes[8..16]
            .try_into()
            .map_err(|_| RecoveryError::Corrupt("bad timestamp".into()))?,
    );
    let has_base = bytes[16];
    let base_hash = match has_base {
        0 => None,
        1 => {
            let raw: [u8; 32] = bytes[17..49]
                .try_into()
                .map_err(|_| RecoveryError::Corrupt("bad base hash".into()))?;
            Some(ContentHash::from_bytes(raw))
        }
        _ => return Err(RecoveryError::Corrupt("bad base hash tag".into())),
    };
    let (base_len, lengths_offset) = if is_v2 {
        let has_len = bytes[49];
        let parsed = match has_len {
            0 => None,
            1 => {
                Some(u64::from_le_bytes(bytes[50..58].try_into().map_err(
                    |_| RecoveryError::Corrupt("bad base length".into()),
                )?))
            }
            _ => return Err(RecoveryError::Corrupt("bad base length tag".into())),
        };
        (parsed, 58)
    } else {
        (None, 49)
    };
    let key_len = u32::from_le_bytes(
        bytes[lengths_offset..lengths_offset + 4]
            .try_into()
            .map_err(|_| RecoveryError::Corrupt("bad key length".into()))?,
    ) as usize;
    let path_len = u32::from_le_bytes(
        bytes[lengths_offset + 4..lengths_offset + 8]
            .try_into()
            .map_err(|_| RecoveryError::Corrupt("bad path length".into()))?,
    ) as usize;
    let data_len = usize::try_from(u64::from_le_bytes(
        bytes[lengths_offset + 8..lengths_offset + 16]
            .try_into()
            .map_err(|_| RecoveryError::Corrupt("bad payload length".into()))?,
    ))
    .map_err(|_| RecoveryError::Corrupt("payload length overflow".into()))?;

    let expected_total = header_len
        .checked_add(key_len)
        .and_then(|n| n.checked_add(path_len))
        .and_then(|n| n.checked_add(data_len))
        .and_then(|n| n.checked_add(TRAILER_LEN))
        .ok_or_else(|| RecoveryError::Corrupt("record length overflow".into()))?;
    if bytes.len() != expected_total {
        return Err(RecoveryError::Corrupt(
            "unexpected recovery record length".into(),
        ));
    }

    let key_end = header_len + key_len;
    let path_end = key_end + path_len;
    let data_end = path_end + data_len;

    let doc_key = std::str::from_utf8(&bytes[header_len..key_end])
        .map_err(|_| RecoveryError::Corrupt("invalid UTF-8 in key".into()))?
        .to_owned();
    validate_recovery_key(&doc_key)?;
    let target_path = std::str::from_utf8(&bytes[key_end..path_end])
        .map_err(|_| RecoveryError::Corrupt("invalid UTF-8 in target path".into()))?
        .to_owned();
    let payload = bytes[path_end..data_end].to_vec();
    let stored_hash: [u8; 32] = bytes[data_end..data_end + 32]
        .try_into()
        .map_err(|_| RecoveryError::Corrupt("bad checksum".into()))?;
    if ContentHash::compute(&payload) != ContentHash::from_bytes(stored_hash) {
        return Err(RecoveryError::Corrupt("payload checksum mismatch".into()));
    }

    Ok(RecoveryEntry {
        doc_key,
        target_path,
        base_hash,
        base_len,
        bytes: payload,
        created_at_ms,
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

fn create_private_temp_file(dir: &Path) -> io::Result<(PathBuf, File)> {
    let pid = std::process::id();
    for _ in 0..64 {
        let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let candidate = dir.join(format!(".axon-rec-tmp-{pid}-{seq}"));
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        match opts.open(&candidate) {
            Ok(file) => return Ok((candidate, file)),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not allocate unique recovery temporary file",
    ))
}

#[cfg(unix)]
fn set_private_dir_mode(dir: &Path) -> Result<(), RecoveryError> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).map_err(map_recovery_io)
}

#[cfg(not(unix))]
fn set_private_dir_mode(_dir: &Path) -> Result<(), RecoveryError> {
    Ok(())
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

fn map_recovery_io(err: io::Error) -> RecoveryError {
    match err.kind() {
        io::ErrorKind::PermissionDenied => RecoveryError::PermissionDenied(err.to_string()),
        _ => RecoveryError::Io(err.to_string()),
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

    #[test]
    fn native_recovery_v1_legacy_decode_and_v2_bounds_checks() {
        // Real AXONREC1 v1 serialized fixture (no base_len field).
        let doc_key = "legacy-v1";
        let target_path = "/repo/src/old.rs";
        let payload = b"recovered v1 bytes";
        let base_hash = ContentHash::compute(b"orig");
        let payload_hash = ContentHash::compute(payload);
        let mut v1 = Vec::new();
        v1.extend_from_slice(JOURNAL_MAGIC);
        v1.extend_from_slice(&123_456u64.to_le_bytes());
        v1.push(1);
        v1.extend_from_slice(base_hash.as_bytes());
        v1.extend_from_slice(&(doc_key.len() as u32).to_le_bytes());
        v1.extend_from_slice(&(target_path.len() as u32).to_le_bytes());
        v1.extend_from_slice(&(payload.len() as u64).to_le_bytes());
        v1.extend_from_slice(doc_key.as_bytes());
        v1.extend_from_slice(target_path.as_bytes());
        v1.extend_from_slice(payload);
        v1.extend_from_slice(payload_hash.as_bytes());

        let decoded = decode_recovery_entry(&v1).unwrap();
        assert_eq!(decoded.doc_key, doc_key);
        assert_eq!(decoded.target_path, target_path);
        assert_eq!(decoded.base_hash, Some(base_hash));
        assert_eq!(decoded.base_len, None);
        assert_eq!(decoded.bytes, payload);
        assert_eq!(decoded.created_at_ms, 123_456);

        // AXONREC2 bad base_len tag rejected.
        let v2_entry = RecoveryEntry {
            doc_key: "v2-check".into(),
            target_path: "/repo/a.rs".into(),
            base_hash: Some(base_hash),
            base_len: Some(4),
            bytes: b"new".to_vec(),
            created_at_ms: 9,
        };
        let mut bad_tag = encode_recovery_entry(&v2_entry).unwrap();
        bad_tag[49] = 2;
        assert!(matches!(
            decode_recovery_entry(&bad_tag),
            Err(RecoveryError::Corrupt(_))
        ));

        // AXONREC2 truncated header / record length rejected.
        let valid_v2 = encode_recovery_entry(&v2_entry).unwrap();
        assert!(matches!(
            decode_recovery_entry(&valid_v2[..70]),
            Err(RecoveryError::Corrupt(_))
        ));
        assert!(matches!(
            decode_recovery_entry(&valid_v2[..valid_v2.len() - 1]),
            Err(RecoveryError::Corrupt(_))
        ));
    }
}
