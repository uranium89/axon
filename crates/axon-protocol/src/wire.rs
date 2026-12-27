use serde::{Deserialize, Serialize};
use std::io::{self, Write};

pub const VERSION: u16 = 1;
pub const MAX_FRAME: usize = 1 << 20;
pub const MIN_FRAME: usize = 1024;
pub const MAX_PAGE: usize = 64 << 10;
pub const MAX_DOCUMENT: usize = 20 << 20;
pub const REPLAY_ENTRIES: usize = 32;
pub const REPLAY_BYTES: usize = 2 << 20;
pub const EDIT: u32 = 1;

/// Out-of-band failure. Never reflect untrusted content or parser diagnostics.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    Denied,
    Busy,
    Fenced,
    FrameLimit,
    DocumentLimit,
    Malformed,
    UnsupportedVersion,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Frame<T> {
    pub v: u16,
    pub session: String,
    pub doc: String,
    pub id: String,
    pub body: T,
}

pub type Request = Frame<Command>;
pub type Reply = Frame<Outcome>;

#[derive(Serialize, Deserialize)]
#[serde(
    deny_unknown_fields,
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Command {
    Hello {
        features: u32,
        max_frame: u32,
        max_page: u32,
    },
    Snapshot {
        base_rev: String,
        offset: u32,
    },
    Edit {
        base_rev: String,
        start: u32,
        end: u32,
        text: String,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(
    deny_unknown_fields,
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Outcome {
    Welcome {
        features: u32,
        max_frame: u32,
        max_page: u32,
        revision: String,
        last_edit_id: String,
    },
    Page {
        revision: String,
        hash: String,
        offset: u32,
        total: u32,
        text: String,
    },
    Ack {
        revision: String,
    },
    Rejected {
        code: Rejection,
        revision: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Rejection {
    HelloRequired,
    AlreadyNegotiated,
    Incompatible,
    StaleRevision,
    InvalidRevision,
    InvalidRange,
    DocumentLimit,
    RevisionExhausted,
    IdReused,
    ReplayExpired,
}

pub(crate) fn decimal(s: &str) -> Option<u64> {
    let value = s.parse::<u64>().ok()?;
    (s == value.to_string()).then_some(value)
}

impl<T> Frame<T> {
    fn validate(&self) -> Result<(), Fault> {
        if self.v != VERSION {
            return Err(Fault::UnsupportedVersion);
        }
        if decimal(&self.session).is_none()
            || decimal(&self.doc).is_none()
            || decimal(&self.id).is_none_or(|id| id == 0)
        {
            return Err(Fault::Malformed);
        }
        Ok(())
    }
}

impl<T: serde::de::DeserializeOwned> Frame<T> {
    /// Exactly one complete JSON message. Adapters must cap input before buffering.
    pub fn decode(bytes: &[u8], limit: usize) -> Result<Self, Fault> {
        if bytes.len() > limit.min(MAX_FRAME) {
            return Err(Fault::FrameLimit);
        }
        // Serde also accepts positional arrays for structs. V1 only allows
        // named fields. Leave all JSON validation to the typed decoder.
        let (mut quoted, mut escaped) = (false, false);
        for &byte in bytes {
            match byte {
                _ if escaped => escaped = false,
                b'\\' if quoted => escaped = true,
                b'"' => quoted = !quoted,
                b'[' if !quoted => return Err(Fault::Malformed),
                _ => {}
            }
        }
        let frame: Self = serde_json::from_slice(bytes).map_err(|_| Fault::Malformed)?;
        frame.validate()?;
        Ok(frame)
    }
}

struct Limited {
    bytes: Vec<u8>,
    limit: usize,
}

impl Write for Limited {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.len() > self.limit - self.bytes.len() {
            return Err(io::ErrorKind::WriteZero.into());
        }
        self.bytes.extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<T: Serialize> Frame<T> {
    pub fn encode(&self, limit: usize) -> Result<Vec<u8>, Fault> {
        self.validate()?;
        let mut writer = Limited {
            bytes: vec![],
            limit: limit.min(MAX_FRAME),
        };
        serde_json::to_writer(&mut writer, self).map_err(|_| Fault::FrameLimit)?;
        Ok(writer.bytes)
    }
}
