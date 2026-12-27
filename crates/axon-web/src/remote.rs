//! Small, single-threaded trusted JS/WASM bridge. No raw pointer dereference
//! in Rust, no allocation based on unchecked peer sizes, no auth in WASM.
//! JS copies input into a bounded initialized buffer and copies output
//! immediately; pointers are invalidated by the next operation or growth.
use axon_core::DocumentId;
use axon_protocol::{Binding, Replica, ReplicaState, Resolution, MAX_DOCUMENT, MAX_FRAME};
use std::cell::RefCell;

#[derive(Default)]
struct Bridge {
    replica: Option<Replica>,
    binding: Option<Binding>,
    input: Option<Vec<u8>>,
    output: Vec<u8>,
}
thread_local! { static BRIDGE: RefCell<Bridge> = RefCell::new(Bridge::default()); }

// Exports are unique to this module; the trusted JS host must never retain
// memory views over a call. All pointers refer to owned initialized Vec data.
#[no_mangle]
pub extern "C" fn axon_remote_init(session: u64, client: u64, document: u64) -> bool {
    BRIDGE.with(|cell| {
        let mut b = cell.borrow_mut();
        if b.replica.is_some() || session == 0 || client == 0 || document == 0 {
            return false;
        }
        let binding = Binding {
            session,
            client,
            document: DocumentId(document),
        };
        b.binding = Some(binding);
        b.replica = Some(Replica::new(binding));
        true
    })
}

#[no_mangle]
pub extern "C" fn axon_remote_input(len: usize) -> *mut u8 {
    BRIDGE.with(|cell| {
        let mut b = cell.borrow_mut();
        b.input = None;
        if len > MAX_FRAME {
            return std::ptr::null_mut();
        }
        let mut input = vec![0; len];
        let ptr = input.as_mut_ptr();
        b.input = Some(input);
        ptr
    })
}

#[no_mangle]
pub extern "C" fn axon_remote_output() -> *const u8 {
    BRIDGE.with(|cell| cell.borrow().output.as_ptr())
}

#[no_mangle]
pub extern "C" fn axon_remote_output_len() -> usize {
    BRIDGE.with(|cell| cell.borrow().output.len())
}

#[no_mangle]
pub extern "C" fn axon_remote_state() -> u32 {
    BRIDGE.with(
        |cell| match cell.borrow().replica.as_ref().map(Replica::state) {
            Some(ReplicaState::Negotiating) => 1,
            Some(ReplicaState::Snapshot) => 2,
            Some(ReplicaState::Ready) => 3,
            Some(ReplicaState::AwaitingEdit) => 4,
            Some(ReplicaState::RetryAvailable) => 5,
            Some(ReplicaState::Conflict(_)) => 6,
            _ => 0,
        },
    )
}

#[no_mangle]
pub extern "C" fn axon_remote_revision() -> u64 {
    BRIDGE.with(|cell| {
        cell.borrow()
            .replica
            .as_ref()
            .and_then(Replica::confirmed)
            .map_or(0, |c| c.revision())
    })
}

#[no_mangle]
pub extern "C" fn axon_remote_dirty() -> bool {
    BRIDGE.with(|cell| cell.borrow().replica.as_ref().is_some_and(Replica::dirty))
}

fn split_crlf(text: &str, at: usize) -> bool {
    at > 0 && at < text.len() && text.as_bytes()[at - 1] == b'\r' && text.as_bytes()[at] == b'\n'
}

const MAX_SELECTION_DOC: usize = 128 * 1024;

/// Convert the DOM textarea's normalized LF UTF-16 boundary back to an exact
/// raw UTF-8 byte boundary. CRLF occupies one textarea unit but two bytes;
/// lone CR also displays as LF. A surrogate interior is never an edit point.
fn textarea_offset(raw: &str, target: usize) -> Option<usize> {
    let mut units = 0usize;
    let mut chars = raw.char_indices().peekable();
    while let Some((byte, ch)) = chars.next() {
        if units == target {
            return Some(byte);
        }
        if ch == '\r' && chars.peek().is_some_and(|(_, next)| *next == '\n') {
            chars.next();
            units = units.checked_add(1)?;
        } else {
            units = units.checked_add(ch.len_utf16())?;
        }
        if units > target {
            return None;
        }
    }
    (units == target).then_some(raw.len())
}

fn textarea_range(raw: &str, start: usize, end: usize) -> Option<(usize, usize)> {
    if raw.len() > MAX_SELECTION_DOC || start > end {
        return None;
    }
    Some((textarea_offset(raw, start)?, textarea_offset(raw, end)?))
}

fn replace(replica: &mut Replica, start: usize, end: usize, input: Vec<u8>) -> Option<Vec<u8>> {
    if replica.state() != ReplicaState::Ready || replica.dirty() || start > end {
        return None;
    }
    let replacement = String::from_utf8(input).ok()?;
    let text = replica.confirmed()?.text();
    if split_crlf(text, start) || split_crlf(text, end) {
        return None;
    }
    let prefix = text.get(..start)?;
    let suffix = text.get(end..)?;
    let len = prefix
        .len()
        .checked_add(replacement.len())?
        .checked_add(suffix.len())?;
    if len > MAX_DOCUMENT {
        return None;
    }
    let mut draft = String::with_capacity(len);
    draft.push_str(prefix);
    draft.push_str(&replacement);
    draft.push_str(suffix);
    replica.set_draft(draft).ok()?;
    // If the encoded request cannot fit, the local draft remains retained
    // and dirty. Do not overwrite or invisibly send it.
    replica.edit(start..end, &replacement).ok()
}

