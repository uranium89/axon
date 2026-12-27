//! Opt-in recovery storage. V3 checksums the complete record, including all
//! restore metadata. It is integrity checking, not authentication against the
//! journal owner. Unix I/O is relative to a pinned owner-only directory.
use super::TEMP_COUNTER;
#[cfg(target_os = "linux")]
mod copy;
use crate::{
    validate_path, validate_recovery_key, ContentHash, RecoveryEntry, RecoveryError,
    RecoveryJournal,
};
#[cfg(target_os = "linux")]
pub use copy::{RecoveryCopy, RecoveryCopyError};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::PathBuf,
    sync::atomic::Ordering,
};

const MAGIC1: &[u8; 8] = b"AXONREC1";
const MAGIC2: &[u8; 8] = b"AXONREC2";
const MAGIC3: &[u8; 8] = b"AXONREC3";
const HEADER1: usize = 65;
const HEADER3: usize = 74;
const TRAILER: usize = 32;
const MAX_KEY: usize = 128;
const MAX_PATH: usize = 4096;
pub const MAX_RECOVERY_BYTES: usize = 128 * 1024 * 1024;
const MAX_RECORD: usize = HEADER3 + MAX_KEY + MAX_PATH + MAX_RECOVERY_BYTES + TRAILER;
const MAX_DIRECTORY_ENTRIES: usize = 4096;

fn bad(msg: &str) -> RecoveryError {
    RecoveryError::Corrupt(msg.into())
}
fn denied(msg: &str) -> RecoveryError {
    RecoveryError::PermissionDenied(msg.into())
}
fn io_error(err: io::Error) -> RecoveryError {
    match err.kind() {
        io::ErrorKind::PermissionDenied => RecoveryError::PermissionDenied(err.to_string()),
        _ => RecoveryError::Io(err.to_string()),
    }
}

fn validate_entry(entry: &RecoveryEntry) -> Result<(), RecoveryError> {
    validate_recovery_key(&entry.doc_key)?;
    validate_path(&entry.target_path).map_err(|e| bad(&e))?;
    if entry.target_path.len() > MAX_PATH || entry.bytes.len() > MAX_RECOVERY_BYTES {
        return Err(bad("recovery record exceeds size limit"));
    }
    if entry.base_len.is_some() && entry.base_hash.is_none() {
        return Err(bad("base length without base hash"));
    }
    if entry.bytes.contains(&0) || std::str::from_utf8(&entry.bytes).is_err() {
        return Err(bad("recovery payload is not supported UTF-8 text"));
    }
    Ok(())
}

fn encode(entry: &RecoveryEntry) -> Result<Vec<u8>, RecoveryError> {
    validate_entry(entry)?;
    let mut out = Vec::with_capacity(
        HEADER3 + entry.doc_key.len() + entry.target_path.len() + entry.bytes.len() + TRAILER,
    );
    out.extend_from_slice(MAGIC3);
    out.extend_from_slice(&entry.created_at_ms.to_le_bytes());
    out.push(u8::from(entry.base_hash.is_some()));
    out.extend_from_slice(
        entry
            .base_hash
            .unwrap_or_else(|| ContentHash::from_bytes([0; 32]))
            .as_bytes(),
    );
    out.push(u8::from(entry.base_len.is_some()));
    out.extend_from_slice(&entry.base_len.unwrap_or(0).to_le_bytes());
    out.extend_from_slice(&(entry.doc_key.len() as u32).to_le_bytes());
    out.extend_from_slice(&(entry.target_path.len() as u32).to_le_bytes());
    out.extend_from_slice(&(entry.bytes.len() as u64).to_le_bytes());
    out.extend_from_slice(entry.doc_key.as_bytes());
    out.extend_from_slice(entry.target_path.as_bytes());
    out.extend_from_slice(&entry.bytes);
    let digest = ContentHash::compute(&out);
    out.extend_from_slice(digest.as_bytes());
    Ok(out)
}

