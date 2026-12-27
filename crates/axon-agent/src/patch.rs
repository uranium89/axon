//! Context-bound staged single-document patch review. Local editor memory only.
//! A context disclosure grant does not confer write permission.
use crate::context::{ContextBundle, Entry, Target};
use axon_core::{ChangeSet, Document, DocumentId, Edit, Editor, EditorError, Revision};
use axon_platform::ContentHash;
use std::ops::Range;

pub const MAX_HUNKS: usize = 64;
pub const MAX_PATCH_BYTES: usize = 64 << 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PatchError {
    TargetChanged,
    OutsideContext,
    StaleDocument,
    InvalidRange,
    Overlap,
    NoChange,
    Limit,
    ReviewMismatch,
    Core(EditorError),
}

/// One immutable, exact before/after replacement in reviewed original byte
/// coordinates. An inserted empty range is shown as an empty before string.
pub struct Hunk {
    range: Range<usize>,
    before: String,
    after: String,
}

impl Hunk {
    pub fn range(&self) -> Range<usize> {
        self.range.clone()
    }

    pub fn before(&self) -> &str {
        &self.before
    }

    pub fn after(&self) -> &str {
        &self.after
    }
}

/// Stage and present one existing document at a time. Not an execution grant:
/// the UI must separately approve the exact patch after reviewing the preview.
pub struct PatchPlan {
    target: Target,
    prompt: String,
    id: DocumentId,
    revision: Revision,
    path: String,
    selection: Range<usize>,
    original: String,
    result: String,
    hunks: Vec<Hunk>,
    digest: ContentHash,
}

impl PatchPlan {
    pub fn stage(
        context: &ContextBundle,
        editor: &Editor,
        target: &Target,
        document: DocumentId,
        logical_path: &str,
        proposed: &[Edit],
    ) -> Result<Self, PatchError> {
        if context.target() != target {
            return Err(PatchError::TargetChanged);
        }
        if proposed.is_empty() {
            return Err(PatchError::NoChange);
        }
        if proposed.len() > MAX_HUNKS {
            return Err(PatchError::Limit);
        }
        let entry = context
            .entries()
            .iter()
            .find(|entry| entry.id() == document && entry.path() == logical_path)
            .ok_or(PatchError::OutsideContext)?;
        let doc = editor
            .document(document)
            .map_err(|_| PatchError::StaleDocument)?;
        check_entry(doc, entry)?;
        let selection = entry.range();

        // Validate and sort references first, without copying unbounded
        // replacements supplied by a peer.
        let mut ordered: Vec<&Edit> = proposed.iter().collect();
        ordered.sort_by_key(|edit| (edit.start_byte, edit.end_byte));
        let mut total = 0usize;
        for edit in &ordered {
            let range = edit.range();
            if doc.buffer().validate_range(&range).is_err() {
                return Err(PatchError::InvalidRange);
            }
            if range.start < selection.start || range.end > selection.end {
                return Err(PatchError::OutsideContext);
            }
            let removed = range.end - range.start;
            if removed > MAX_PATCH_BYTES - total {
                return Err(PatchError::Limit);
            }
            total += removed;
            if edit.replacement.len() > MAX_PATCH_BYTES - total {
                return Err(PatchError::Limit);
            }
            total += edit.replacement.len();
        }
        for pair in ordered.windows(2) {
            if pair[0].end_byte > pair[1].start_byte || pair[0].start_byte == pair[1].start_byte {
                // Reject ambiguity even if the core would allow two
                // insertions at the same offset.
                return Err(PatchError::Overlap);
            }
        }

        let mut hunks = Vec::with_capacity(ordered.len());
        for edit in ordered {
            let before = doc
                .buffer()
                .slice(&edit.range())
                .map_err(|_| PatchError::InvalidRange)?
                .to_string();
            if before == edit.replacement {
                return Err(PatchError::NoChange);
            }
            hunks.push(Hunk {
                range: edit.range(),
                before,
                after: edit.replacement.clone(),
            });
        }
        let original = entry.content().to_string();
        let mut result = original.clone();
        for hunk in hunks.iter().rev() {
            result.replace_range(
                (hunk.range.start - selection.start)..(hunk.range.end - selection.start),
                &hunk.after,
            );
        }
        if original == result {
            return Err(PatchError::NoChange);
        }
        let mut plan = Self {
            target: target.clone(),
            prompt: context.prompt().into(),
            id: document,
            revision: entry.revision(),
            path: logical_path.into(),
            selection,
            original,
            result,
            hunks,
            digest: ContentHash::compute(b"uninitialized"),
        };
        plan.digest = plan.compute_digest();
        Ok(plan)
    }

    pub fn target(&self) -> &Target {
        &self.target
    }

    pub fn prompt(&self) -> &str {
        &self.prompt
    }

    pub fn document(&self) -> DocumentId {
        self.id
    }

