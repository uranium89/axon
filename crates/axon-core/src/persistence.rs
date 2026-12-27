//! Integration between `axon_core::Document` and `axon_platform` save,
//! reload-conflict, and crash-recovery ports.

use crate::document::{Document, Edit, EditError, HistoryLimits, Origin, Revision, Transaction};
use axon_platform::{
    inspect_utf8, Clock, ContentHash, Durability, ExpectedState, FileSystem, FileVersion, FsError,
    LoadError, RecoveryEntry, RecoveryError, RecoveryJournal, SaveConflict, SaveError, SaveOutcome,
    SaveRequest, SymlinkPolicy,
};

/// Base storage identity observed when a document was opened, saved, or recovered.
///
/// Never fabricated from recovered payload bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BaseVersion {
    /// Complete observed base metadata (`hash` and `len`) from storage.
    Known(FileVersion),
    /// Legacy recovery record containing only the base SHA-256 hash (`base_len` unknown).
    HashOnly(ContentHash),
    /// New unsaved document with no existing file in storage.
    NewFile,
}

/// Last persisted metadata associated with an open document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedState {
    pub path: String,
    pub base: BaseVersion,
    /// `None` denotes an explicitly unsaved/dirty document (e.g., new buffer or
    /// document restored from a recovery journal).
    pub saved_revision: Option<Revision>,
}

impl SavedState {
    /// Return `true` when the document has unpersisted edits or was restored
    /// from recovery without a confirmed save.
    ///
    /// Because revisions are monotonic, undoing back to the saved text advances
    /// the revision past `saved_revision`, so `is_dirty` remains `true` until
    /// explicitly saved.
    pub fn is_dirty(&self, doc: &Document) -> bool {
        self.saved_revision != Some(doc.revision())
    }

    /// Return the full [`FileVersion`] only when both hash and length are known.
    pub fn version(&self) -> Option<FileVersion> {
        match self.base {
            BaseVersion::Known(v) => Some(v),
            BaseVersion::HashOnly(_) | BaseVersion::NewFile => None,
        }
    }
}

/// Outcome of attempting to reload a document from its [`FileSystem`] port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReloadOutcome {
    /// On-disk content matches the last observed version.
    Unchanged,
    /// Document was clean and has been updated via a revision-checked transaction.
    Reloaded {
        new_revision: Revision,
        version: FileVersion,
    },
    /// Document had unsaved local edits (or recovery state) while storage changed.
    Conflict {
        local_revision: Revision,
        saved_revision: Option<Revision>,
        disk_version: FileVersion,
    },
}

/// Errors returned by persistence and recovery helpers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PersistenceError {
    Fs(FsError),
    Load(LoadError),
    Save(SaveError),
    Recovery(RecoveryError),
    Edit(EditError),
}

impl From<FsError> for PersistenceError {
    fn from(err: FsError) -> Self {
        Self::Fs(err)
    }
}

impl From<LoadError> for PersistenceError {
    fn from(err: LoadError) -> Self {
        Self::Load(err)
    }
}

impl From<SaveError> for PersistenceError {
    fn from(err: SaveError) -> Self {
        Self::Save(err)
    }
}

impl From<RecoveryError> for PersistenceError {
    fn from(err: RecoveryError) -> Self {
        Self::Recovery(err)
    }
}

impl From<EditError> for PersistenceError {
    fn from(err: EditError) -> Self {
        Self::Edit(err)
    }
}

/// Load a valid UTF-8 document through `fs`, preserving BOM and line endings verbatim.
pub fn open_from_fs(
    fs: &dyn FileSystem,
    path: &str,
    max_bytes: Option<u64>,
    limits: HistoryLimits,
) -> Result<(Document, SavedState), PersistenceError> {
    let loaded = fs.load(path, max_bytes)?;
    let doc = Document::with_id(crate::DocumentId::default(), loaded.decoded.text, limits);
    let state = SavedState {
        path: loaded.path,
        base: BaseVersion::Known(loaded.version),
        saved_revision: Some(doc.revision()),
    };
    Ok((doc, state))
}

/// Save `doc` through `fs` using conflict detection against `state.base`.
///
/// For legacy [`BaseVersion::HashOnly`] records (missing `base_len`), checks
/// `fs.stat` to confirm the on-disk hash still matches before saving, never
/// fabricating a length from recovered bytes. On failure, `state` is unchanged
/// and in-memory edits are preserved.
pub fn save_to_fs(
    fs: &mut dyn FileSystem,
    doc: &Document,
    state: &mut SavedState,
    symlink_policy: SymlinkPolicy,
    durability: Durability,
) -> Result<SaveOutcome, PersistenceError> {
    save_bytes_to_fs(
        fs,
        doc.text().into_bytes(),
        doc.revision(),
        state,
        symlink_policy,
        durability,
    )
}