fn decode(bytes: &[u8], expected_key: &str, legacy: bool) -> Result<RecoveryEntry, RecoveryError> {
    if bytes.len() < HEADER1 + TRAILER || bytes.len() > MAX_RECORD {
        return Err(bad("invalid recovery record size"));
    }
    let version = match &bytes[..8] {
        m if m == MAGIC3 => 3,
        m if m == MAGIC2 => 2,
        m if m == MAGIC1 => 1,
        _ => return Err(bad("invalid recovery magic")),
    };
    if version < 3 && !legacy {
        return Err(RecoveryError::LegacyUnverified);
    }
    if version == 3 && legacy {
        return Err(bad("not a legacy record"));
    }
    let header = if version == 1 { HEADER1 } else { HEADER3 };
    if bytes.len() < header + TRAILER {
        return Err(bad("truncated recovery header"));
    }
    let trailer = bytes.len() - TRAILER;
    let hash = ContentHash::from_bytes(
        bytes[trailer..]
            .try_into()
            .map_err(|_| bad("invalid checksum"))?,
    );
    if version == 3 && ContentHash::compute(&bytes[..trailer]) != hash {
        return Err(bad("record checksum mismatch"));
    }
    let timestamp = u64::from_le_bytes(bytes[8..16].try_into().map_err(|_| bad("bad timestamp"))?);
    let base = match bytes[16] {
        0 if bytes[17..49].iter().all(|b| *b == 0) => None,
        1 => Some(ContentHash::from_bytes(
            bytes[17..49].try_into().map_err(|_| bad("bad base hash"))?,
        )),
        _ => return Err(bad("invalid base hash tag or padding")),
    };
    let (base_len, offset) = if version >= 2 {
        let len = u64::from_le_bytes(
            bytes[50..58]
                .try_into()
                .map_err(|_| bad("bad base length"))?,
        );
        (
            match bytes[49] {
                0 if len == 0 => None,
                1 if base.is_some() => Some(len),
                _ => return Err(bad("invalid base length tag or padding")),
            },
            58,
        )
    } else {
        (None, 49)
    };
    let key_len = u32::from_le_bytes(
        bytes[offset..offset + 4]
            .try_into()
            .map_err(|_| bad("bad key length"))?,
    ) as usize;
    let path_len = u32::from_le_bytes(
        bytes[offset + 4..offset + 8]
            .try_into()
            .map_err(|_| bad("bad path length"))?,
    ) as usize;
    let data_len = usize::try_from(u64::from_le_bytes(
        bytes[offset + 8..offset + 16]
            .try_into()
            .map_err(|_| bad("bad payload length"))?,
    ))
    .map_err(|_| bad("payload length overflow"))?;
    if key_len == 0
        || key_len > MAX_KEY
        || path_len == 0
        || path_len > MAX_PATH
        || data_len > MAX_RECOVERY_BYTES
    {
        return Err(bad("recovery field exceeds size limit"));
    }
    let key_end = header + key_len;
    let path_end = key_end + path_len;
    let data_end = path_end + data_len;
    if data_end != trailer {
        return Err(bad("unexpected recovery record length"));
    }
    let key = std::str::from_utf8(&bytes[header..key_end]).map_err(|_| bad("invalid UTF-8 key"))?;
    if key != expected_key {
        return Err(bad("record key does not match requested key"));
    }
    let path =
        std::str::from_utf8(&bytes[key_end..path_end]).map_err(|_| bad("invalid UTF-8 path"))?;
    let payload = &bytes[path_end..data_end];
    if version < 3 && ContentHash::compute(payload) != hash {
        return Err(bad("legacy payload checksum mismatch"));
    }
    let entry = RecoveryEntry {
        doc_key: key.into(),
        target_path: path.into(),
        base_hash: base,
        base_len,
        bytes: payload.to_vec(),
        created_at_ms: timestamp,
    };
    validate_entry(&entry)?;
    Ok(entry)
}

/// Legacy data can be salvaged without trusting its path or base identity.
/// The caller must choose a new target explicitly; no metadata is returned.
#[derive(Debug, PartialEq, Eq)]
pub struct LegacyPayload {
    pub bytes: Vec<u8>,
}

#[derive(Debug)]
pub struct NativeRecoveryJournal {
    dir: PathBuf,
    #[cfg(unix)]
    handle: rustix::fd::OwnedFd,
    #[cfg(not(unix))]
    identity: std::time::SystemTime,
}

