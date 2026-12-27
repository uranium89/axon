//! Local review boundary for explicit in-memory document context.
//! No filesystem lookup, provider call, network transfer or permission callback.
use crate::{wire::safe_id, MAX_PROMPT};
use axon_core::{Document, DocumentId, Revision};
use axon_platform::ContentHash;
use std::ops::Range;

pub const MAX_SELECTIONS: usize = 16;
pub const MAX_CONTEXT_BYTES: usize = 64 << 10;
pub const MAX_PATH_BYTES: usize = 1024;
const MAX_PROFILE_BYTES: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContextError {
    InvalidTarget,
    InvalidPrompt,
    InvalidPath,
    InvalidRange,
    DuplicateSelection,
    Limit,
    ReviewMismatch,
    TargetChanged,
    StaleSelection,
}

/// Trusted local routing metadata. A profile is a symbolic configuration
/// identifier, not a model ID, executable, endpoint, API key or credential.
/// Generations must be changed by the caller when the workspace or profile
/// binding changes. Session and turn must identify one intended dispatch.
#[derive(Clone, PartialEq, Eq)]
pub struct Target {
    profile: String,
    profile_generation: u64,
    workspace_generation: u64,
    session: String,
    turn: u64,
}

impl Target {
    pub fn new(
        profile: &str,
        profile_generation: u64,
        workspace_generation: u64,
        session: &str,
        turn: u64,
    ) -> Result<Self, ContextError> {
        if profile.is_empty()
            || profile.len() > MAX_PROFILE_BYTES
            || !profile
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
            || !safe_id(session)
            || session.chars().any(display_control)
            || profile_generation == 0
            || workspace_generation == 0
            || turn == 0
        {
            return Err(ContextError::InvalidTarget);
        }
        Ok(Self {
            profile: profile.into(),
            profile_generation,
            workspace_generation,
            session: session.into(),
            turn,
        })
    }

    pub fn profile(&self) -> &str {
        &self.profile
    }

    pub fn profile_generation(&self) -> u64 {
        self.profile_generation
    }

    pub fn workspace_generation(&self) -> u64 {
        self.workspace_generation
    }

    pub fn session(&self) -> &str {
        &self.session
    }

    pub fn turn(&self) -> u64 {
        self.turn
    }
}

/// A selection deliberately supplied by the trusted editor, from its
/// authoritative document already in memory. No paths are opened here.
pub struct Selection<'a> {
    pub document: &'a Document,
    pub logical_path: &'a str,
    pub range: Range<usize>,
}

/// Immutable preview entry. Only bytes in the selected range are copied.
/// The path is a display/routing label, not a host filesystem authorization.
#[derive(PartialEq, Eq)]
pub struct Entry {
    id: DocumentId,
    revision: Revision,
    path: String,
    range: Range<usize>,
    content: String,
    hash: ContentHash,
}

impl Entry {
    /// Capture an explicit range for a local preview without any target,
    /// prompt, approval or grant. The returned entry cannot dispatch context.
    pub fn preview(selection: &Selection<'_>) -> Result<Self, ContextError> {
        Self::capture(selection, MAX_CONTEXT_BYTES)
    }

    fn capture(selection: &Selection<'_>, remaining: usize) -> Result<Self, ContextError> {
        if !valid_path(selection.logical_path) {
            return Err(ContextError::InvalidPath);
        }
        let range = &selection.range;
        let buffer = selection.document.buffer();
        if range.is_empty() || buffer.validate_range(range).is_err() {
            return Err(ContextError::InvalidRange);
        }
        if range.end - range.start > remaining {
            return Err(ContextError::Limit);
        }
        let content = buffer
            .slice(range)
            .map_err(|_| ContextError::InvalidRange)?
            .to_string();
        let hash = ContentHash::compute(content.as_bytes());
        Ok(Self {
            id: selection.document.id(),
            revision: selection.document.revision(),
            path: selection.logical_path.into(),
            range: range.clone(),
            content,
            hash,
        })
    }

    pub fn id(&self) -> DocumentId {
        self.id
    }

