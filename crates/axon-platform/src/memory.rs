//! Portable in-memory fake filesystem and recovery journal with fault injection.

use std::collections::{BTreeMap, BTreeSet};

use crate::{
    check_expected, inspect_utf8, validate_path, validate_recovery_key, ContentHash, FileSystem,
    FileVersion, FsError, LoadError, LoadedFile, RecoveryEntry, RecoveryError, RecoveryJournal,
    SaveError, SaveOutcome, SaveRequest, SymlinkPolicy,
};

/// Injectable failure mode for testing atomic save error handling deterministically.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveFault {
    TempWrite(String),
    Rename(String),
    PermissionDenied(String),
}

#[derive(Debug, Clone)]
enum Entry {
    File {
        bytes: Vec<u8>,
        readonly: bool,
        modified_ns: u128,
    },
    Symlink {
        target: String,
    },
}

/// Deterministic in-memory [`FileSystem`] usable on both native and `wasm32`.
#[derive(Debug, Default)]
pub struct MemoryFileSystem {
    entries: BTreeMap<String, Entry>,
    dirs: BTreeSet<String>,
    next_modified_ns: u128,
    next_save_fault: Option<SaveFault>,
}

impl MemoryFileSystem {
    pub fn new() -> Self {
        Self::default()
    }

    /// Seed or replace a file with raw bytes (including binary or invalid UTF-8 fixtures).
    pub fn seed_file(&mut self, path: impl Into<String>, bytes: impl Into<Vec<u8>>) {
        let path = path.into();
        self.next_modified_ns += 1;
        self.entries.insert(
            path,
            Entry::File {
                bytes: bytes.into(),
                readonly: false,
                modified_ns: self.next_modified_ns,
            },
        );
    }

    pub fn set_readonly(&mut self, path: &str, readonly: bool) {
        if let Some(Entry::File { readonly: ro, .. }) = self.entries.get_mut(path) {
            *ro = readonly;
        }
    }

    pub fn add_dir(&mut self, path: impl Into<String>) {
        self.dirs.insert(path.into());
    }

    pub fn add_symlink(&mut self, link_path: impl Into<String>, target_path: impl Into<String>) {
        self.entries.insert(
            link_path.into(),
            Entry::Symlink {
                target: target_path.into(),
            },
        );
    }

    pub fn remove(&mut self, path: &str) {
        self.entries.remove(path);
        self.dirs.remove(path);
    }

    pub fn raw_bytes(&self, path: &str) -> Option<&[u8]> {
        match self.entries.get(path)? {
            Entry::File { bytes, .. } => Some(bytes.as_slice()),
            Entry::Symlink { .. } => None,
        }
    }

    /// Inject a one-shot failure on the next [`FileSystem::save`] call.
    pub fn inject_next_save_fault(&mut self, fault: SaveFault) {
        self.next_save_fault = Some(fault);
    }

    fn resolve_target(&self, path: &str, policy: SymlinkPolicy) -> Result<String, SaveError> {
        let mut current = path.to_owned();
        for _ in 0..16 {
            match self.entries.get(&current) {
                Some(Entry::Symlink { target }) => match policy {
                    SymlinkPolicy::Reject => return Err(SaveError::SymlinkRejected),
                    SymlinkPolicy::Follow => current = target.clone(),
                },
                _ => return Ok(current),
            }
        }
        Err(SaveError::Io("symlink loop detected".into()))
    }

    fn version_of(bytes: &[u8], readonly: bool, modified_ns: u128) -> FileVersion {
        FileVersion {
            len: bytes.len() as u64,
            hash: ContentHash::compute(bytes),
            readonly,
            modified_ns: Some(modified_ns),
        }
    }
}

impl FileSystem for MemoryFileSystem {
    fn stat(&self, path: &str) -> Result<Option<FileVersion>, FsError> {
        validate_path(path).map_err(FsError::InvalidPath)?;
        let mut current = path;
        for _ in 0..16 {
            match self.entries.get(current) {
                Some(Entry::File {
                    bytes,
                    readonly,
                    modified_ns,
                }) => return Ok(Some(Self::version_of(bytes, *readonly, *modified_ns))),
                Some(Entry::Symlink { target }) => current = target.as_str(),
                None => return Ok(None),
            }
        }
        Err(FsError::Io("symlink loop detected".into()))
    }

