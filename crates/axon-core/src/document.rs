//! Revision-checked document, multi-edit transactions, and bounded undo/redo history.

use axon_buffer::{LineEnding, RangeError, TextBuffer};
use std::fmt;
use std::ops::Range;

/// Opaque identifier for a document inside an editor instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct DocumentId(pub u64);

/// Opaque identifier for a view attached to a document.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct ViewId(pub u64);

/// Identifier grouping sequential user edits into one undo step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct UndoGroupId(pub u64);

/// Monotonic document revision. Never decrements, including across undo/redo.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Revision(pub(crate) u64);

impl Revision {
    /// Construct a revision from a raw monotonic counter.
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    /// Return the underlying monotonic counter value.
    pub const fn get(self) -> u64 {
        self.0
    }
}

impl fmt::Display for Revision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Source that originated a document transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    User,
    Lsp,
    Agent,
    Remote,
    Undo,
    Redo,
}

/// Single half-open UTF-8 byte replacement expressed in original coordinates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edit {
    pub start_byte: usize,
    pub end_byte: usize,
    pub replacement: String,
}

impl Edit {
    /// Construct an edit replacing `range` with `replacement`.
    pub fn new(range: Range<usize>, replacement: impl Into<String>) -> Self {
        Self {
            start_byte: range.start,
            end_byte: range.end,
            replacement: replacement.into(),
        }
    }

    /// Borrow the target half-open byte range.
    pub fn range(&self) -> Range<usize> {
        self.start_byte..self.end_byte
    }
}

/// Revision-checked batch of non-overlapping edits targeting one document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transaction {
    pub document: DocumentId,
    pub expected_revision: Revision,
    pub edits: Vec<Edit>,
    pub origin: Origin,
    pub undo_group: UndoGroupId,
}

/// Single change entry emitted after a transaction commits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    /// Range in the document **before** the transaction.
    pub old_range: Range<usize>,
    /// Range in the document **after** the transaction.
    pub new_range: Range<usize>,
    /// Length in UTF-8 bytes of the inserted text.
    pub inserted_len: usize,
}

/// Result metadata produced by a committed transaction, undo, or redo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeSet {
    pub document: DocumentId,
    pub before_revision: Revision,
    pub after_revision: Revision,
    pub origin: Origin,
    pub changes: Vec<Change>,
}

/// Errors returned when validating or applying a transaction or history command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditError {
    Stale,
    DocumentMismatch,
    InvalidRange(RangeError),
    OverlappingEdits,
    RevisionExhausted,
    UndoUnavailable,
    NothingToUndo,
    NothingToRedo,
}

/// Per-document undo history budget (bytes and group count).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HistoryLimits {
    pub max_bytes: usize,
    pub max_groups: usize,
}

impl Default for HistoryLimits {
    fn default() -> Self {
        Self {
            max_bytes: 32 * 1024 * 1024,
            max_groups: 1_000,
        }
    }
}

/// Summary of a document's undo history usage and dropped groups.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HistoryStats {
    pub undo_groups: usize,
    pub redo_groups: usize,
    pub bytes: usize,
    pub dropped_groups: usize,
}

#[derive(Debug, Clone)]
struct EditStep {
    /// Edits needed to undo this step (applied to the post-step text).
    inverse_edits: Vec<Edit>,
    /// Edits originally applied in this step (used on redo).
    forward_edits: Vec<Edit>,
    byte_cost: usize,
}

#[derive(Debug, Clone)]
struct HistoryEntry {
    undo_group: UndoGroupId,
    origin: Origin,
    steps: Vec<EditStep>,
    byte_cost: usize,
}

/// Authoritative rope-backed document with monotonic revisions and bounded history.
#[derive(Debug, Clone)]
pub struct Document {
    id: DocumentId,
    buffer: TextBuffer,
    revision: Revision,
    undo_stack: Vec<HistoryEntry>,
    redo_stack: Vec<HistoryEntry>,
    history_limits: HistoryLimits,
    history_bytes: usize,
    dropped_groups: usize,
    next_undo_group: u64,
}

impl Document {
    /// Create a new document with `DocumentId(0)` and default history limits.
    pub fn new(text: String) -> Self {
        Self::with_id(DocumentId::default(), text, HistoryLimits::default())
    }