    pub fn revision(&self) -> Revision {
        self.revision
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    pub fn selection(&self) -> Range<usize> {
        self.selection.clone()
    }

    pub fn before(&self) -> &str {
        &self.original
    }

    pub fn after(&self) -> &str {
        &self.result
    }

    pub fn hunks(&self) -> &[Hunk] {
        &self.hunks
    }

    pub fn digest(&self) -> ContentHash {
        self.digest
    }

    fn compute_digest(&self) -> ContentHash {
        let mut bytes = b"axon-agent-patch-review-v1\0".to_vec();
        field(&mut bytes, self.target.profile().as_bytes());
        number(&mut bytes, self.target.profile_generation());
        number(&mut bytes, self.target.workspace_generation());
        field(&mut bytes, self.target.session().as_bytes());
        number(&mut bytes, self.target.turn());
        field(&mut bytes, self.prompt.as_bytes());
        number(&mut bytes, self.id.0);
        number(&mut bytes, self.revision.get());
        field(&mut bytes, self.path.as_bytes());
        number(&mut bytes, self.selection.start as u64);
        number(&mut bytes, self.selection.end as u64);
        field(&mut bytes, self.original.as_bytes());
        field(&mut bytes, self.result.as_bytes());
        number(&mut bytes, self.hunks.len() as u64);
        for hunk in &self.hunks {
            number(&mut bytes, hunk.range.start as u64);
            number(&mut bytes, hunk.range.end as u64);
            field(&mut bytes, hunk.before.as_bytes());
            field(&mut bytes, hunk.after.as_bytes());
        }
        ContentHash::compute(&bytes)
    }

    /// Only the trusted local UI may call this after a separate explicit
    /// write review. A digest is not permission or proof of human action.
    pub fn approve(self, displayed_digest: ContentHash) -> Result<ApprovedPatch, PatchError> {
        if self.digest != displayed_digest {
            return Err(PatchError::ReviewMismatch);
        }
        Ok(ApprovedPatch { plan: self })
    }
}

/// Move-only, nonserializable local write approval. Dropping rejects the patch.
/// The approval is distinct from context disclosure and consumes on any apply
/// attempt, successful or failed. It is not a global replay registry.
///
/// ```compile_fail
/// use axon_agent::{context::Target, patch::ApprovedPatch};
/// use axon_core::Editor;
/// fn twice(patch: ApprovedPatch, editor: &mut Editor, target: &Target) {
///     let _ = patch.apply(editor, target, "prompt", "file.rs");
///     let _ = patch.apply(editor, target, "prompt", "file.rs");
/// }
/// ```
pub struct ApprovedPatch {
    plan: PatchPlan,
}

impl ApprovedPatch {
    /// Recheck the current routing and document under exclusive editor access.
    /// Published changes are a single fresh agent transaction retaining an
    /// exact inverse. Core stages on a copy, then maps attached views only on
    /// success. Never save to disk or permit a new/deleted file here.
    pub fn apply(
        self,
        editor: &mut Editor,
        target: &Target,
        prompt: &str,
        current_logical_path: &str,
    ) -> Result<ChangeSet, PatchError> {
        if target != &self.plan.target || prompt != self.plan.prompt {
            return Err(PatchError::TargetChanged);
        }
        if current_logical_path != self.plan.path {
            return Err(PatchError::StaleDocument);
        }
        let doc = editor
            .document(self.plan.id)
            .map_err(|_| PatchError::StaleDocument)?;
        if doc.revision() != self.plan.revision
            || doc
                .buffer()
                .slice(&self.plan.selection)
                .map_err(|_| PatchError::StaleDocument)?
                != self.plan.original.as_str()
        {
            return Err(PatchError::StaleDocument);
        }
        let edits = self
            .plan
            .hunks
            .into_iter()
            .map(|hunk| Edit::new(hunk.range, hunk.after))
            .collect();
        editor
            .apply_agent_edits_undoable(self.plan.id, self.plan.revision, edits)
            .map_err(PatchError::Core)
    }
}

fn check_entry(doc: &Document, entry: &Entry) -> Result<(), PatchError> {
    if doc.id() != entry.id() || doc.revision() != entry.revision() {
        return Err(PatchError::StaleDocument);
    }
    let selected = doc
        .buffer()
        .slice(&entry.range())
        .map_err(|_| PatchError::StaleDocument)?
        .to_string();
    if selected != entry.content() || ContentHash::compute(selected.as_bytes()) != entry.hash() {
        return Err(PatchError::StaleDocument);
    }
    Ok(())
}

fn field(bytes: &mut Vec<u8>, value: &[u8]) {
    number(bytes, value.len() as u64);
    bytes.extend_from_slice(value);
}

fn number(bytes: &mut Vec<u8>, value: u64) {
    bytes.extend_from_slice(&value.to_le_bytes());
}
