//! Portable, synchronous protocol v1. See docs/remote-protocol.md.
mod replica;
mod wire;
pub use replica::*;
pub use wire::*;

use axon_core::{
    Document, DocumentId, Edit, EditError, HistoryLimits, Origin, Revision, Transaction,
    UndoGroupId,
};
use axon_platform::ContentHash;
use std::{
    collections::VecDeque,
    sync::{Arc, Weak},
};

/// Non-secret routing identity. Only the trusted adapter may supply a grant.
/// Allocate a fresh session for every authority lifetime, including restarts.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Binding {
    pub session: u64,
    pub client: u64,
    pub document: DocumentId,
}

/// Implement only after verifying the peer, origin and document write permission.
/// Never construct a grant from a wire request.
pub trait TrustedAdapter {
    fn authorized_writer(&self) -> Option<Binding>;
}

/// Local connection identity, never serialized or accepted from a peer.
pub struct Lease(Arc<()>);

#[derive(Clone, Copy)]
struct Limits {
    frame: usize,
    page: usize,
}

struct Cached {
    id: u64,
    request: Box<[u8]>,
    response: Vec<u8>,
}

/// One document, one authorized client and at most one live connection.
pub struct Authority {
    binding: Binding,
    active: Weak<()>,
    limits: Option<Limits>,
    doc: Document,
    hash: Option<String>,
    high_water: u64,
    recent: VecDeque<Cached>,
    retained: usize,
    document_limit: usize,
}

impl Authority {
    pub fn new(binding: Binding, text: String) -> Result<Self, Fault> {
        Self::with_document_limit(binding, text, MAX_DOCUMENT)
    }

    /// Host-selected tighter bound for a small private preview; never raises
    /// the global wire/document limit or accepts a client-selected bound.
    pub fn with_document_limit(
        binding: Binding,
        text: String,
        limit: usize,
    ) -> Result<Self, Fault> {
        if limit > MAX_DOCUMENT || text.len() > limit {
            return Err(Fault::DocumentLimit);
        }
        Ok(Self {
            binding,
            active: Weak::new(),
            limits: None,
            doc: Document::with_id(
                binding.document,
                text,
                HistoryLimits {
                    max_bytes: 0,
                    max_groups: 0,
                },
            ),
            hash: None,
            high_water: 0,
            recent: VecDeque::new(),
            retained: 0,
            document_limit: limit,
        })
    }

    /// Trusted host-only confirmed in-memory snapshot, independent of the
    /// peer wire API. The caller owns serialization and storage policy.
    pub fn local_snapshot(&self) -> (Revision, String) {
        (self.doc.revision(), self.doc.text())
    }

    pub fn connect(&mut self, adapter: &impl TrustedAdapter) -> Result<Lease, Fault> {
        if adapter.authorized_writer() != Some(self.binding) {
            return Err(Fault::Denied);
        }
        if self.active.upgrade().is_some() {
            return Err(Fault::Busy);
        }
        let identity = Arc::new(());
        self.active = Arc::downgrade(&identity);
        self.limits = None;
        Ok(Lease(identity))
    }

    fn check(&self, lease: &Lease) -> Result<(), Fault> {
        if self
            .active
            .upgrade()
            .is_some_and(|id| Arc::ptr_eq(&id, &lease.0))
        {
            Ok(())
        } else {
            Err(Fault::Fenced)
        }
    }

    /// Adapter calls this on loss, expiry or revocation, even after a partial send.
    pub fn disconnect(&mut self, lease: &Lease) -> Result<(), Fault> {
        self.check(lease)?;
        self.active = Weak::new();
        self.limits = None;
        Ok(())
    }

    fn rejected(&self, code: Rejection) -> Outcome {
        Outcome::Rejected {
            code,
            revision: self.doc.revision().to_string(),
        }
    }