/// Save an immutable revision snapshot using the same optimistic storage check.
pub(crate) fn save_bytes_to_fs(
    fs: &mut dyn FileSystem,
    bytes: Vec<u8>,
    revision: Revision,
    state: &mut SavedState,
    symlink_policy: SymlinkPolicy,
    durability: Durability,
) -> Result<SaveOutcome, PersistenceError> {
    let expected = match state.base {
        BaseVersion::Known(ver) => ExpectedState::Unchanged {
            hash: ver.hash,
            len: ver.len,
        },
        BaseVersion::NewFile => ExpectedState::Missing,
        BaseVersion::HashOnly(expected_hash) => match fs.stat(&state.path)? {
            Some(actual) if actual.hash == expected_hash => ExpectedState::Unchanged {
                hash: actual.hash,
                len: actual.len,
            },
            actual => {
                return Err(PersistenceError::Save(SaveError::Conflict(Box::new(
                    SaveConflict {
                        expected: ExpectedState::Unchanged {
                            hash: expected_hash,
                            len: 0,
                        },
                        actual,
                    },
                ))));
            }
        },
    };
    let request = SaveRequest {
        path: state.path.clone(),
        bytes,
        expected,
        symlink_policy,
        durability,
    };
    let outcome = fs.save(&request)?;
    state.base = BaseVersion::Known(outcome.version);
    state.saved_revision = Some(revision);
    Ok(outcome)
}

/// Check storage for external updates and reload cleanly when `doc` is not dirty.
///
/// If `doc` has local unsaved edits (including any document restored from
/// recovery) and storage changed, returns [`ReloadOutcome::Conflict`] without
/// overwriting either side.
pub fn reload_from_fs(
    fs: &dyn FileSystem,
    doc: &mut Document,
    state: &mut SavedState,
    max_bytes: Option<u64>,
) -> Result<ReloadOutcome, PersistenceError> {
    let loaded = fs.load(&state.path, max_bytes)?;
    let matches_base = match state.base {
        BaseVersion::Known(v) => v.hash == loaded.version.hash && v.len == loaded.version.len,
        BaseVersion::HashOnly(h) => h == loaded.version.hash,
        BaseVersion::NewFile => false,
    };
    if matches_base {
        return Ok(ReloadOutcome::Unchanged);
    }
    if state.is_dirty(doc) {
        return Ok(ReloadOutcome::Conflict {
            local_revision: doc.revision(),
            saved_revision: state.saved_revision,
            disk_version: loaded.version,
        });
    }
    let full_len = doc.buffer().len_bytes();
    let group = doc.next_undo_group();
    let cs = doc.apply(Transaction {
        document: doc.id(),
        expected_revision: doc.revision(),
        edits: vec![Edit::new(0..full_len, loaded.decoded.text)],
        origin: Origin::Remote,
        undo_group: group,
    })?;
    state.base = BaseVersion::Known(loaded.version);
    state.saved_revision = Some(cs.after_revision);
    Ok(ReloadOutcome::Reloaded {
        new_revision: cs.after_revision,
        version: loaded.version,
    })
}

/// Write an opt-in recovery checkpoint for `doc` through `journal`, preserving
/// exact base hash and base length when known.
pub fn checkpoint_recovery(
    journal: &mut dyn RecoveryJournal,
    clock: &dyn Clock,
    doc_key: &str,
    doc: &Document,
    state: &SavedState,
) -> Result<ContentHash, PersistenceError> {
    let (base_hash, base_len) = match state.base {
        BaseVersion::Known(v) => (Some(v.hash), Some(v.len)),
        BaseVersion::HashOnly(h) => (Some(h), None),
        BaseVersion::NewFile => (None, None),
    };
    let entry = RecoveryEntry {
        doc_key: doc_key.to_owned(),
        target_path: state.path.clone(),
        base_hash,
        base_len,
        bytes: doc.text().into_bytes(),
        created_at_ms: clock.now_ms(),
    };
    Ok(journal.checkpoint(&entry)?)
}

/// Restore a recovery checkpoint if present, validating UTF-8 without rewriting bytes.
///
/// Restored documents are **always marked dirty/unsaved** (`saved_revision: None`)
/// and base metadata is **never fabricated** from recovered payload bytes.
pub fn restore_recovery(
    journal: &dyn RecoveryJournal,
    doc_key: &str,
    limits: HistoryLimits,
) -> Result<Option<(Document, SavedState)>, PersistenceError> {
    let Some(entry) = journal.load(doc_key)? else {
        return Ok(None);
    };
    let decoded = inspect_utf8(&entry.bytes)?;
    let doc = Document::with_id(crate::DocumentId::default(), decoded.text, limits);
    let base = match (entry.base_hash, entry.base_len) {
        (Some(hash), Some(len)) => BaseVersion::Known(FileVersion {
            len,
            hash,
            readonly: false,
            modified_ns: None,
        }),
        (Some(hash), None) => BaseVersion::HashOnly(hash),
        (None, _) => BaseVersion::NewFile,
    };
    let state = SavedState {
        path: entry.target_path,
        base,
        saved_revision: None,
    };
    Ok(Some((doc, state)))
}

/// Clear a recovery checkpoint after a successful save or explicit discard.
pub fn clear_recovery(
    journal: &mut dyn RecoveryJournal,
    doc_key: &str,
) -> Result<(), PersistenceError> {
    Ok(journal.clear(doc_key)?)
}
