//! Linux owner-selected, reviewed recovery export. Never trusts a recorded
//! target for writing (legacy metadata is never returned). Anonymous inode
//! publication uses the exact pinned directory and cannot replace anything.
use super::{decode, NativeRecoveryJournal, MAX_RECOVERY_BYTES};
use crate::ContentHash;
use rustix::fs::{
    fchmod, fstat, fstatfs, fsync, linkat, open, openat, statat, AtFlags, FileType, Mode, OFlags,
    CWD, PROC_SUPER_MAGIC,
};
use std::{
    fs::File,
    io::Write,
    os::fd::{AsRawFd, OwnedFd},
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryCopyError {
    MissingRecord,
    InvalidRecord,
    InvalidDestination,
    DestinationExists,
    DestinationChanged,
    ReviewMismatch,
    RecordChanged,
    Unavailable,
    Write,
    Publish,
    PublishedUnverified,
}

/// No public payload/debug fields. The review is bound to exact record bytes,
/// owner-selected destination and the pinned directory identity.
pub struct RecoveryCopy<'a> {
    journal: &'a NativeRecoveryJournal,
    key: String,
    destination: PathBuf,
    parent: PathBuf,
    name: String,
    dir: OwnedFd,
    identity: (u64, u64),
    payload: Vec<u8>,
    record_hash: ContentHash,
    payload_hash: ContentHash,
    digest: ContentHash,
    source: Option<String>,
    legacy: bool,
}
fn identity(fd: &OwnedFd) -> Result<(u64, u64), RecoveryCopyError> {
    let s = fstat(fd).map_err(|_| RecoveryCopyError::Unavailable)?;
    if FileType::from_raw_mode(s.st_mode) != FileType::Directory {
        return Err(RecoveryCopyError::InvalidDestination);
    }
    Ok((s.st_dev, s.st_ino))
}

impl NativeRecoveryJournal {
    pub fn prepare_recovery_copy(
        &self,
        key: &str,
        dest: &Path,
        legacy: bool,
    ) -> Result<RecoveryCopy<'_>, RecoveryCopyError> {
        self.verify_dir()
            .map_err(|_| RecoveryCopyError::InvalidRecord)?;
        let record = self
            .bytes(key)
            .map_err(|_| RecoveryCopyError::InvalidRecord)?
            .ok_or(RecoveryCopyError::MissingRecord)?;
        let record_hash = ContentHash::compute(&record);
        let entry = decode(&record, key, legacy).map_err(|_| RecoveryCopyError::InvalidRecord)?;
        let destination =
            std::path::absolute(dest).map_err(|_| RecoveryCopyError::InvalidDestination)?;
        let text = destination
            .to_str()
            .ok_or(RecoveryCopyError::InvalidDestination)?;
        // Do not allow a control character to spoof the review display.
        if text.chars().any(char::is_control) || text.len() > 4096 {
            return Err(RecoveryCopyError::InvalidDestination);
        }
        let name = destination
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|n| !n.is_empty() && n.len() <= 255 && *n != "." && *n != "..")
            .ok_or(RecoveryCopyError::InvalidDestination)?
            .to_owned();
        let parent = destination
            .parent()
            .ok_or(RecoveryCopyError::InvalidDestination)?
            .to_path_buf();
        let dir = open(
            &parent,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|_| RecoveryCopyError::InvalidDestination)?;
        let id = identity(&dir)?;
        // Never publish inside the journal, even through a parent alias.
        let canonical_parent =
            std::fs::canonicalize(&parent).map_err(|_| RecoveryCopyError::InvalidDestination)?;
        let canonical_journal =
            std::fs::canonicalize(&self.dir).map_err(|_| RecoveryCopyError::InvalidDestination)?;
        if canonical_parent.starts_with(canonical_journal) || id == identity(&self.handle)? {
            return Err(RecoveryCopyError::InvalidDestination);
        }
        let source = if legacy {
            None
        } else {
            Some(entry.target_path)
        };
        // For verified V3, refuse the original target even if currently absent.
        // The payload-only legacy path is never consulted.
        // Existing targets (including original) are independently no-clobber.
        if source.as_ref().is_some_and(|s| {
            Path::new(s) == destination.as_path()
                || Path::new(s) == canonical_parent.join(&name)
                || std::path::absolute(s)
                    .is_ok_and(|p| p == destination || p == canonical_parent.join(&name))
        }) {
            return Err(RecoveryCopyError::InvalidDestination);
        }
        match statat(&dir, name.as_str(), AtFlags::SYMLINK_NOFOLLOW) {
            Ok(_) => return Err(RecoveryCopyError::DestinationExists),
            Err(rustix::io::Errno::NOENT) => {}
            Err(_) => return Err(RecoveryCopyError::InvalidDestination),
        }
        let payload = entry.bytes;
        if payload.len() > MAX_RECOVERY_BYTES {
            return Err(RecoveryCopyError::InvalidRecord);
        }
        let payload_hash = ContentHash::compute(&payload);
        let mut review = b"axon-recovery-copy-v1".to_vec();
        review.extend_from_slice(record_hash.as_bytes());
        review.extend_from_slice(payload_hash.as_bytes());
        review.extend_from_slice(&id.0.to_le_bytes());
        review.extend_from_slice(&id.1.to_le_bytes());
        review.push(u8::from(legacy));
        for value in [key, text] {
            review.extend_from_slice(&(value.len() as u64).to_le_bytes());
            review.extend_from_slice(value.as_bytes());
        }
        let digest = ContentHash::compute(&review);
        Ok(RecoveryCopy {
            journal: self,
            key: key.into(),
            destination,
            parent,
            name,
            dir,
            identity: id,
            payload,
            record_hash,
            payload_hash,
            digest,
            source,
            legacy,
        })
    }
}