impl NativeRecoveryJournal {
    /// Open/create a private directory without chmod'ing an existing path.
    /// Paths must be owner-selected, with trusted parent directories.
    pub fn open(dir: impl Into<PathBuf>) -> Result<Self, RecoveryError> {
        let dir = std::path::absolute(dir.into()).map_err(io_error)?;
        match fs::symlink_metadata(&dir) {
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let builder = fs::DirBuilder::new();
                #[cfg(unix)]
                let builder = {
                    use std::os::unix::fs::DirBuilderExt;
                    let mut builder = builder;
                    builder.mode(0o700);
                    builder
                };
                match builder.create(&dir) {
                    Ok(()) => {}
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(e) => return Err(io_error(e)),
                }
            }
            Err(e) => return Err(io_error(e)),
        }
        #[cfg(unix)]
        {
            use rustix::fs::{open, Mode, OFlags};
            let handle = open(
                &dir,
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .map_err(|e| io_error(e.into()))?;
            let journal = Self { dir, handle };
            journal.verify_dir()?;
            Ok(journal)
        }
        #[cfg(not(unix))]
        {
            let meta = fs::symlink_metadata(&dir).map_err(io_error)?;
            if !meta.is_dir() || unsafe_type(&meta) {
                return Err(denied("unsafe recovery directory"));
            }
            let identity = meta.created().map_err(io_error)?;
            Ok(Self { dir, identity })
        }
    }
    /// Acquire a Linux process-lifetime exclusive lease on the pinned journal
    /// directory. All opt-in terminal instances cooperate; kernel releases
    /// the lock on process death. Not protection against unrelated owner I/O.
    #[cfg(target_os = "linux")]
    pub fn lock_terminal_session(&self) -> Result<(), RecoveryError> {
        use rustix::fs::{flock, FlockOperation};
        self.verify_dir()?;
        flock(&self.handle, FlockOperation::NonBlockingLockExclusive)
            .map_err(|_| denied("recovery directory already in use or locking unavailable"))
    }
    fn name(key: &str) -> Result<String, RecoveryError> {
        validate_recovery_key(key)?;
        Ok(format!("{key}.axonrec"))
    }
    #[cfg(unix)]
    fn verify_dir(&self) -> Result<(), RecoveryError> {
        use rustix::{
            fs::{fstat, statat, AtFlags, FileType, CWD},
            process::geteuid,
        };
        let held = fstat(&self.handle).map_err(|e| io_error(e.into()))?;
        let current =
            statat(CWD, &self.dir, AtFlags::SYMLINK_NOFOLLOW).map_err(|e| io_error(e.into()))?;
        if FileType::from_raw_mode(held.st_mode) != FileType::Directory
            || held.st_uid != geteuid().as_raw()
            || held.st_mode & 0o777 != 0o700
            || held.st_dev != current.st_dev
            || held.st_ino != current.st_ino
        {
            return Err(denied("recovery directory not private or identity changed"));
        }
        Ok(())
    }
    #[cfg(not(unix))]
    fn verify_dir(&self) -> Result<(), RecoveryError> {
        let m = fs::symlink_metadata(&self.dir).map_err(io_error)?;
        if !m.is_dir() || unsafe_type(&m) || m.created().map_err(io_error)? != self.identity {
            return Err(denied("unsafe or changed recovery directory"));
        }
        Ok(())
    }
    #[cfg(unix)]
    fn open_entry(&self, name: &str) -> Result<Option<File>, RecoveryError> {
        use rustix::{
            fs::{fstat, openat, statat, AtFlags, FileType, Mode, OFlags},
            process::geteuid,
        };
        self.verify_dir()?;
        let before = match statat(&self.handle, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(st) => st,
            Err(rustix::io::Errno::NOENT) => return Ok(None),
            Err(e) => return Err(io_error(e.into())),
        };
        if FileType::from_raw_mode(before.st_mode) != FileType::RegularFile
            || before.st_nlink != 1
            || before.st_uid != geteuid().as_raw()
            || before.st_mode & 0o777 != 0o600
        {
            return Err(denied("unsafe recovery entry"));
        }
        let fd = match openat(
            &self.handle,
            name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(fd) => fd,
            Err(e) => return Err(io_error(e.into())),
        };
        let st = fstat(&fd).map_err(|e| io_error(e.into()))?;
        if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile
            || st.st_nlink != 1
            || st.st_uid != geteuid().as_raw()
            || st.st_mode & 0o777 != 0o600
            || st.st_dev != before.st_dev
            || st.st_ino != before.st_ino
        {
            return Err(denied(
                "recovery entry must be owner-only regular single-link file",
            ));
        }
        Ok(Some(File::from(fd)))
    }
    #[cfg(not(unix))]
    fn open_entry(&self, name: &str) -> Result<Option<File>, RecoveryError> {
        self.verify_dir()?;
        let path = self.dir.join(name);
        let before = match fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(io_error(e)),
        };
        if !before.is_file() || unsafe_type(&before) {
            return Err(denied("unsafe recovery entry"));
        }
        let mut options = fs::OpenOptions::new();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.custom_flags(0x0020_0000); /* FILE_FLAG_OPEN_REPARSE_POINT */
        }
        let file = options.open(path).map_err(io_error)?;
        let after = file.metadata().map_err(io_error)?;
        if !after.is_file()
            || unsafe_type(&after)
            || after.created().map_err(io_error)? != before.created().map_err(io_error)?
        {
            return Err(denied("recovery entry changed"));
        }
        self.verify_dir()?;
        Ok(Some(file))
    }
    fn bytes(&self, key: &str) -> Result<Option<Vec<u8>>, RecoveryError> {
        let Some(file) = self.open_entry(&Self::name(key)?)? else {
            return Ok(None);
        };
        let len = file.metadata().map_err(io_error)?.len();
        if len > MAX_RECORD as u64 {
            return Err(bad("recovery record exceeds size limit"));
        }
        let mut bytes = Vec::with_capacity(len as usize);
        file.take(MAX_RECORD as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(io_error)?;
        if bytes.len() > MAX_RECORD || bytes.len() as u64 != len {
            return Err(bad("recovery record size changed"));
        }
        self.verify_dir()?;
        Ok(Some(bytes))
    }
    pub fn load_legacy_payload(&self, key: &str) -> Result<Option<LegacyPayload>, RecoveryError> {
        self.bytes(key)?
            .map(|b| decode(&b, key, true).map(|e| LegacyPayload { bytes: e.bytes }))
            .transpose()
    }
    #[cfg(unix)]
    fn write_record(&self, name: &str, encoded: &[u8]) -> Result<(), RecoveryError> {
        use rustix::fs::{fchmod, fsync, openat, renameat, unlinkat, AtFlags, Mode, OFlags};
        self.verify_dir()?;
        let temp = format!(
            ".axon-rec-tmp-{}-{}",
            std::process::id(),
            TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
        );
        let fd = openat(
            &self.handle,
            temp.as_str(),
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )
        .map_err(|e| io_error(e.into()))?;
        let mut file = File::from(fd);
        let result = (|| {
            // Set only the exclusively created descriptor, never an existing path.
            fchmod(&file, Mode::RUSR | Mode::WUSR).map_err(|e| io_error(e.into()))?;
            file.write_all(encoded).map_err(io_error)?;
            file.sync_all().map_err(io_error)?;
            self.verify_dir()?;
            // An unsafe existing name is not silently replaced. All rename
            // endpoints are relative to the pinned directory, not a path.
            self.open_entry(name)?;
            renameat(&self.handle, temp.as_str(), &self.handle, name)
                .map_err(|e| io_error(e.into()))?;
            fsync(&self.handle).map_err(|_| RecoveryError::MutationUnverified)?;
            self.verify_dir()
                .map_err(|_| RecoveryError::MutationUnverified)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = unlinkat(&self.handle, temp.as_str(), AtFlags::empty());
        }
        result
    }
    #[cfg(not(unix))]
    fn write_record(&self, name: &str, encoded: &[u8]) -> Result<(), RecoveryError> {
        self.verify_dir()?;
        let temp = self.dir.join(format!(
            ".axon-rec-tmp-{}-{}",
            std::process::id(),
            TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
            .map_err(io_error)?;
        let result = (|| {
            file.write_all(encoded).map_err(io_error)?;
            file.sync_all().map_err(io_error)?;
            drop(file);
            self.verify_dir()?;
            self.open_entry(name)?;
            fs::rename(&temp, self.dir.join(name)).map_err(io_error)?;
            self.verify_dir()
                .map_err(|_| RecoveryError::MutationUnverified)
        })();
        if result.is_err() && self.verify_dir().is_ok() {
            let _ = fs::remove_file(&temp);
        }
        result
    }
}

#[cfg(not(unix))]
fn unsafe_type(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_type().is_symlink() || meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

impl RecoveryJournal for NativeRecoveryJournal {
    fn checkpoint(&mut self, entry: &RecoveryEntry) -> Result<ContentHash, RecoveryError> {
        let encoded = encode(entry)?;
        let name = Self::name(&entry.doc_key)?;
        // Never overwrite an unreadable/corrupt/legacy checkpoint or reuse a
        // key for a different target as a side effect of checkpointing.
        if let Some(previous) = self.load(&entry.doc_key)? {
            if previous.target_path != entry.target_path {
                return Err(bad("recovery key belongs to another target"));
            }
        }
        self.write_record(&name, &encoded)?;
        Ok(ContentHash::compute(&entry.bytes))
    }
    fn load(&self, key: &str) -> Result<Option<RecoveryEntry>, RecoveryError> {
        self.bytes(key)?.map(|b| decode(&b, key, false)).transpose()
    }
    fn clear(&mut self, key: &str) -> Result<(), RecoveryError> {
        let name = Self::name(key)?;
        if self.open_entry(&name)?.is_none() {
            return Ok(());
        }
        self.verify_dir()?;
        #[cfg(unix)]
        {
            use rustix::fs::{fsync, unlinkat, AtFlags};
            unlinkat(&self.handle, name.as_str(), AtFlags::empty())
                .map_err(|e| io_error(e.into()))?;
            fsync(&self.handle).map_err(|_| RecoveryError::MutationUnverified)?;
            self.verify_dir()
                .map_err(|_| RecoveryError::MutationUnverified)?;
        }
        #[cfg(not(unix))]
        fs::remove_file(self.dir.join(name)).map_err(io_error)?;
        Ok(())
    }
    fn list_keys(&self) -> Result<Vec<String>, RecoveryError> {
        self.verify_dir()?;
        let mut keys = Vec::new();
        let mut add = |name: &str| {
            if let Some(key) = name.strip_suffix(".axonrec") {
                if validate_recovery_key(key).is_ok() {
                    keys.push(key.to_owned());
                }
            }
        };
        #[cfg(unix)]
        {
            for (index, item) in rustix::fs::Dir::read_from(&self.handle)
                .map_err(|e| io_error(e.into()))?
                .enumerate()
            {
                if index >= MAX_DIRECTORY_ENTRIES {
                    return Err(bad("recovery directory entry limit exceeded"));
                }
                let item = item.map_err(|e| io_error(e.into()))?;
                if let Ok(name) = item.file_name().to_str() {
                    add(name);
                }
            }
        }
        #[cfg(not(unix))]
        {
            for (index, item) in fs::read_dir(&self.dir).map_err(io_error)?.enumerate() {
                if index >= MAX_DIRECTORY_ENTRIES {
                    return Err(bad("recovery directory entry limit exceeded"));
                }
                if let Some(name) = item.map_err(io_error)?.file_name().to_str() {
                    add(name);
                }
            }
        }
        self.verify_dir()?;
        // Reject unsafe entries rather than presenting them as valid journals.
        for key in &keys {
            if self.open_entry(&Self::name(key)?)?.is_none() {
                return Err(bad("recovery entry disappeared during listing"));
            }
        }
        keys.sort();
        Ok(keys)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            let p = std::env::temp_dir().join(format!(
                "axon-rec3-{}-{}",
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&p).unwrap();
            Self(p)
        }
        fn journal(&self) -> NativeRecoveryJournal {
            NativeRecoveryJournal::open(self.0.join("journal")).unwrap()
        }
        fn record(&self, key: &str) -> PathBuf {
            self.0.join("journal").join(format!("{key}.axonrec"))
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    fn entry() -> RecoveryEntry {
        RecoveryEntry {
            doc_key: "file".into(),
            target_path: "/work/file.txt".into(),
            base_hash: Some(ContentHash::compute(b"old")),
            base_len: Some(3),
            bytes: "\u{feff}界\r\n🦀".as_bytes().to_vec(),
            created_at_ms: 42,
        }
    }
    fn legacy(e: &RecoveryEntry, version: u8) -> Vec<u8> {
        let mut b = encode(e).unwrap();
        b[..8].copy_from_slice(if version == 1 { MAGIC1 } else { MAGIC2 });
        if version == 1 {
            b.drain(49..58);
        }
        let len = b.len();
        b[len - 32..].copy_from_slice(ContentHash::compute(&e.bytes).as_bytes());
        b
    }
    #[test]
    fn v3_every_single_byte_mutation_and_truncation_is_refused() {
        let e = entry();
        let b = encode(&e).unwrap();
        assert_eq!(decode(&b, "file", false).unwrap(), e);
        // Every offset includes magic, timestamp, base hash, base length,
        // field sizes, key, target, payload and trailer.
        for n in 0..b.len() {
            let mut changed = b.clone();
            changed[n] ^= 0x01;
            assert!(decode(&changed, "file", false).is_err(), "mutation at {n}");
            assert!(decode(&b[..n], "file", false).is_err(), "truncation at {n}");
        }
        let mut trailing = b.clone();
        trailing.push(0);
        assert!(decode(&trailing, "file", false).is_err());
        assert!(decode(&b, "other", false).is_err());
    }
    #[test]
    fn recomputed_digest_does_not_bypass_structural_constraints() {
        let e = entry();
        let b = encode(&e).unwrap();
        for n in [16, 49] {
            let mut changed = b.clone();
            changed[n] = 2;
            let end = changed.len() - TRAILER;
            let h = ContentHash::compute(&changed[..end]);
            changed[end..].copy_from_slice(h.as_bytes());
            assert!(decode(&changed, "file", false).is_err());
        }
        for (offset, length) in [(58, 4), (62, 4), (66, 8)] {
            let mut changed = b.clone();
            changed[offset..offset + length].fill(255);
            let end = changed.len() - TRAILER;
            let h = ContentHash::compute(&changed[..end]);
            changed[end..].copy_from_slice(h.as_bytes());
            assert!(decode(&changed, "file", false).is_err());
        }
        let mut invalid = e.clone();
        invalid.base_hash = None;
        assert!(encode(&invalid).is_err());
        invalid = e.clone();
        invalid.target_path = "a\0b".into();
        assert!(encode(&invalid).is_err());
        invalid = e.clone();
        invalid.target_path = "x".repeat(MAX_PATH + 1);
        assert!(encode(&invalid).is_err());
        invalid = e;
        invalid.bytes = vec![0xff];
        assert!(encode(&invalid).is_err());
    }
    #[test]
    fn v3_structural_mutation_corpus_recomputed_digest_is_canonical_or_refused() {
        const CASES: usize = 1024;
        const SEED: u64 = 0xa31d_2026_1227_0128;
        let mut seed = SEED;
        let mut draw = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed as usize
        };
        let original = encode(&entry()).unwrap();
        let (mut accepted, mut refused) = (0, 0);
        for case in 0..CASES {
            let mut body = original[..original.len() - TRAILER].to_vec();
            // Mutate pre-checksum metadata, key/path or payload, including
            // structural insert/delete and arbitrary replacement. Re-signing
            // here models an attacker able to recompute an unkeyed digest.
            for _ in 0..1 + draw() % 6 {
                let pos = draw() % (body.len() + 1);
                match draw() % 3 {
                    0 if pos < body.len() => body[pos] = draw() as u8,
                    1 if pos < body.len() => {
                        body.remove(pos);
                    }
                    _ => body.insert(pos, draw() as u8),
                }
            }
            let hash = ContentHash::compute(&body);
            body.extend_from_slice(hash.as_bytes());
            match decode(&body, "file", false) {
                Ok(parsed) => {
                    // Digest-valid structural mutations can be legitimate
                    // records: never imply that a digest authenticates owner.
                    assert_eq!(encode(&parsed).unwrap(), body, "case {case}");
                    assert_eq!(parsed.doc_key, "file", "case {case}");
                    accepted += 1;
                }
                Err(_) => refused += 1,
            }
        }
        assert!(accepted > 0 && refused > 0);
        eprintln!("recovery structural mutation seed={SEED:x}, cases={CASES}, canonical={accepted}, refused={refused}");
    }

    #[test]
    fn legacy_payload_salvage_never_returns_unverified_target_or_base() {
        let f = Fixture::new();
        let mut j = f.journal();
        let e = entry();
        j.checkpoint(&e).unwrap();
        let p = f.record("file");
        for version in [1, 2] {
            let b = legacy(&e, version);
            fs::write(&p, &b).unwrap();
            assert_eq!(j.load("file"), Err(RecoveryError::LegacyUnverified));
            assert_eq!(
                j.load_legacy_payload("file").unwrap(),
                Some(LegacyPayload {
                    bytes: e.bytes.clone()
                })
            );
            assert_eq!(j.checkpoint(&e), Err(RecoveryError::LegacyUnverified));
            assert_eq!(fs::read(&p).unwrap(), b);
        }
        assert!(j.load_legacy_payload("absent").unwrap().is_none());
        // A different requested key is never accepted, even for salvage.
        fs::rename(&p, f.record("wrong")).unwrap();
        assert!(j.load_legacy_payload("wrong").is_err());
    }
    #[test]
    fn atomic_replacement_invalid_attempt_and_partial_temp_keep_last_checkpoint() {
        let f = Fixture::new();
        let mut j = f.journal();
        let e = entry();
        j.checkpoint(&e).unwrap();
        let p = f.record("file");
        let original = fs::read(&p).unwrap();
        let mut invalid = e.clone();
        invalid.bytes = vec![0];
        assert!(j.checkpoint(&invalid).is_err());
        invalid = e.clone();
        invalid.target_path = "wrong".into();
        assert!(j.checkpoint(&invalid).is_err());
        fs::write(f.0.join("journal/.axon-rec-tmp-interrupted"), b"partial").unwrap();
        assert_eq!(j.list_keys().unwrap(), vec!["file"]);
        assert_eq!(fs::read(&p).unwrap(), original);
        assert_eq!(j.load("file").unwrap(), Some(e.clone()));
        let mut next = e;
        next.bytes = b"new snapshot".to_vec();
        j.checkpoint(&next).unwrap();
        assert_eq!(j.load("file").unwrap(), Some(next));
        let mut bad_bytes = fs::read(&p).unwrap();
        bad_bytes[20] ^= 1;
        fs::write(&p, &bad_bytes).unwrap();
        assert!(j.checkpoint(&entry()).is_err());
        assert_eq!(fs::read(&p).unwrap(), bad_bytes);
    }
    #[test]
    fn oversized_file_rejected_before_payload_read() {
        let f = Fixture::new();
        let mut j = f.journal();
        j.checkpoint(&entry()).unwrap();
        let p = f.record("file");
        let file = fs::OpenOptions::new().write(true).open(&p).unwrap();
        file.set_len(MAX_RECORD as u64 + 1).unwrap();
        assert!(matches!(j.load("file"), Err(RecoveryError::Corrupt(_))));
    }
    #[cfg(unix)]
    #[test]
    fn descriptor_relative_no_symlink_hardlink_fifo_or_directory_replacement() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let f = Fixture::new();
        let mut j = f.journal();
        let e = entry();
        j.checkpoint(&e).unwrap();
        let dir = f.0.join("journal");
        let p = f.record("file");
        let outside = f.0.join("outside");
        fs::rename(&p, &outside).unwrap();
        symlink(&outside, &p).unwrap();
        assert!(j.load("file").is_err());
        assert!(j.checkpoint(&e).is_err());
        assert!(j.clear("file").is_err());
        fs::remove_file(&p).unwrap();
        fs::hard_link(&outside, &p).unwrap();
        assert!(j.load("file").is_err());
        assert!(j.checkpoint(&e).is_err());
        assert!(j.clear("file").is_err());
        fs::remove_file(&p).unwrap();
        rustix::fs::mknodat(
            rustix::fs::CWD,
            &p,
            rustix::fs::FileType::Fifo,
            rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR,
            0,
        )
        .unwrap();
        assert!(j.load("file").is_err());
        assert!(j.list_keys().is_err());
        fs::remove_file(&p).unwrap();
        assert_eq!(fs::read(&outside).unwrap(), encode(&e).unwrap());
        let old = f.0.join("old");
        fs::rename(&dir, &old).unwrap();
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(j.checkpoint(&e).is_err());
        assert!(j.load("file").is_err());
        assert!(j.list_keys().is_err());
        assert!(fs::read_dir(&dir).unwrap().next().is_none());
        let public = f.0.join("public");
        fs::create_dir(&public).unwrap();
        fs::set_permissions(&public, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(NativeRecoveryJournal::open(&public).is_err());
        assert_eq!(
            fs::metadata(&public).unwrap().permissions().mode() & 0o777,
            0o755
        );
        let link = f.0.join("link");
        symlink(&public, &link).unwrap();
        assert!(NativeRecoveryJournal::open(link).is_err());
        assert_eq!(
            fs::metadata(&public).unwrap().permissions().mode() & 0o777,
            0o755
        );
    }
}