    /// Create a document with an explicit ID and history limits.
    pub fn with_id(id: DocumentId, text: String, history_limits: HistoryLimits) -> Self {
        Self {
            id,
            buffer: TextBuffer::new(text),
            revision: Revision::default(),
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            history_limits,
            history_bytes: 0,
            dropped_groups: 0,
            next_undo_group: 1,
        }
    }

    /// Return the document's identifier.
    pub const fn id(&self) -> DocumentId {
        self.id
    }

    /// Return the current monotonic revision.
    pub const fn revision(&self) -> Revision {
        self.revision
    }

    /// Borrow the underlying [`TextBuffer`].
    pub fn buffer(&self) -> &TextBuffer {
        &self.buffer
    }

    /// Detected line-ending style of the document.
    pub fn line_ending(&self) -> LineEnding {
        self.buffer.line_ending()
    }

    /// Return `true` if the document begins with a UTF-8 BOM.
    pub fn has_bom(&self) -> bool {
        self.buffer.has_bom()
    }

    /// Return a zero-copy revisioned snapshot of the full document text.
    ///
    /// Note: the returned slice implements `PartialEq<&str>` and `Display`.
    pub fn snapshot(
        &self,
    ) -> (
        Revision,
        impl std::fmt::Display + PartialEq<&'static str> + '_,
    ) {
        (self.revision, self.buffer.rope().byte_slice(..))
    }

    /// Return the full document text as an owned `String`.
    pub fn text(&self) -> String {
        self.buffer.to_string()
    }

    /// Return current undo/redo history statistics.
    pub fn history_stats(&self) -> HistoryStats {
        HistoryStats {
            undo_groups: self.undo_stack.len(),
            redo_groups: self.redo_stack.len(),
            bytes: self.history_bytes,
            dropped_groups: self.dropped_groups,
        }
    }

    /// Allocate a fresh [`UndoGroupId`] scoped to this document.
    pub fn next_undo_group(&mut self) -> UndoGroupId {
        let id = UndoGroupId(self.next_undo_group);
        self.next_undo_group = self.next_undo_group.wrapping_add(1);
        id
    }

    /// Replace a single half-open UTF-8 byte range via a revision-checked transaction.
    ///
    /// Input line endings are stored literally.
    pub fn replace(
        &mut self,
        expected: Revision,
        bytes: Range<usize>,
        insert: &str,
    ) -> Result<Revision, EditError> {
        let group = self.next_undo_group();
        let tx = Transaction {
            document: self.id,
            expected_revision: expected,
            edits: vec![Edit::new(bytes, insert)],
            origin: Origin::User,
            undo_group: group,
        };
        Ok(self.apply(tx)?.after_revision)
    }

    /// Stage an agent change on an isolated in-memory copy. The original
    /// document and history remain untouched even if core edit/undo validation
    /// fails. Only the editor may publish the staged document and map views.
    pub(crate) fn stage_agent_edits(
        &self,
        expected: Revision,
        edits: Vec<Edit>,
    ) -> Result<(Self, ChangeSet), EditError> {
        if self.revision != expected {
            return Err(EditError::Stale);
        }
        // Reserve room for the next revision and an immediate undo.
        if expected.get() >= u64::MAX - 1 {
            return Err(EditError::RevisionExhausted);
        }
        let mut staged = self.clone();
        let mut group = staged.next_undo_group();
        // Raw transactions can supply group IDs. Never merge this separately
        // reviewed patch into an existing agent group with a colliding ID.
        if staged
            .undo_stack
            .last()
            .is_some_and(|entry| entry.origin == Origin::Agent && entry.undo_group == group)
        {
            group = staged.next_undo_group();
        }
        let change = staged.apply(Transaction {
            document: self.id,
            expected_revision: expected,
            edits,
            origin: Origin::Agent,
            undo_group: group,
        })?;
        if !staged
            .undo_stack
            .last()
            .is_some_and(|entry| entry.origin == Origin::Agent && entry.undo_group == group)
        {
            return Err(EditError::UndoUnavailable);
        }
        // Verify the retained inverse actually restores exact bytes. The
        // probe is discarded; published history retains the original revision.
        let mut probe = staged.clone();
        probe.undo().map_err(|_| EditError::UndoUnavailable)?;
        if probe.buffer.rope() != self.buffer.rope() {
            return Err(EditError::UndoUnavailable);
        }
        Ok((staged, change))
    }

