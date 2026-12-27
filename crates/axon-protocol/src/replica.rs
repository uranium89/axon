//! Transport-neutral replica. A verified snapshot is the only reconnect baseline.
use crate::{
    wire::decimal, Binding, Command, Fault, Outcome, Rejection, Reply, Request, EDIT, MAX_DOCUMENT,
    MAX_FRAME, MAX_PAGE, MIN_FRAME, VERSION,
};
use axon_platform::ContentHash;
use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Conflict {
    SessionChanged,
    Diverged,
    ReplayUnavailable,
    FrameTooSmall,
    Rejected(Rejection),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplicaState {
    Disconnected,
    Negotiating,
    Snapshot,
    Ready,
    AwaitingEdit,
    RetryAvailable,
    Conflict(Conflict),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplicaError {
    State,
    InvalidWelcome,
    InvalidSnapshot,
    InvalidAck,
    UnexpectedReply,
    Uncorrelated,
    IdExhausted,
    InvalidRange,
    DocumentLimit,
    DraftMismatch,
    Wire(Fault),
    Rejected(Rejection),
}

impl From<Fault> for ReplicaError {
    fn from(value: Fault) -> Self {
        Self::Wire(value)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resolution {
    KeepDraft,
    UseConfirmed,
}

/// Read-only confirmed state, distinct from the editable draft.
pub struct Confirmed {
    session: u64,
    revision: u64,
    text: String,
}

impl Confirmed {
    pub fn session(&self) -> u64 {
        self.session
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn text(&self) -> &str {
        &self.text
    }
}

struct Pending {
    session: u64,
    id: u64,
    base: u64,
    base_hash: String,
    predicted: String,
    bytes: Vec<u8>,
}

#[derive(Default)]
struct Assembly {
    revision: u64,
    total: Option<usize>,
    hash: Option<String>,
    text: String,
}

#[derive(Clone, Copy)]
enum Awaiting {
    Hello(u64),
    Page(u64),
    Edit(u64),
}

impl Awaiting {
    fn id(self) -> u64 {
        match self {
            Self::Hello(id) | Self::Page(id) | Self::Edit(id) => id,
        }
    }
}

/// One document replica, with caller-provided verified routing identity.
/// This is not authentication. Adapters must serialize operations and fence old
/// connections, bound incoming frames before allocation, and call disconnect on loss.
pub struct Replica {
    binding: Binding,
    state: ReplicaState,
    next_id: u64,
    frame: usize,
    page: usize,
    high_water: u64,
    awaiting: Option<Awaiting>,
    assembly: Option<Assembly>,
    confirmed: Option<Confirmed>,
    draft: String,
    pending: Option<Pending>,
    forced_conflict: Option<Conflict>,
}

impl Replica {
    pub fn new(binding: Binding) -> Self {
        Self {
            binding,
            state: ReplicaState::Disconnected,
            next_id: 1,
            frame: MAX_FRAME,
            page: MAX_PAGE,
            high_water: 0,
            awaiting: None,
            assembly: None,
            confirmed: None,
            draft: String::new(),
            pending: None,
            forced_conflict: None,
        }
    }

    pub fn state(&self) -> ReplicaState {
        self.state
    }

    pub fn confirmed(&self) -> Option<&Confirmed> {
        self.confirmed.as_ref()
    }

    pub fn draft(&self) -> &str {
        &self.draft
    }

    pub fn dirty(&self) -> bool {
        self.confirmed
            .as_ref()
            .is_some_and(|c| c.text != self.draft)
            || self.pending.is_some()
    }

    /// Local typing is allowed during dispatch, reconnect and conflict review.
    /// It never changes the bytes retained for an unresolved remote edit.
    pub fn set_draft(&mut self, text: String) -> Result<(), ReplicaError> {
        if self.confirmed.is_none() {
            return Err(ReplicaError::State);
        }
        if text.len() > MAX_DOCUMENT {
            return Err(ReplicaError::DocumentLimit);
        }
        self.draft = text;
        Ok(())
    }

    pub fn disconnect(&mut self) {
        self.state = ReplicaState::Disconnected;
        self.awaiting = None;
        self.assembly = None;
    }

    fn allocate_id(&mut self, edit: bool) -> Result<u64, ReplicaError> {
        let id = if edit {
            self.next_id.max(
                self.high_water
                    .checked_add(1)
                    .ok_or(ReplicaError::IdExhausted)?,
            )
        } else {
            self.next_id
        };
        self.next_id = id.checked_add(1).ok_or(ReplicaError::IdExhausted)?;
        Ok(id)
    }

    fn encode(&self, id: u64, body: Command) -> Result<Vec<u8>, ReplicaError> {
        Ok(Request {
            v: VERSION,
            session: self.binding.session.to_string(),
            doc: self.binding.document.0.to_string(),
            id: id.to_string(),
            body,
        }
        .encode(self.frame)?)
    }

    /// The binding must come from the trusted connection, never a wire response.
    /// A replacement authority may not replay the old session's request.
    pub fn hello(
        &mut self,
        binding: Binding,
        max_frame: usize,
        max_page: usize,
    ) -> Result<Vec<u8>, ReplicaError> {
        if self.state != ReplicaState::Disconnected
            || binding.document != self.binding.document
            || binding.client != self.binding.client
        {
            return Err(ReplicaError::State);
        }
        if !(MIN_FRAME..=MAX_FRAME).contains(&max_frame) || !(4..=MAX_PAGE).contains(&max_page) {
            return Err(ReplicaError::InvalidWelcome);
        }
        if binding.session != self.binding.session {
            self.high_water = 0;
            if self.dirty() {
                self.forced_conflict = Some(Conflict::SessionChanged);
            }
        }
        self.binding = binding;
        self.frame = max_frame;
        self.page = max_page;
        let id = self.allocate_id(false)?;
        let bytes = self.encode(
            id,
            Command::Hello {
                features: EDIT,
                max_frame: max_frame as u32,
                max_page: max_page as u32,
            },
        )?;
        self.awaiting = Some(Awaiting::Hello(id));
        self.state = ReplicaState::Negotiating;
        Ok(bytes)
    }

    /// Ask for the next contiguous page. No partial snapshot is exposed.
    pub fn next_page(&mut self) -> Result<Vec<u8>, ReplicaError> {
        if self.state != ReplicaState::Snapshot || self.awaiting.is_some() {
            return Err(ReplicaError::State);
        }
        let assembly = self.assembly.as_ref().ok_or(ReplicaError::State)?;
        let revision = assembly.revision;
        let offset = assembly.text.len();
        let id = self.allocate_id(false)?;
        let bytes = self.encode(
            id,
            Command::Snapshot {
                base_rev: revision.to_string(),
                offset: offset as u32,
            },
        )?;
        self.awaiting = Some(Awaiting::Page(id));
        Ok(bytes)
    }

    /// Dispatch one replacement representing the current draft relative to
    /// the confirmed baseline. More typing can update the draft while waiting.
    pub fn edit(
        &mut self,
        range: Range<usize>,
        replacement: &str,
    ) -> Result<Vec<u8>, ReplicaError> {
        if self.state != ReplicaState::Ready || self.pending.is_some() {
            return Err(ReplicaError::State);
        }
        let confirmed = self.confirmed.as_ref().ok_or(ReplicaError::State)?;
        let text = &confirmed.text;
        if range.start > range.end
            || !valid_boundary(text, range.start)
            || !valid_boundary(text, range.end)
        {
            return Err(ReplicaError::InvalidRange);
        }
        if replacement.len() > MAX_DOCUMENT - (text.len() - (range.end - range.start)) {
            return Err(ReplicaError::DocumentLimit);
        }
        let mut predicted = text.clone();
        predicted.replace_range(range.clone(), replacement);
        if predicted != self.draft {
            return Err(ReplicaError::DraftMismatch);
        }
        let base = confirmed.revision;
        if base == u64::MAX {
            return Err(ReplicaError::IdExhausted);
        }
        let base_hash = digest(text);
        let id = self.allocate_id(true)?;
        let bytes = self.encode(
            id,
            Command::Edit {
                base_rev: base.to_string(),
                start: range.start as u32,
                end: range.end as u32,
                text: replacement.into(),
            },
        )?;
        self.pending = Some(Pending {
            session: self.binding.session,
            id,
            base,
            base_hash,
            predicted,
            bytes: bytes.clone(),
        });
        self.awaiting = Some(Awaiting::Edit(id));
        self.state = ReplicaState::AwaitingEdit;
        Ok(bytes)
    }

    /// Explicit retry only, after a complete compatible reconnect snapshot.
    /// The original serialized bytes are returned exactly, not regenerated.
    pub fn retry(&mut self) -> Result<Vec<u8>, ReplicaError> {
        if self.state != ReplicaState::RetryAvailable {
            return Err(ReplicaError::State);
        }
        let pending = self.pending.as_ref().ok_or(ReplicaError::State)?;
        self.awaiting = Some(Awaiting::Edit(pending.id));
        self.state = ReplicaState::AwaitingEdit;
        Ok(pending.bytes.clone())
    }

    /// A conflict can only be resolved after publishing a verified snapshot.
    /// Keeping the draft does not send, rebase or automatically retry anything.
    pub fn resolve(&mut self, resolution: Resolution) -> Result<(), ReplicaError> {
        if !matches!(self.state, ReplicaState::Conflict(_)) {
            return Err(ReplicaError::State);
        }
        let confirmed = self.confirmed.as_ref().ok_or(ReplicaError::State)?;
        if resolution == Resolution::UseConfirmed {
            self.draft.clone_from(&confirmed.text);
        }
        self.pending = None;
        self.forced_conflict = None;
        self.state = ReplicaState::Ready;
        Ok(())
    }

    /// Accept exactly one complete response from the current connection.
    /// Uncorrelated frames cannot change local state; a correlated protocol
    /// failure discards only transient state and requires a fresh connection.
    pub fn receive(&mut self, bytes: &[u8]) -> Result<(), ReplicaError> {
        let awaiting = self.awaiting.ok_or(ReplicaError::Uncorrelated)?;
        let reply = match Reply::decode(bytes, self.frame) {
            Ok(reply) => reply,
            Err(error) => {
                self.disconnect();
                return Err(error.into());
            }
        };
        if reply.session != self.binding.session.to_string()
            || reply.doc != self.binding.document.0.to_string()
            || decimal(&reply.id) != Some(awaiting.id())
        {
            return Err(ReplicaError::Uncorrelated);
        }
        self.awaiting = None;
        let result = self.accept(awaiting, reply.body);
        if result.is_err() {
            self.disconnect();
        }
        result
    }

    fn accept(&mut self, awaiting: Awaiting, body: Outcome) -> Result<(), ReplicaError> {
        match (awaiting, body) {
            (
                Awaiting::Hello(_),
                Outcome::Welcome {
                    features,
                    max_frame,
                    max_page,
                    revision,
                    last_edit_id,
                },
            ) => {
                let revision = decimal(&revision).ok_or(ReplicaError::InvalidWelcome)?;
                let high_water = decimal(&last_edit_id).ok_or(ReplicaError::InvalidWelcome)?;
                let frame = max_frame as usize;
                let page = max_page as usize;
                if features != EDIT
                    || !(MIN_FRAME..=self.frame).contains(&frame)
                    || !(4..=self.page.min((frame - 512) / 6)).contains(&page)
                    || high_water < self.high_water
                    || self
                        .confirmed
                        .as_ref()
                        .is_some_and(|c| c.session == self.binding.session && revision < c.revision)
                {
                    return Err(ReplicaError::InvalidWelcome);
                }
                self.high_water = high_water;
                self.frame = frame;
                self.page = page;
                self.assembly = Some(Assembly {
                    revision,
                    ..Assembly::default()
                });
                self.state = ReplicaState::Snapshot;
                Ok(())
            }
            (
                Awaiting::Page(_),
                Outcome::Page {
                    revision,
                    hash,
                    offset,
                    total,
                    text,
                },
            ) => self.accept_page(&revision, hash, offset as usize, total as usize, &text),
            (Awaiting::Edit(id), Outcome::Ack { revision }) => self.ack(id, &revision),
            (_, Outcome::Rejected { code, revision }) => {
                if decimal(&revision).is_none() {
                    return Err(ReplicaError::UnexpectedReply);
                }
                if let Awaiting::Edit(id) = awaiting {
                    // Handshake-level errors need reconnect but do not consume
                    // an edit ID at the authority. Semantic outcomes do.
                    if !matches!(
                        code,
                        Rejection::HelloRequired
                            | Rejection::AlreadyNegotiated
                            | Rejection::Incompatible
                    ) {
                        self.high_water = self.high_water.max(id);
                        self.forced_conflict = Some(Conflict::Rejected(code));
                    }
                }
                Err(ReplicaError::Rejected(code))
            }
            _ => Err(ReplicaError::UnexpectedReply),
        }
    }

    fn accept_page(
        &mut self,
        revision: &str,
        hash: String,
        offset: usize,
        total: usize,
        text: &str,
    ) -> Result<(), ReplicaError> {
        let assembly = self.assembly.as_mut().ok_or(ReplicaError::State)?;
        if decimal(revision) != Some(assembly.revision)
            || !valid_hash(&hash)
            || offset != assembly.text.len()
            || total > MAX_DOCUMENT
            || offset > total
            || text.len() > self.page.min(total - offset)
            || (text.is_empty() && offset != total)
            || assembly.total.is_some_and(|old| old != total)
            || assembly.hash.as_ref().is_some_and(|old| old != &hash)
            || (assembly.text.ends_with('\r') && text.starts_with('\n'))
        {
            return Err(ReplicaError::InvalidSnapshot);
        }
        assembly.total = Some(total);
        assembly.hash = Some(hash);
        assembly.text.push_str(text);
        if assembly.text.len() == total {
            let complete = self.assembly.take().ok_or(ReplicaError::State)?;
            if complete.hash.as_ref() != Some(&digest(&complete.text)) {
                return Err(ReplicaError::InvalidSnapshot);
            }
            self.publish(complete.revision, complete.text)?;
        }
        Ok(())
    }

    fn publish(&mut self, revision: u64, text: String) -> Result<(), ReplicaError> {
        let dirty = self.dirty();
        let previous = self.confirmed.as_ref();
        if previous.is_some_and(|c| {
            c.session == self.binding.session && revision == c.revision && text != c.text
        }) {
            return Err(ReplicaError::InvalidSnapshot);
        }
        let changed = previous.is_some_and(|c| {
            c.session != self.binding.session || revision != c.revision || text != c.text
        });
        let state = if let Some(conflict) = self.forced_conflict {
            ReplicaState::Conflict(conflict)
        } else if let Some(pending) = &self.pending {
            if pending.session != self.binding.session {
                ReplicaState::Conflict(Conflict::SessionChanged)
            } else if pending.bytes.len() > self.frame {
                ReplicaState::Conflict(Conflict::FrameTooSmall)
            } else if self.high_water > pending.id {
                ReplicaState::Conflict(Conflict::ReplayUnavailable)
            } else if (revision == pending.base && digest(&text) == pending.base_hash)
                || (self.high_water == pending.id
                    && pending.base.checked_add(1) == Some(revision)
                    && text == pending.predicted)
            {
                ReplicaState::RetryAvailable
            } else {
                ReplicaState::Conflict(Conflict::Diverged)
            }
        } else if changed && dirty {
            ReplicaState::Conflict(Conflict::Diverged)
        } else {
            ReplicaState::Ready
        };
        if !dirty {
            self.draft.clone_from(&text);
        }
        self.confirmed = Some(Confirmed {
            session: self.binding.session,
            revision,
            text,
        });
        self.state = state;
        if let ReplicaState::Conflict(reason) = state {
            self.forced_conflict = Some(reason);
        }
        Ok(())
    }

    fn ack(&mut self, id: u64, raw: &str) -> Result<(), ReplicaError> {
        let pending = self.pending.as_ref().ok_or(ReplicaError::InvalidAck)?;
        let current = self.confirmed.as_ref().ok_or(ReplicaError::InvalidAck)?;
        let revision = decimal(raw).ok_or(ReplicaError::InvalidAck)?;
        if pending.id != id
            || pending.session != current.session
            || pending.session != self.binding.session
            || pending.base.checked_add(1) != Some(revision)
            || !((current.revision == pending.base && digest(&current.text) == pending.base_hash)
                || (current.revision == revision && current.text == pending.predicted))
        {
            return Err(ReplicaError::InvalidAck);
        }
        let pending = self.pending.take().ok_or(ReplicaError::InvalidAck)?;
        self.confirmed = Some(Confirmed {
            session: self.binding.session,
            revision,
            text: pending.predicted,
        });
        self.high_water = self.high_water.max(id);
        self.state = ReplicaState::Ready;
        Ok(())
    }
}

fn digest(text: &str) -> String {
    ContentHash::compute(text.as_bytes()).to_hex()
}

fn valid_hash(hash: &str) -> bool {
    hash.len() == 64
        && hash
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn valid_boundary(text: &str, offset: usize) -> bool {
    text.is_char_boundary(offset)
        && !(offset > 0
            && offset < text.len()
            && text.as_bytes()[offset - 1] == b'\r'
            && text.as_bytes()[offset] == b'\n')
}