    fn load(&self, path: &str, max_bytes: Option<u64>) -> Result<LoadedFile, LoadError> {
        validate_path(path).map_err(LoadError::InvalidPath)?;
        if self.dirs.contains(path) {
            return Err(LoadError::IsDirectory);
        }
        let mut current = path;
        let mut hops = 0usize;
        let (bytes, readonly, modified_ns) = loop {
            match self.entries.get(current) {
                Some(Entry::File {
                    bytes,
                    readonly,
                    modified_ns,
                }) => break (bytes, *readonly, *modified_ns),
                Some(Entry::Symlink { target }) => {
                    hops += 1;
                    if hops > 16 {
                        return Err(LoadError::Io("symlink loop detected".into()));
                    }
                    current = target.as_str();
                }
                None => return Err(LoadError::NotFound),
            }
        };
        let len = bytes.len() as u64;
        if let Some(limit) = max_bytes {
            if len > limit {
                return Err(LoadError::TooLarge { len, limit });
            }
        }
        let decoded = inspect_utf8(bytes)?;
        let version = Self::version_of(bytes, readonly, modified_ns);
        Ok(LoadedFile {
            path: path.to_owned(),
            decoded,
            version,
        })
    }

    fn load_in_workspace(
        &self,
        root: &std::path::Path,
        path: &str,
        max_bytes: u64,
    ) -> Result<LoadedFile, LoadError> {
        use std::path::{Component, Path};
        let rel = Path::new(path)
            .strip_prefix(root)
            .map_err(|_| LoadError::InvalidPath("outside workspace".into()))?;
        if rel.as_os_str().is_empty()
            || !rel.components().all(|c| matches!(c, Component::Normal(_)))
            || matches!(self.entries.get(path), Some(Entry::Symlink { .. }))
        {
            return Err(LoadError::InvalidPath("unsafe workspace path".into()));
        }
        self.load(path, Some(max_bytes))
    }

    fn save(&mut self, request: &SaveRequest) -> Result<SaveOutcome, SaveError> {
        validate_path(&request.path).map_err(SaveError::InvalidPath)?;
        if self.dirs.contains(&request.path) {
            return Err(SaveError::IsDirectory);
        }

        let target = self.resolve_target(&request.path, request.symlink_policy)?;
        if self.dirs.contains(&target) {
            return Err(SaveError::IsDirectory);
        }

        let actual = match self.entries.get(&target) {
            Some(Entry::File {
                bytes,
                readonly,
                modified_ns,
            }) => {
                if *readonly {
                    return Err(SaveError::PermissionDenied("file is read-only".into()));
                }
                Some(Self::version_of(bytes, *readonly, *modified_ns))
            }
            Some(Entry::Symlink { .. }) => return Err(SaveError::SymlinkRejected),
            None => None,
        };

        check_expected(request.expected, actual)?;

        if let Some(fault) = self.next_save_fault.take() {
            return match fault {
                SaveFault::TempWrite(msg) => Err(SaveError::TempWriteFailed(msg)),
                SaveFault::Rename(msg) => Err(SaveError::RenameFailed(msg)),
                SaveFault::PermissionDenied(msg) => Err(SaveError::PermissionDenied(msg)),
            };
        }

        self.next_modified_ns += 1;
        let version = Self::version_of(&request.bytes, false, self.next_modified_ns);
        self.entries.insert(
            target,
            Entry::File {
                bytes: request.bytes.clone(),
                readonly: false,
                modified_ns: self.next_modified_ns,
            },
        );
        Ok(SaveOutcome {
            version,
            bytes_written: version.len,
        })
    }
}

/// Deterministic in-memory [`RecoveryJournal`] usable on both native and `wasm32`.
#[derive(Debug, Default)]
pub struct MemoryRecoveryJournal {
    entries: BTreeMap<String, RecoveryEntry>,
}

impl MemoryRecoveryJournal {
    pub fn new() -> Self {
        Self::default()
    }
}