    /// Validate and apply a revision-checked batch of non-overlapping edits atomically.
    pub fn apply(&mut self, tx: Transaction) -> Result<ChangeSet, EditError> {
        if tx.document != self.id {
            return Err(EditError::DocumentMismatch);
        }
        if tx.expected_revision != self.revision {
            return Err(EditError::Stale);
        }
        let next_rev = self
            .revision
            .0
            .checked_add(1)
            .ok_or(EditError::RevisionExhausted)?;

        let sorted = validate_and_sort_edits(&self.buffer, &tx.edits)?;
        let (step, changes) = Self::apply_sorted_edits(&mut self.buffer, &sorted)?;

        self.revision = Revision(next_rev);
        if !matches!(tx.origin, Origin::Undo | Origin::Redo) && step.byte_cost > 0 {
            self.clear_redo();
            self.push_undo(tx.undo_group, tx.origin, step);
        }

        Ok(ChangeSet {
            document: self.id,
            before_revision: tx.expected_revision,
            after_revision: self.revision,
            origin: tx.origin,
            changes,
        })
    }

    /// Undo the most recent history group, advancing to a new monotonic revision.
    pub fn undo(&mut self) -> Result<ChangeSet, EditError> {
        Ok(self.undo_with_steps()?.0)
    }

    pub(crate) fn undo_with_steps(&mut self) -> Result<(ChangeSet, Vec<Vec<Change>>), EditError> {
        let next_rev = self
            .revision
            .0
            .checked_add(1)
            .ok_or(EditError::RevisionExhausted)?;
        let entry = self.undo_stack.last().ok_or(EditError::NothingToUndo)?;
        let before = self.revision;
        let (all_changes, step_changes) = Self::apply_history_steps(
            &mut self.buffer,
            entry
                .steps
                .iter()
                .rev()
                .map(|step| step.inverse_edits.as_slice()),
        )?;
        // The entry has remained borrowed and unchanged during staging.
        let entry = self.undo_stack.pop().ok_or(EditError::NothingToUndo)?;
        self.revision = Revision(next_rev);
        self.redo_stack.push(entry);

        Ok((
            ChangeSet {
                document: self.id,
                before_revision: before,
                after_revision: self.revision,
                origin: Origin::Undo,
                changes: all_changes,
            },
            step_changes,
        ))
    }

    /// Redo the most recently undone history group, advancing to a new monotonic revision.
    pub fn redo(&mut self) -> Result<ChangeSet, EditError> {
        Ok(self.redo_with_steps()?.0)
    }

    pub(crate) fn redo_with_steps(&mut self) -> Result<(ChangeSet, Vec<Vec<Change>>), EditError> {
        let next_rev = self
            .revision
            .0
            .checked_add(1)
            .ok_or(EditError::RevisionExhausted)?;
        let entry = self.redo_stack.last().ok_or(EditError::NothingToRedo)?;
        let before = self.revision;
        let (all_changes, step_changes) = Self::apply_history_steps(
            &mut self.buffer,
            entry.steps.iter().map(|step| step.forward_edits.as_slice()),
        )?;
        let entry = self.redo_stack.pop().ok_or(EditError::NothingToRedo)?;
        self.revision = Revision(next_rev);
        self.undo_stack.push(entry);

        Ok((
            ChangeSet {
                document: self.id,
                before_revision: before,
                after_revision: self.revision,
                origin: Origin::Redo,
                changes: all_changes,
            },
            step_changes,
        ))
    }

    #[cfg(test)]
    pub(crate) fn set_revision_for_test(&mut self, rev: Revision) {
        self.revision = rev;
    }