/// Opcode contract: hello(1), receive(2), page(3), confirmed(4), draft(5),
/// replacement(6), disconnect(7), explicit retry(8), conflict resolve(9),
/// discard an explicitly retained local-only draft(10), map current confirmed
/// textarea UTF-16 range to raw byte offsets (11). No hidden replay.
/// On any failure no output frame is returned.
/// The host must stop on failure; no hidden reconnect/replay or reset.
#[no_mangle]
pub extern "C" fn axon_remote_call(op: u32, a: usize, b: usize) -> bool {
    BRIDGE.with(|cell| {
        let mut bridge = cell.borrow_mut();
        let input = bridge.input.take();
        bridge.output.clear();
        let binding = bridge.binding;
        let Some(replica) = bridge.replica.as_mut() else {
            return false;
        };
        let result = match op {
            1 => binding.and_then(|binding| replica.hello(binding, a, b).ok()),
            2 => input
                .and_then(|input| replica.receive(&input).ok())
                .map(|()| Vec::new()),
            3 => replica.next_page().ok(),
            4 => replica.confirmed().map(|c| c.text().as_bytes().to_vec()),
            5 => Some(replica.draft().as_bytes().to_vec()),
            6 => input.and_then(|input| replace(replica, a, b, input)),
            7 => {
                replica.disconnect();
                Some(Vec::new())
            }
            8 => replica.retry().ok(),
            9 => match a {
                0 => replica
                    .resolve(Resolution::KeepDraft)
                    .ok()
                    .map(|()| Vec::new()),
                1 => replica
                    .resolve(Resolution::UseConfirmed)
                    .ok()
                    .map(|()| Vec::new()),
                _ => None,
            },
            // Only Ready has neither unresolved pending edit nor conflict.
            // Explicitly preserving then discarding the local-only draft
            // must not send an edit or erase an unresolved transaction.
            10 if replica.state() == ReplicaState::Ready && replica.dirty() => {
                let confirmed = replica.confirmed().map(|c| c.text().to_owned());
                confirmed
                    .and_then(|text| replica.set_draft(text).ok())
                    .map(|()| Vec::new())
            }
            11 if replica.state() == ReplicaState::Ready && !replica.dirty() && input.is_none() => {
                replica
                    .confirmed()
                    .and_then(|c| textarea_range(c.text(), a, b))
                    .map(|(start, end)| format!("{start}:{end}").into_bytes())
            }
            _ => None,
        };
        if let Some(output) = result {
            bridge.output = output;
            true
        } else {
            false
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axon_protocol::{Authority, TrustedAdapter, MIN_FRAME};
    struct Grant(Binding);
    impl TrustedAdapter for Grant {
        fn authorized_writer(&self) -> Option<Binding> {
            Some(self.0)
        }
    }
    #[test]
    fn textarea_normalized_utf16_mapping_preserves_raw_boundaries() {
        let raw = "\u{feff}A\r\n界🦀e\u{301}\rZ";
        assert_eq!(textarea_range(raw, 0, 1), Some((0, 3)));
        assert_eq!(textarea_range(raw, 2, 3), Some((4, 6)));
        assert_eq!(textarea_range(raw, 3, 4), Some((6, 9)));
        assert_eq!(textarea_range(raw, 4, 6), Some((9, 13)));
        assert_eq!(textarea_range(raw, 8, 9), Some((16, 17)));
        assert_eq!(textarea_range(raw, 10, 10), Some((18, 18)));
        assert_eq!(textarea_range(raw, 5, 6), None);
        assert_eq!(textarea_range(raw, 6, 5), None);
        assert_eq!(textarea_range(raw, 10, 11), None);
        assert_eq!(textarea_range("", 0, 0), Some((0, 0)));
        assert_eq!(
            textarea_range(&"a".repeat(MAX_SELECTION_DOC + 1), 0, 1),
            None
        );
    }

    #[test]
    fn replace_only_valid_exact_ranges_preserve_crlf() {
        let binding = Binding {
            session: 11,
            client: 3,
            document: DocumentId(7),
        };
        let mut authority = Authority::new(binding, "A\r\n界🦀".into()).unwrap();
        let lease = authority.connect(&Grant(binding)).unwrap();
        let mut replica = Replica::new(binding);
        let hello = replica.hello(binding, MIN_FRAME, 4).unwrap();
        replica
            .receive(&authority.handle(&lease, &hello).unwrap())
            .unwrap();
        while replica.state() == ReplicaState::Snapshot {
            let page = replica.next_page().unwrap();
            replica
                .receive(&authority.handle(&lease, &page).unwrap())
                .unwrap();
        }
        assert!(replace(&mut replica, 2, 3, b"x".to_vec()).is_none());
        assert!(replace(&mut replica, 4, 6, b"x".to_vec()).is_none());
        assert!(!replica.dirty());
        let edit = replace(&mut replica, 3, 6, "中".as_bytes().to_vec()).unwrap();
        replica
            .receive(&authority.handle(&lease, &edit).unwrap())
            .unwrap();
        assert_eq!(replica.confirmed().unwrap().text(), "A\r\n中🦀");
        assert_eq!(replica.confirmed().unwrap().revision(), 1);
        let replacement = "x".repeat(MIN_FRAME * 2);
        assert!(replace(&mut replica, 3, 6, replacement.clone().into_bytes()).is_none());
        assert!(replica.dirty());
        assert_eq!(replica.draft(), format!("A\r\n{replacement}🦀"));
        replica.disconnect();
        assert!(replica.dirty());
        assert_eq!(replica.confirmed().unwrap().text(), "A\r\n中🦀");
    }
}