impl RecoveryJournal for MemoryRecoveryJournal {
    fn checkpoint(&mut self, entry: &RecoveryEntry) -> Result<ContentHash, RecoveryError> {
        validate_recovery_key(&entry.doc_key)?;
        let hash = ContentHash::compute(&entry.bytes);
        self.entries.insert(entry.doc_key.clone(), entry.clone());
        Ok(hash)
    }

    fn load(&self, doc_key: &str) -> Result<Option<RecoveryEntry>, RecoveryError> {
        validate_recovery_key(doc_key)?;
        Ok(self.entries.get(doc_key).cloned())
    }

    fn clear(&mut self, doc_key: &str) -> Result<(), RecoveryError> {
        validate_recovery_key(doc_key)?;
        self.entries.remove(doc_key);
        Ok(())
    }

    fn list_keys(&self) -> Result<Vec<String>, RecoveryError> {
        Ok(self.entries.keys().cloned().collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Durability, ExpectedState, LineEnding};

    #[test]
    fn memory_save_preserves_bom_crlf_and_detects_conflicts() {
        let mut fs = MemoryFileSystem::new();
        let initial = b"\xef\xbb\xbfhello\r\nworld\r\n";
        fs.seed_file("doc.txt", initial);

        let loaded = fs.load("doc.txt", None).unwrap();
        assert!(loaded.decoded.has_bom);
        assert_eq!(loaded.decoded.line_ending, LineEnding::Crlf);

        // Simulate external modification before save.
        fs.seed_file("doc.txt", b"\xef\xbb\xbfchanged\r\n");
        let err = fs
            .save(&SaveRequest {
                path: "doc.txt".into(),
                bytes: b"\xef\xbb\xbfours\r\n".to_vec(),
                expected: ExpectedState::Unchanged {
                    hash: loaded.version.hash,
                    len: loaded.version.len,
                },
                symlink_policy: SymlinkPolicy::Reject,
                durability: Durability::SyncFile,
            })
            .unwrap_err();
        assert!(matches!(err, SaveError::Conflict(_)));
        assert_eq!(
            fs.raw_bytes("doc.txt"),
            Some(b"\xef\xbb\xbfchanged\r\n".as_slice())
        );
    }

    #[test]
    fn memory_save_rejects_symlinks_readonly_missing_and_faults() {
        let mut fs = MemoryFileSystem::new();
        fs.seed_file("target.txt", b"orig");
        fs.add_symlink("link.txt", "target.txt");
        fs.add_dir("dir");

        let target_v = fs.stat("target.txt").unwrap().unwrap();
        assert_eq!(
            fs.save(&SaveRequest {
                path: "link.txt".into(),
                bytes: b"new".to_vec(),
                expected: ExpectedState::Unchanged {
                    hash: target_v.hash,
                    len: target_v.len,
                },
                symlink_policy: SymlinkPolicy::Reject,
                durability: Durability::SyncFile,
            }),
            Err(SaveError::SymlinkRejected)
        );
        assert_eq!(fs.raw_bytes("target.txt"), Some(b"orig".as_slice()));

        // Explicit follow updates target.
        fs.save(&SaveRequest {
            path: "link.txt".into(),
            bytes: b"updated".to_vec(),
            expected: ExpectedState::Unchanged {
                hash: target_v.hash,
                len: target_v.len,
            },
            symlink_policy: SymlinkPolicy::Follow,
            durability: Durability::SyncFile,
        })
        .unwrap();
        assert_eq!(fs.raw_bytes("target.txt"), Some(b"updated".as_slice()));

        // Directory and readonly rejected without mutating original.
        assert_eq!(
            fs.save(&SaveRequest {
                path: "dir".into(),
                bytes: b"x".to_vec(),
                expected: ExpectedState::Missing,
                symlink_policy: SymlinkPolicy::Reject,
                durability: Durability::SyncFile,
            }),
            Err(SaveError::IsDirectory)
        );
        let updated_v = fs.stat("target.txt").unwrap().unwrap();
        fs.set_readonly("target.txt", true);
        assert!(matches!(
            fs.save(&SaveRequest {
                path: "target.txt".into(),
                bytes: b"no".to_vec(),
                expected: ExpectedState::Unchanged {
                    hash: updated_v.hash,
                    len: updated_v.len,
                },
                symlink_policy: SymlinkPolicy::Reject,
                durability: Durability::SyncFile,
            }),
            Err(SaveError::PermissionDenied(_))
        ));

        // Fault during rename leaves original intact.
        fs.set_readonly("target.txt", false);
        fs.inject_next_save_fault(SaveFault::Rename("simulated".into()));
        assert_eq!(
            fs.save(&SaveRequest {
                path: "target.txt".into(),
                bytes: b"lost".to_vec(),
                expected: ExpectedState::Unchanged {
                    hash: updated_v.hash,
                    len: updated_v.len,
                },
                symlink_policy: SymlinkPolicy::Reject,
                durability: Durability::SyncFile,
            }),
            Err(SaveError::RenameFailed("simulated".into()))
        );
        assert_eq!(fs.raw_bytes("target.txt"), Some(b"updated".as_slice()));
    }

    #[test]
    fn memory_load_enforces_size_limit_and_invalid_utf8() {
        let mut fs = MemoryFileSystem::new();
        fs.seed_file("big.txt", b"0123456789");
        fs.seed_file("bad.bin", [0x80, 0x81]);
        assert_eq!(
            fs.load("big.txt", Some(5)),
            Err(LoadError::TooLarge { len: 10, limit: 5 })
        );
        assert_eq!(
            fs.load("bad.bin", None),
            Err(LoadError::InvalidUtf8 { valid_up_to: 0 })
        );
    }

    #[test]
    fn memory_save_detects_external_delete_and_create_race() {
        let mut fs = MemoryFileSystem::new();
        fs.seed_file("a.txt", b"hello");
        let v = fs.stat("a.txt").unwrap().unwrap();
        let err = fs
            .save(&SaveRequest {
                path: "a.txt".into(),
                bytes: b"new".to_vec(),
                expected: ExpectedState::Missing,
                symlink_policy: SymlinkPolicy::Reject,
                durability: Durability::SyncFile,
            })
            .unwrap_err();
        assert!(matches!(
            err,
            SaveError::Conflict(ref c)
                if c.expected == ExpectedState::Missing && c.actual.is_some()
        ));
        fs.remove("a.txt");
        let err = fs
            .save(&SaveRequest {
                path: "a.txt".into(),
                bytes: b"new".to_vec(),
                expected: ExpectedState::Unchanged {
                    hash: v.hash,
                    len: v.len,
                },
                symlink_policy: SymlinkPolicy::Reject,
                durability: Durability::SyncFile,
            })
            .unwrap_err();
        assert!(matches!(
            err,
            SaveError::Conflict(ref c) if c.actual.is_none()
        ));
    }

    #[test]
    fn memory_recovery_journal_round_trip() {
        let mut journal = MemoryRecoveryJournal::new();
        let entry = RecoveryEntry {
            doc_key: "doc-1".into(),
            target_path: "/work/a.rs".into(),
            base_hash: Some(ContentHash::compute(b"base")),
            base_len: Some(4),
            bytes: b"\xef\xbb\xbfdraft\r\n".to_vec(),
            created_at_ms: 42,
        };
        let hash = journal.checkpoint(&entry).unwrap();
        assert_eq!(hash, ContentHash::compute(&entry.bytes));
        assert_eq!(journal.list_keys().unwrap(), vec!["doc-1".to_owned()]);
        assert_eq!(journal.load("doc-1").unwrap(), Some(entry));
        journal.clear("doc-1").unwrap();
        assert_eq!(journal.load("doc-1").unwrap(), None);
    }

    #[test]
    fn memory_symlink_loop_is_rejected() {
        let mut fs = MemoryFileSystem::new();
        fs.add_symlink("a", "b");
        fs.add_symlink("b", "a");
        assert!(matches!(fs.stat("a"), Err(FsError::Io(_))));
        assert!(matches!(fs.load("a", None), Err(LoadError::Io(_))));
    }
}