    fn apply_history_steps<'a>(
        buffer: &mut TextBuffer,
        mut steps: impl ExactSizeIterator<Item = &'a [Edit]>,
    ) -> Result<(Vec<Change>, Vec<Vec<Change>>), EditError> {
        // Normal single-step undo/redo stays on the original fast path:
        // the underlying batch is already atomic. Multi-step groups must
        // stage the entire sequence before publishing any change.
        if steps.len() == 1 {
            let edits = steps.next().ok_or(EditError::UndoUnavailable)?;
            let sorted = validate_and_sort_edits(buffer, edits)?;
            let (_, changes) = Self::apply_sorted_edits(buffer, &sorted)?;
            return Ok((changes.clone(), vec![changes]));
        }
        let mut staged = buffer.clone();
        let mut all_changes = Vec::new();
        let mut step_changes = Vec::with_capacity(steps.len());
        for edits in steps {
            let sorted = validate_and_sort_edits(&staged, edits)?;
            let (_, changes) = Self::apply_sorted_edits(&mut staged, &sorted)?;
            all_changes.extend(changes.iter().cloned());
            step_changes.push(changes);
        }
        *buffer = staged;
        Ok((all_changes, step_changes))
    }

    fn apply_sorted_edits(
        buffer: &mut TextBuffer,
        sorted: &[Edit],
    ) -> Result<(EditStep, Vec<Change>), EditError> {
        // Capture deleted text before mutating so inverse edits are exact.
        let mut originals = Vec::with_capacity(sorted.len());
        for edit in sorted {
            let slice = buffer
                .slice(&edit.range())
                .map_err(EditError::InvalidRange)?;
            originals.push(slice.to_string());
        }

        // All coordinates refer to the original buffer. The batch owns
        // intermediate CRLF handling and never publishes partial mutations.
        match sorted {
            [] => {}
            [edit] => buffer
                .replace(&edit.range(), &edit.replacement)
                .map_err(EditError::InvalidRange)?,
            _ => {
                let replacements: Vec<_> = sorted
                    .iter()
                    .map(|edit| (edit.range(), edit.replacement.as_str()))
                    .collect();
                buffer
                    .replace_batch(&replacements)
                    .map_err(EditError::InvalidRange)?;
            }
        }

        // Build forward changes and post-edit inverse edits in ascending order.
        let mut delta: isize = 0;
        let mut inverse_edits = Vec::with_capacity(sorted.len());
        let mut changes = Vec::with_capacity(sorted.len());
        let mut byte_cost = 0usize;

        for (edit, original) in sorted.iter().zip(originals) {
            let new_start = (edit.start_byte as isize + delta) as usize;
            let new_end = new_start + edit.replacement.len();
            let old_len = edit.end_byte - edit.start_byte;
            delta += edit.replacement.len() as isize - old_len as isize;

            byte_cost = byte_cost
                .saturating_add(original.len())
                .saturating_add(edit.replacement.len());

            inverse_edits.push(Edit {
                start_byte: new_start,
                end_byte: new_end,
                replacement: original,
            });
            changes.push(Change {
                old_range: edit.range(),
                new_range: new_start..new_end,
                inserted_len: edit.replacement.len(),
            });
        }

        let inverse_edits = normalize_inverse_edits_for_crlf(buffer, inverse_edits);
        let stored_inverse_bytes: usize = inverse_edits
            .iter()
            .fold(0usize, |acc, e| acc.saturating_add(e.replacement.len()));
        let forward_bytes: usize = sorted
            .iter()
            .fold(0usize, |acc, e| acc.saturating_add(e.replacement.len()));
        let byte_cost = byte_cost.max(stored_inverse_bytes.saturating_add(forward_bytes));

        Ok((
            EditStep {
                inverse_edits,
                forward_edits: sorted.to_vec(),
                byte_cost,
            },
            changes,
        ))
    }

    fn push_undo(&mut self, undo_group: UndoGroupId, origin: Origin, step: EditStep) {
        let step_bytes = step.byte_cost;
        if let Some(top) = self.undo_stack.last_mut() {
            if top.undo_group == undo_group && top.origin == origin {
                top.steps.push(step);
                top.byte_cost = top.byte_cost.saturating_add(step_bytes);
                self.history_bytes = self.history_bytes.saturating_add(step_bytes);
                self.enforce_history_limits();
                return;
            }
        }
        self.undo_stack.push(HistoryEntry {
            undo_group,
            origin,
            steps: vec![step],
            byte_cost: step_bytes,
        });
        self.history_bytes = self.history_bytes.saturating_add(step_bytes);
        self.enforce_history_limits();
    }

    fn clear_redo(&mut self) {
        for entry in self.redo_stack.drain(..) {
            self.history_bytes = self.history_bytes.saturating_sub(entry.byte_cost);
        }
    }

    fn enforce_history_limits(&mut self) {
        while self.undo_stack.len() > self.history_limits.max_groups
            || (self.history_bytes > self.history_limits.max_bytes && !self.undo_stack.is_empty())
        {
            let dropped = self.undo_stack.remove(0);
            self.history_bytes = self.history_bytes.saturating_sub(dropped.byte_cost);
            self.dropped_groups = self.dropped_groups.saturating_add(1);
        }
    }
}