    pub fn revision(&self) -> Revision {
        self.revision
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    pub fn range(&self) -> Range<usize> {
        self.range.clone()
    }

    pub fn content(&self) -> &str {
        &self.content
    }

    pub fn hash(&self) -> ContentHash {
        self.hash
    }
}

/// Capture only explicitly selected bytes, never whole documents. Caller
/// must serialize capture with the authoritative editor revision.
pub fn capture_entries(selections: &[Selection<'_>]) -> Result<Vec<Entry>, ContextError> {
    if selections.len() > MAX_SELECTIONS {
        return Err(ContextError::Limit);
    }
    let mut total = 0;
    let mut entries: Vec<Entry> = Vec::with_capacity(selections.len());
    for selection in selections {
        if entries.iter().any(|entry| {
            entry.id == selection.document.id()
                || entry.path.eq_ignore_ascii_case(selection.logical_path)
        }) {
            return Err(ContextError::DuplicateSelection);
        }
        let entry = Entry::capture(selection, MAX_CONTEXT_BYTES - total)?;
        total += entry.content.len();
        entries.push(entry);
    }
    Ok(entries)
}

/// Present the exact target, prompt and entries to the user locally.
/// Neither this plan nor the grant or bundle is serializable or clonable.
pub struct ReviewPlan {
    target: Target,
    prompt: String,
    entries: Vec<Entry>,
    digest: ContentHash,
}

impl ReviewPlan {
    pub fn prepare(
        target: Target,
        prompt: &str,
        selections: &[Selection<'_>],
    ) -> Result<Self, ContextError> {
        if prompt.is_empty() || prompt.len() > MAX_PROMPT {
            return Err(ContextError::InvalidPrompt);
        }
        Self::prepare_entries(target, prompt, capture_entries(selections)?)
    }

    /// The trusted frontend captured entries from one stable editor snapshot.
    /// Entries have no public raw constructor and contain only selected bytes.
    pub fn prepare_entries(
        target: Target,
        prompt: &str,
        entries: Vec<Entry>,
    ) -> Result<Self, ContextError> {
        if prompt.is_empty() || prompt.len() > MAX_PROMPT {
            return Err(ContextError::InvalidPrompt);
        }
        if entries.len() > MAX_SELECTIONS {
            return Err(ContextError::Limit);
        }
        let mut total = 0;
        for (index, entry) in entries.iter().enumerate() {
            if entries[..index].iter().any(|previous| {
                previous.id == entry.id || previous.path.eq_ignore_ascii_case(&entry.path)
            }) {
                return Err(ContextError::DuplicateSelection);
            }
            if entry.content.len() > MAX_CONTEXT_BYTES - total {
                return Err(ContextError::Limit);
            }
            total += entry.content.len();
        }
        let digest = review_digest(&target, prompt, &entries);
        Ok(Self {
            target,
            prompt: prompt.into(),
            entries,
            digest,
        })
    }

    pub fn target(&self) -> &Target {
        &self.target
    }

    pub fn prompt(&self) -> &str {
        &self.prompt
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn digest(&self) -> ContentHash {
        self.digest
    }

    /// This may be called only by trusted local code after an explicit
    /// user action covering the displayed plan. The digest is a consistency
    /// check, not an authentication token or proof of a human action.
    pub fn approve(self, displayed_digest: ContentHash) -> Result<Grant, ContextError> {
        if self.digest != displayed_digest {
            return Err(ContextError::ReviewMismatch);
        }
        Ok(Grant { plan: self })
    }
}

/// An in-process, one-shot permission to release exactly the reviewed context.
/// Dropping the grant refuses/withdraws the approval. No grant can be obtained
/// from agent messages, and no filesystem or execution permissions are attached.
///
/// ```compile_fail
/// use axon_agent::context::{Grant, Target, Selection};
/// fn reconsume(grant: Grant, target: &Target, current: &[Selection<'_>]) {
///     let _ = grant.release(target, "prompt", current);
///     let _ = grant.release(target, "prompt", current);
/// }
/// ```
pub struct Grant {
    plan: ReviewPlan,
}

impl Grant {
    /// Consume approval even when validation fails. Compare all current
    /// selections atomically from the caller's stable editor snapshot;
    /// release nothing on mismatch. Diff review and transport remain separate.
    pub fn release(
        self,
        target: &Target,
        prompt: &str,
        current: &[Selection<'_>],
    ) -> Result<ContextBundle, ContextError> {
        if target != &self.plan.target || prompt != self.plan.prompt {
            return Err(ContextError::TargetChanged);
        }
        if current.len() != self.plan.entries.len() {
            return Err(ContextError::StaleSelection);
        }
        for (now, entry) in current.iter().zip(&self.plan.entries) {
            if now.document.id() != entry.id
                || now.document.revision() != entry.revision
                || now.logical_path != entry.path
                || now.range != entry.range
            {
                return Err(ContextError::StaleSelection);
            }
            let slice = now
                .document
                .buffer()
                .slice(&now.range)
                .map_err(|_| ContextError::StaleSelection)?;
            let text = slice.to_string();
            if ContentHash::compute(text.as_bytes()) != entry.hash || text != entry.content {
                return Err(ContextError::StaleSelection);
            }
        }
        Ok(ContextBundle {
            target: self.plan.target,
            prompt: self.plan.prompt,
            entries: self.plan.entries,
            review_digest: self.plan.digest,
        })
    }

    /// Revalidate fresh captured selected-only entries at the explicit user
    /// action. The frontend must freeze edits until dispatch acknowledges.
    pub fn release_entries(
        self,
        target: &Target,
        prompt: &str,
        current: &[Entry],
    ) -> Result<ContextBundle, ContextError> {
        if target != &self.plan.target || prompt != self.plan.prompt {
            return Err(ContextError::TargetChanged);
        }
        if current != self.plan.entries {
            return Err(ContextError::StaleSelection);
        }
        Ok(ContextBundle {
            target: self.plan.target,
            prompt: self.plan.prompt,
            entries: self.plan.entries,
            review_digest: self.plan.digest,
        })
    }
}

/// Released in local memory only, for a future authorized adapter. This
/// does not send, attach or encode anything into an ACP prompt.
pub struct ContextBundle {
    target: Target,
    prompt: String,
    entries: Vec<Entry>,
    review_digest: ContentHash,
}

impl ContextBundle {
    /// Identity of the complete ordered reviewed context manifest. This is
    /// consistency metadata, not proof of authorization or a replay token.
    pub fn review_digest(&self) -> ContentHash {
        self.review_digest
    }

    pub fn target(&self) -> &Target {
        &self.target
    }

    pub fn prompt(&self) -> &str {
        &self.prompt
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }
}

fn display_control(ch: char) -> bool {
    ch.is_control()
        || matches!(
            ch,
            '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
        )
}

fn valid_path(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= MAX_PATH_BYTES
        && !path.chars().any(|ch| {
            display_control(ch) || matches!(ch, '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
        })
        && path.split('/').all(|part| {
            if part.is_empty() || part == "." || part == ".." || part.ends_with(['.', ' ']) {
                return false;
            }
            // Conservative cross-platform display policy. This is not
            // symlink/case-folding/Unicode-normalization containment.
            let stem = part.split('.').next().unwrap_or("").to_ascii_uppercase();
            !matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
                && !(stem.len() == 4
                    && (stem.starts_with("COM") || stem.starts_with("LPT"))
                    && matches!(stem.as_bytes()[3], b'1'..=b'9'))
        })
}

fn field(bytes: &mut Vec<u8>, value: &[u8]) {
    bytes.extend_from_slice(&(value.len() as u64).to_le_bytes());
    bytes.extend_from_slice(value);
}

fn number(bytes: &mut Vec<u8>, value: u64) {
    bytes.extend_from_slice(&value.to_le_bytes());
}

fn review_digest(target: &Target, prompt: &str, entries: &[Entry]) -> ContentHash {
    // Domain-separated, length-prefixed deterministic encoding. Order matters
    // because the user reviews a specific ordered list of snippets.
    let mut bytes = b"axon-context-review-v1\0".to_vec();
    field(&mut bytes, target.profile.as_bytes());
    number(&mut bytes, target.profile_generation);
    number(&mut bytes, target.workspace_generation);
    field(&mut bytes, target.session.as_bytes());
    number(&mut bytes, target.turn);
    field(&mut bytes, prompt.as_bytes());
    number(&mut bytes, entries.len() as u64);
    for entry in entries {
        number(&mut bytes, entry.id.0);
        number(&mut bytes, entry.revision.get());
        field(&mut bytes, entry.path.as_bytes());
        number(&mut bytes, entry.range.start as u64);
        number(&mut bytes, entry.range.end as u64);
        field(&mut bytes, entry.hash.as_bytes());
    }
    ContentHash::compute(&bytes)
}
