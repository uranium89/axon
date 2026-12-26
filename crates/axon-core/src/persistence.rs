//! Integration between `axon_core::Document` and `axon_platform` save,
//! reload-conflict, and crash-recovery ports.

use crate::document::{Document, Edit, EditError, HistoryLimits, Origin, Revision, Transaction};
use axon_platform::{
    inspect_utf8, Clock, ContentHash, Durability, ExpectedState, FileSystem, FileVersion,
    LoadError, RecoveryEntry, RecoveryError, RecoveryJournal, SaveError, SaveOutcome, SaveRequest,
    SymlinkPolicy,
};

/// Last persisted metadata associated with an open document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedState {
    pub path: String,
    pub version: Option<FileVersion>,
    pub saved_revision: Revision,
}

impl SavedState {
    /// Return `true` when the document has unpersisted edits relative to `saved_revision`.
    pub fn is_dirty(&self, doc: &Document) -> bool {
        doc.revision() != self.saved_revision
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
    /// Document had unsaved local edits while storage also changed.
    Conflict {
        local_revision: Revision,
        saved_revision: Revision,
        disk_version: FileVersion,
    },
}

/// Errors returned by persistence and recovery helpers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PersistenceError {
    Load(LoadError),
    Save(SaveError),
    Recovery(RecoveryError),
    Edit(EditError),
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
        version: Some(loaded.version),
        saved_revision: doc.revision(),
    };
    Ok((doc, state))
}

/// Save `doc` through `fs` using conflict detection against `state.version`.
///
/// On failure (conflict, symlink rejection, permission denied, temp/rename
/// error), `state` is left unchanged and in-memory edits are preserved.
pub fn save_to_fs(
    fs: &mut dyn FileSystem,
    doc: &Document,
    state: &mut SavedState,
    symlink_policy: SymlinkPolicy,
    durability: Durability,
) -> Result<SaveOutcome, PersistenceError> {
    let expected = match state.version {
        Some(ver) => ExpectedState::Unchanged {
            hash: ver.hash,
            len: ver.len,
        },
        None => ExpectedState::Missing,
    };
    let bytes = doc.text().into_bytes();
    let request = SaveRequest {
        path: state.path.clone(),
        bytes,
        expected,
        symlink_policy,
        durability,
    };
    let outcome = fs.save(&request)?;
    state.version = Some(outcome.version);
    state.saved_revision = doc.revision();
    Ok(outcome)
}

/// Check storage for external updates and reload cleanly when `doc` is not dirty.
///
/// If `doc` has local unsaved edits and storage changed, returns
/// [`ReloadOutcome::Conflict`] without overwriting either side.
pub fn reload_from_fs(
    fs: &dyn FileSystem,
    doc: &mut Document,
    state: &mut SavedState,
    max_bytes: Option<u64>,
) -> Result<ReloadOutcome, PersistenceError> {
    let loaded = fs.load(&state.path, max_bytes)?;
    if state
        .version
        .is_some_and(|v| v.hash == loaded.version.hash && v.len == loaded.version.len)
    {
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
    state.version = Some(loaded.version);
    state.saved_revision = cs.after_revision;
    Ok(ReloadOutcome::Reloaded {
        new_revision: cs.after_revision,
        version: loaded.version,
    })
}

/// Write an opt-in recovery checkpoint for `doc` through `journal`.
pub fn checkpoint_recovery(
    journal: &mut dyn RecoveryJournal,
    clock: &dyn Clock,
    doc_key: &str,
    doc: &Document,
    state: &SavedState,
) -> Result<ContentHash, PersistenceError> {
    let entry = RecoveryEntry {
        doc_key: doc_key.to_owned(),
        target_path: state.path.clone(),
        base_hash: state.version.map(|v| v.hash),
        bytes: doc.text().into_bytes(),
        created_at_ms: clock.now_ms(),
    };
    Ok(journal.checkpoint(&entry)?)
}

/// Restore a recovery checkpoint if present, validating UTF-8 without rewriting bytes.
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
    let version = entry.base_hash.map(|hash| FileVersion {
        len: entry.bytes.len() as u64,
        hash,
        readonly: false,
        modified_ns: None,
    });
    let state = SavedState {
        path: entry.target_path,
        version,
        saved_revision: doc.revision(),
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