fn validate_and_sort_edits(buffer: &TextBuffer, edits: &[Edit]) -> Result<Vec<Edit>, EditError> {
    let mut sorted = edits.to_vec();
    for edit in &sorted {
        buffer
            .validate_range(&edit.range())
            .map_err(EditError::InvalidRange)?;
    }
    sorted.sort_by_key(|e| (e.start_byte, e.end_byte));
    for pair in sorted.windows(2) {
        if pair[1].start_byte < pair[0].end_byte {
            return Err(EditError::OverlappingEdits);
        }
    }
    Ok(sorted)
}

fn is_inside_crlf(buffer: &TextBuffer, offset: usize) -> bool {
    let rope = buffer.rope();
    offset > 0
        && offset < rope.len_bytes()
        && rope.byte(offset - 1) == b'\r'
        && rope.byte(offset) == b'\n'
}

/// Ensures post-edit inverse edits never have a start, end, or shared boundary
/// inside a CRLF pair created across an edit boundary.
///
/// Adjacent edits whose shared boundary splits `\r\n` are coalesced first,
/// then any outer edge still inside `\r\n` is widened by 1 byte to include the
/// pairing `\r` or `\n` verbatim.
fn normalize_inverse_edits_for_crlf(buffer: &TextBuffer, inverse_edits: Vec<Edit>) -> Vec<Edit> {
    let mut coalesced: Vec<Edit> = Vec::with_capacity(inverse_edits.len());
    for edit in inverse_edits {
        if let Some(prev) = coalesced.last_mut() {
            if prev.end_byte == edit.start_byte && is_inside_crlf(buffer, edit.start_byte) {
                prev.end_byte = edit.end_byte;
                prev.replacement.push_str(&edit.replacement);
                continue;
            }
        }
        coalesced.push(edit);
    }

    for edit in &mut coalesced {
        if is_inside_crlf(buffer, edit.start_byte) {
            edit.start_byte -= 1;
            edit.replacement.insert(0, '\r');
        }
        if is_inside_crlf(buffer, edit.end_byte) {
            edit.end_byte += 1;
            edit.replacement.push('\n');
        }
    }

    coalesced
}

#[cfg(test)]
mod atomic_history_tests {
    use super::*;

    fn grouped() -> Document {
        let mut doc = Document::new("abc".into());
        for (offset, text) in [(3, "d"), (4, "e")] {
            doc.apply(Transaction {
                document: doc.id(),
                expected_revision: doc.revision(),
                edits: vec![Edit::new(offset..offset, text)],
                origin: Origin::User,
                undo_group: UndoGroupId(1),
            })
            .unwrap();
        }
        doc
    }

    #[test]
    fn invalid_later_inverse_step_cannot_partially_undo_group() {
        let mut doc = grouped();
        // Deliberate corruption of a private history invariant, to verify
        // failure after a preceding valid step cannot publish any changes.
        doc.undo_stack[0].steps[0].inverse_edits[0].end_byte = usize::MAX;
        let revision = doc.revision();
        let stats = doc.history_stats();
        assert!(doc.undo().is_err());
        assert_eq!(doc.text(), "abcde");
        assert_eq!(doc.revision(), revision);
        assert_eq!(doc.history_stats(), stats);
        assert_eq!(doc.undo_stack.len(), 1);
    }

    #[test]
    fn invalid_later_forward_step_cannot_partially_redo_group() {
        let mut doc = grouped();
        doc.undo().unwrap();
        doc.redo_stack[0].steps[1].forward_edits[0].end_byte = usize::MAX;
        let revision = doc.revision();
        let stats = doc.history_stats();
        assert!(doc.redo().is_err());
        assert_eq!(doc.text(), "abc");
        assert_eq!(doc.revision(), revision);
        assert_eq!(doc.history_stats(), stats);
        assert_eq!(doc.redo_stack.len(), 1);
    }
}
