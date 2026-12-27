//! Strict text-only single-document proposal. A model response is untrusted;
//! parsing is not approval, filesystem access or an editor mutation.
use crate::{
    context::ContextBundle,
    patch::{PatchError, PatchPlan, MAX_HUNKS, MAX_PATCH_BYTES},
};
use axon_core::{DocumentId, Edit, Editor};
use axon_platform::ContentHash;
use serde::Deserialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProposalError {
    Malformed,
    Limit,
    OutsideContext,
    Stale,
    InvalidRange,
    Overlap,
    Stage(PatchError),
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireProposal {
    kind: String,
    path: String,
    revision: u64,
    edits: Vec<WireEdit>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WireEdit {
    start_byte: usize,
    end_byte: usize,
    replacement: String,
}

/// Context-bound candidate, move-only. No execution or disk path API.
pub struct PatchProposal {
    context_digest: ContentHash,
    document: DocumentId,
    path: String,
    edits: Vec<Edit>,
}
impl PatchProposal {
    pub fn parse(text: &str, context: &ContextBundle) -> Result<Self, ProposalError> {
        if text.len() > MAX_PATCH_BYTES {
            return Err(ProposalError::Limit);
        }
        let raw: WireProposal = serde_json::from_str(text).map_err(|_| ProposalError::Malformed)?;
        if raw.kind != "axon.patch.v1" {
            return Err(ProposalError::Malformed);
        }
        if raw.edits.is_empty() || raw.edits.len() > MAX_HUNKS {
            return Err(ProposalError::Limit);
        }
        let entry = context
            .entries()
            .iter()
            .find(|e| e.path() == raw.path)
            .ok_or(ProposalError::OutsideContext)?;
        if raw.revision != entry.revision().get() {
            return Err(ProposalError::Stale);
        }
        let selection = entry.range();
        let content = entry.content();
        let boundary = |offset: usize| {
            content.is_char_boundary(offset)
                && !(offset > 0
                    && offset < content.len()
                    && content.as_bytes()[offset - 1] == b'\r'
                    && content.as_bytes()[offset] == b'\n')
        };
        let mut total = 0;
        let mut edits = Vec::with_capacity(raw.edits.len());
        for edit in raw.edits {
            if edit.start_byte > edit.end_byte {
                return Err(ProposalError::InvalidRange);
            }
            if edit.start_byte < selection.start || edit.end_byte > selection.end {
                return Err(ProposalError::OutsideContext);
            }
            if !boundary(edit.start_byte - selection.start)
                || !boundary(edit.end_byte - selection.start)
                || edit.replacement.contains('\0')
            {
                return Err(ProposalError::InvalidRange);
            }
            total += edit.end_byte - edit.start_byte;
            if total > MAX_PATCH_BYTES || edit.replacement.len() > MAX_PATCH_BYTES - total {
                return Err(ProposalError::Limit);
            }
            total += edit.replacement.len();
            edits.push(Edit::new(edit.start_byte..edit.end_byte, edit.replacement));
        }
        edits.sort_by_key(|e| (e.start_byte, e.end_byte));
        if edits
            .windows(2)
            .any(|p| p[0].end_byte > p[1].start_byte || p[0].start_byte == p[1].start_byte)
        {
            return Err(ProposalError::Overlap);
        }
        Ok(Self {
            context_digest: context.review_digest(),
            document: entry.id(),
            path: raw.path,
            edits,
        })
    }

    /// Separate trusted UI staging action. Never mutates an editor. Exact
    /// current document & path and original context must still match.
    pub fn stage(
        self,
        context: &ContextBundle,
        editor: &Editor,
        current: DocumentId,
        path: &str,
    ) -> Result<PatchPlan, ProposalError> {
        if context.review_digest() != self.context_digest
            || current != self.document
            || path != self.path
        {
            return Err(ProposalError::Stale);
        }
        PatchPlan::stage(
            context,
            editor,
            context.target(),
            current,
            path,
            &self.edits,
        )
        .map_err(ProposalError::Stage)
    }
}