    /// Accept a complete bounded message. A successful edit is cached before delivery.
    pub fn handle(&mut self, lease: &Lease, bytes: &[u8]) -> Result<Vec<u8>, Fault> {
        self.check(lease)?;
        let limit = self.limits.map_or(MAX_FRAME, |l| l.frame);
        let Request {
            session,
            doc,
            id,
            body,
            ..
        } = Request::decode(bytes, limit)?;
        if session != self.binding.session.to_string() || doc != self.binding.document.0.to_string()
        {
            return Err(Fault::Denied);
        }
        let reply = |body| {
            Reply {
                v: VERSION,
                session,
                doc,
                id: id.clone(),
                body,
            }
            .encode(limit)
        };
        let Some(limits) = self.limits else {
            let Command::Hello {
                features,
                max_frame,
                max_page,
            } = body
            else {
                return reply(self.rejected(Rejection::HelloRequired));
            };
            let frame = MAX_FRAME.min(max_frame as usize);
            if features & EDIT == 0 || frame < MIN_FRAME || max_page < 4 {
                return reply(self.rejected(Rejection::Incompatible));
            }
            // At most six JSON bytes per UTF-8 byte. Reserve space for bounded fields.
            let page = MAX_PAGE.min(max_page as usize).min((frame - 512) / 6);
            self.limits = Some(Limits { frame, page });
            return reply(Outcome::Welcome {
                features: EDIT,
                max_frame: frame as u32,
                max_page: page as u32,
                revision: self.doc.revision().to_string(),
                last_edit_id: self.high_water.to_string(),
            });
        };
        match body {
            Command::Hello { .. } => reply(self.rejected(Rejection::AlreadyNegotiated)),
            Command::Snapshot { base_rev, offset } => {
                let page = self.snapshot(&base_rev, offset, limits.page);
                reply(page.unwrap_or_else(|code| self.rejected(code)))
            }
            Command::Edit {
                base_rev,
                start,
                end,
                text,
            } => {
                let serial = wire::decimal(&id).ok_or(Fault::Malformed)?;
                if serial <= self.high_water {
                    return match self.recent.iter().find(|item| item.id == serial) {
                        Some(item) if item.request.as_ref() == bytes => Ok(item.response.clone()),
                        Some(_) => reply(self.rejected(Rejection::IdReused)),
                        None => reply(self.rejected(Rejection::ReplayExpired)),
                    };
                }
                let result = self.edit(serial, &base_rev, start as usize, end as usize, text);
                // ACKs and errors contain only bounded decimals and enum names, always < MIN_FRAME.
                let response = reply(result.unwrap_or_else(|code| self.rejected(code)))?;
                self.high_water = serial;
                while self.recent.len() >= REPLAY_ENTRIES
                    || self.retained + bytes.len() > REPLAY_BYTES
                {
                    if let Some(old) = self.recent.pop_front() {
                        self.retained -= old.request.len();
                    }
                }
                self.retained += bytes.len();
                self.recent.push_back(Cached {
                    id: serial,
                    request: bytes.into(),
                    response: response.clone(),
                });
                Ok(response)
            }
        }
    }

    fn base(&self, raw: &str) -> Result<Revision, Rejection> {
        let rev = Revision::new(wire::decimal(raw).ok_or(Rejection::InvalidRevision)?);
        if rev != self.doc.revision() {
            return Err(Rejection::StaleRevision);
        }
        Ok(rev)
    }

    fn snapshot(&mut self, base: &str, offset: u32, page: usize) -> Result<Outcome, Rejection> {
        let revision = self.base(base)?.to_string();
        let start = offset as usize;
        let buf = self.doc.buffer();
        let total = buf.len_bytes();
        if start > total {
            return Err(Rejection::InvalidRange);
        }
        let mut end = total.min(start + page);
        while end > start && buf.validate_range(&(end..end)).is_err() {
            end -= 1;
        }
        let text = buf
            .slice(&(start..end))
            .map_err(|_| Rejection::InvalidRange)?
            .to_string();
        let hash = self
            .hash
            .get_or_insert_with(|| ContentHash::compute(self.doc.text().as_bytes()).to_hex());
        Ok(Outcome::Page {
            revision,
            hash: hash.clone(),
            offset,
            total: total as u32,
            text,
        })
    }

    fn edit(
        &mut self,
        id: u64,
        base: &str,
        start: usize,
        end: usize,
        text: String,
    ) -> Result<Outcome, Rejection> {
        let expected_revision = self.base(base)?;
        let buf = self.doc.buffer();
        buf.validate_range(&(start..end))
            .map_err(|_| Rejection::InvalidRange)?;
        if buf.len_bytes() - (end - start) + text.len() > self.document_limit {
            return Err(Rejection::DocumentLimit);
        }
        let change = self
            .doc
            .apply(Transaction {
                document: self.binding.document,
                expected_revision,
                edits: vec![Edit::new(start..end, text)],
                origin: Origin::Remote,
                undo_group: UndoGroupId(id),
            })
            .map_err(|error| match error {
                EditError::RevisionExhausted => Rejection::RevisionExhausted,
                EditError::Stale => Rejection::StaleRevision,
                _ => Rejection::InvalidRange,
            })?;
        self.hash = None;
        Ok(Outcome::Ack {
            revision: change.after_revision.to_string(),
        })
    }
}