impl RecoveryCopy<'_> {
    pub fn destination(&self) -> &Path {
        &self.destination
    }
    pub fn source(&self) -> Option<&str> {
        self.source.as_deref()
    }
    pub fn legacy(&self) -> bool {
        self.legacy
    }
    pub fn len(&self) -> usize {
        self.payload.len()
    }
    pub fn is_empty(&self) -> bool {
        self.payload.is_empty()
    }
    pub fn payload_hash(&self) -> ContentHash {
        self.payload_hash
    }
    pub fn record_hash(&self) -> ContentHash {
        self.record_hash
    }
    pub fn digest(&self) -> ContentHash {
        self.digest
    }
    fn verify_destination(&self) -> Result<(), RecoveryCopyError> {
        let current = statat(CWD, &self.parent, AtFlags::SYMLINK_NOFOLLOW)
            .map_err(|_| RecoveryCopyError::DestinationChanged)?;
        if FileType::from_raw_mode(current.st_mode) != FileType::Directory
            || (current.st_dev, current.st_ino) != self.identity
            || identity(&self.dir)? != self.identity
        {
            return Err(RecoveryCopyError::DestinationChanged);
        }
        Ok(())
    }
    fn verify_record(&self) -> Result<(), RecoveryCopyError> {
        let current = self
            .journal
            .bytes(&self.key)
            .map_err(|_| RecoveryCopyError::RecordChanged)?
            .ok_or(RecoveryCopyError::RecordChanged)?;
        if ContentHash::compute(&current) != self.record_hash {
            return Err(RecoveryCopyError::RecordChanged);
        }
        Ok(())
    }
    /// One-shot explicit approval. No pathname-based write or overwrite;
    /// if linking succeeds but directory durability fails report publication
    /// separately so callers never retry blindly.
    pub fn publish(self, confirmed: ContentHash) -> Result<(), RecoveryCopyError> {
        if confirmed != self.digest {
            return Err(RecoveryCopyError::ReviewMismatch);
        }
        self.verify_record()?;
        self.verify_destination()?;
        let proc = open(
            "/proc/self/fd",
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|_| RecoveryCopyError::Unavailable)?;
        if fstatfs(&proc)
            .map_err(|_| RecoveryCopyError::Unavailable)?
            .f_type
            != PROC_SUPER_MAGIC
        {
            return Err(RecoveryCopyError::Unavailable);
        }
        let fd = openat(
            &self.dir,
            ".",
            OFlags::TMPFILE | OFlags::RDWR | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )
        .map_err(|_| RecoveryCopyError::Unavailable)?;
        let mut file = File::from(fd);
        fchmod(&file, Mode::RUSR | Mode::WUSR).map_err(|_| RecoveryCopyError::Write)?;
        file.write_all(&self.payload)
            .map_err(|_| RecoveryCopyError::Write)?;
        file.sync_all().map_err(|_| RecoveryCopyError::Write)?;
        let st = fstat(&file).map_err(|_| RecoveryCopyError::Write)?;
        if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile
            || st.st_nlink != 0
            || st.st_size as u64 != self.payload.len() as u64
        {
            return Err(RecoveryCopyError::Write);
        }
        self.verify_record()?;
        self.verify_destination()?;
        linkat(
            &proc,
            file.as_raw_fd().to_string().as_str(),
            &self.dir,
            self.name.as_str(),
            AtFlags::SYMLINK_FOLLOW,
        )
        .map_err(|e| {
            if e == rustix::io::Errno::EXIST {
                RecoveryCopyError::DestinationExists
            } else {
                RecoveryCopyError::Publish
            }
        })?;
        fsync(&self.dir).map_err(|_| RecoveryCopyError::PublishedUnverified)?;
        self.verify_destination()
            .map_err(|_| RecoveryCopyError::PublishedUnverified)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{RecoveryEntry, RecoveryJournal};
    use std::{
        fs,
        sync::atomic::{AtomicU64, Ordering},
    };
    static SEQ: AtomicU64 = AtomicU64::new(0);
    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            let p = std::env::temp_dir().join(format!(
                "axon-copy-{}-{}",
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&p).unwrap();
            Self(p)
        }
        fn journal(&self) -> NativeRecoveryJournal {
            let mut j = NativeRecoveryJournal::open(self.0.join("journal")).unwrap();
            j.checkpoint(&self.entry()).unwrap();
            j
        }
        fn entry(&self) -> RecoveryEntry {
            RecoveryEntry {
                doc_key: "fixture".into(),
                target_path: self.0.join("source").to_str().unwrap().into(),
                base_hash: Some(ContentHash::compute(b"old")),
                base_len: Some(3),
                bytes: "\u{feff}界\r\n".as_bytes().to_vec(),
                created_at_ms: 9,
            }
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    #[test]
    fn exact_review_no_clobber_and_stale_record_or_directory_refused() {
        let f = Fixture::new();
        let j = f.journal();
        let output = f.0.join("new");
        let plan = j.prepare_recovery_copy("fixture", &output, false).unwrap();
        assert_eq!(
            plan.publish(ContentHash::compute(b"wrong")),
            Err(RecoveryCopyError::ReviewMismatch)
        );
        assert!(!output.exists());
        assert!(matches!(
            j.prepare_recovery_copy("fixture", &f.0.join("source"), false),
            Err(RecoveryCopyError::InvalidDestination)
        ));
        assert!(matches!(
            j.prepare_recovery_copy("fixture", &f.0.join("journal/new"), false),
            Err(RecoveryCopyError::InvalidDestination)
        ));
        let plan = j.prepare_recovery_copy("fixture", &output, false).unwrap();
        let digest = plan.digest();
        fs::write(&output, b"existing").unwrap();
        assert_eq!(
            plan.publish(digest),
            Err(RecoveryCopyError::DestinationExists)
        );
        assert_eq!(fs::read(&output).unwrap(), b"existing");
        let other = f.0.join("other");
        let plan = j.prepare_recovery_copy("fixture", &other, false).unwrap();
        let digest = plan.digest();
        let rec = f.0.join("journal/fixture.axonrec");
        let mut record = fs::read(&rec).unwrap();
        record[9] ^= 1;
        fs::write(&rec, &record).unwrap();
        assert_eq!(plan.publish(digest), Err(RecoveryCopyError::RecordChanged));
        assert!(!other.exists());
        drop(j);
        fs::remove_file(&rec).unwrap();
        let j = f.journal();
        let parent = f.0.join("destination");
        fs::create_dir(&parent).unwrap();
        let plan = j
            .prepare_recovery_copy("fixture", &parent.join("new"), false)
            .unwrap();
        let digest = plan.digest();
        let old = f.0.join("old-dir");
        fs::rename(&parent, &old).unwrap();
        fs::create_dir(&parent).unwrap();
        assert_eq!(
            plan.publish(digest),
            Err(RecoveryCopyError::DestinationChanged)
        );
        assert!(!parent.join("new").exists() && !old.join("new").exists());
        let plan = j.prepare_recovery_copy("fixture", &other, false).unwrap();
        let digest = plan.digest();
        plan.publish(digest).unwrap();
        assert_eq!(fs::read(other).unwrap(), f.entry().bytes);
        assert_eq!(j.load("fixture").unwrap(), Some(f.entry()));
    }
}
