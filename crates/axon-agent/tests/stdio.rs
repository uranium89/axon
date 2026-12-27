use axon_agent::stdio::{Event, FrameError, LineReader, LineWriter, StdioClient, TransportError};
use axon_agent::{End, Fault, State, Stop, MAX_FRAME};
use std::cell::{Cell, RefCell};
use std::io::{self, Cursor, Read, Write};
use std::rc::Rc;

struct Fragmented {
    data: Cursor<Vec<u8>>,
    interrupt: bool,
}

impl Read for Fragmented {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.interrupt {
            self.interrupt = false;
            return Err(io::ErrorKind::Interrupted.into());
        }
        self.interrupt = true;
        let limit = out.len().min(1);
        self.data.read(&mut out[..limit])
    }
}

#[test]
fn fragmented_utf8_crlf_multiple_frames_and_clean_eof() {
    let original = "{\"text\":\"Chào 🦀\"}\r\n{}\n";
    let mut reader = LineReader::new(Fragmented {
        data: Cursor::new(original.as_bytes().to_vec()),
        interrupt: true,
    });
    assert_eq!(
        reader.read_frame().unwrap().unwrap(),
        "{\"text\":\"Chào 🦀\"}\r".as_bytes()
    );
    assert_eq!(reader.read_frame().unwrap().unwrap(), b"{}");
    assert_eq!(reader.read_frame(), Ok(None));
    assert_eq!(reader.read_frame(), Ok(None));
}

#[test]
fn bad_lines_poison_and_never_resynchronize() {
    for (data, error) in [
        (b"\n{}\n".as_slice(), FrameError::Empty),
        (b"{\xff}\n{}\n".as_slice(), FrameError::InvalidUtf8),
        (b"{}".as_slice(), FrameError::Truncated),
    ] {
        let mut reader = LineReader::new(Cursor::new(data));
        assert_eq!(reader.read_frame(), Err(error));
        assert_eq!(reader.read_frame(), Err(FrameError::Closed));
    }
}

#[test]
fn frame_limit_exact_and_oversized_stream_never_read_unbounded() {
    let mut exact = vec![b'x'; MAX_FRAME];
    exact.push(b'\n');
    let mut reader = LineReader::new(Cursor::new(exact));
    assert_eq!(reader.read_frame().unwrap().unwrap().len(), MAX_FRAME);
    assert_eq!(reader.read_frame(), Ok(None));

    struct Endless(Rc<Cell<usize>>);
    impl Read for Endless {
        fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
            output.fill(b'x');
            self.0.set(self.0.get() + output.len());
            Ok(output.len())
        }
    }
    let count = Rc::new(Cell::new(0));
    let mut reader = LineReader::new(Endless(count.clone()));
    assert_eq!(reader.read_frame(), Err(FrameError::TooLarge));
    assert!(count.get() > MAX_FRAME && count.get() <= MAX_FRAME + (8 << 10));
    let bytes = count.get();
    assert_eq!(reader.read_frame(), Err(FrameError::Closed));
    assert_eq!(count.get(), bytes);
}

#[derive(Default)]
struct Recording {
    data: RefCell<Vec<u8>>,
    flushes: Cell<usize>,
}

struct ShortWriter {
    record: Rc<Recording>,
    fail_at: Option<usize>,
    fail_flush: bool,
    zero: bool,
}

impl Write for ShortWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.zero {
            return Ok(0);
        }
        let mut data = self.record.data.borrow_mut();
        let budget = self
            .fail_at
            .map_or(usize::MAX, |limit| limit.saturating_sub(data.len()));
        if budget == 0 {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        let take = bytes.len().min(2).min(budget);
        data.extend_from_slice(&bytes[..take]);
        Ok(take)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.record.flushes.set(self.record.flushes.get() + 1);
        if self.fail_flush {
            Err(io::ErrorKind::BrokenPipe.into())
        } else {
            Ok(())
        }
    }
}

#[test]
fn write_all_flush_and_reject_raw_delimiter() {
    let record = Rc::new(Recording::default());
    let mut writer = LineWriter::new(ShortWriter {
        record: record.clone(),
        fail_at: None,
        fail_flush: false,
        zero: false,
    });
    writer.write_frame(b"{\"text\":\"a\\nb\"}").unwrap();
    writer.write_frame(b"{}").unwrap();
    assert_eq!(&*record.data.borrow(), b"{\"text\":\"a\\nb\"}\n{}\n");
    assert_eq!(record.flushes.get(), 2);
    assert_eq!(
        writer.write_frame(b"{}\n{}"),
        Err(FrameError::EmbeddedNewline)
    );
    assert_eq!(writer.write_frame(b"{}"), Err(FrameError::Closed));
    assert_eq!(record.flushes.get(), 2);
}

#[test]
fn partial_write_zero_and_flush_failure_are_never_retried() {
    for (fail_at, fail_flush, zero) in [
        (Some(2), false, false),
        (None, true, false),
        (None, false, true),
    ] {
        let record = Rc::new(Recording::default());
        let mut writer = LineWriter::new(ShortWriter {
            record: record.clone(),
            fail_at,
            fail_flush,
            zero,
        });
        assert_eq!(writer.write_frame(b"{\"a\":1}"), Err(FrameError::Io));
        let saved = record.data.borrow().clone();
        assert_eq!(writer.write_frame(b"{}"), Err(FrameError::Closed));
        assert_eq!(*record.data.borrow(), saved);
    }
}

#[test]
fn connection_fences_protocol_and_local_write_failures() {
    let reader = Cursor::new(b"{\"jsonrpc\":\"2.0\",\"id\":0,\"id\":0,\"result\":{}}\n");
    let mut connection = StdioClient::new(reader, Vec::new());
    assert_eq!(connection.initialize(), Ok(()));
    assert_eq!(
        connection.receive_one(),
        Err(TransportError::Protocol(Fault::Malformed))
    );
    assert!(connection.is_closed());
    assert_eq!(
        connection.client().end(),
        Some(End::Protocol(Fault::Malformed))
    );
    assert_eq!(connection.receive_one(), Err(TransportError::Closed));

    let record = Rc::new(Recording::default());
    let mut connection = StdioClient::new(
        Cursor::new([]),
        ShortWriter {
            record: record.clone(),
            fail_at: Some(3),
            fail_flush: false,
            zero: false,
        },
    );
    assert_eq!(
        connection.initialize(),
        Err(TransportError::Frame(FrameError::Io))
    );
    assert_eq!(record.data.borrow().len(), 3);
    assert_eq!(connection.initialize(), Err(TransportError::Closed));
    assert_eq!(connection.client().end(), Some(End::Disconnected));
    assert!(connection.client().pending_request_id().is_none());
}

#[test]
fn stale_deadline_inert_but_current_deadline_drops_owned_endpoints() {
    struct DropReader(Rc<Cell<bool>>);
    impl Read for DropReader {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Ok(0)
        }
    }
    impl Drop for DropReader {
        fn drop(&mut self) {
            self.0.set(true);
        }
    }
    struct DropWriter(Rc<Cell<bool>>);
    impl Write for DropWriter {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    impl Drop for DropWriter {
        fn drop(&mut self) {
            self.0.set(true);
        }
    }
    let reader = Rc::new(Cell::new(false));
    let writer = Rc::new(Cell::new(false));
    let mut connection = StdioClient::new(DropReader(reader.clone()), DropWriter(writer.clone()));
    connection.initialize().unwrap();
    let id = connection.client().pending_request_id().unwrap();
    assert_eq!(
        connection.timeout(id + 1),
        Err(TransportError::Protocol(Fault::Uncorrelated))
    );
    assert!(!reader.get() && !writer.get());
    connection.timeout(id).unwrap();
    assert!(reader.get() && writer.get());
    assert_eq!(connection.client().end(), Some(End::TimedOut));
    connection.close();
    assert_eq!(connection.client().end(), Some(End::TimedOut));
}

#[test]
fn eof_and_truncated_connection_fenced_without_replay() {
    for (input, expected) in [
        (b"".as_slice(), Ok(Event::Disconnected)),
        (
            b"{".as_slice(),
            Err(TransportError::Frame(FrameError::Truncated)),
        ),
    ] {
        let mut connection = StdioClient::new(Cursor::new(input), Vec::new());
        connection.initialize().unwrap();
        assert_eq!(connection.receive_one(), expected);
        assert_eq!(connection.client().state(), State::Failed);
        assert_eq!(connection.client().end(), Some(End::Disconnected));
        assert!(connection.client().pending_request_id().is_none());
        assert_eq!(connection.initialize(), Err(TransportError::Closed));
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn real_native_anonymous_pipes_stream_and_deny_callbacks_then_cancel() {
    use serde_json::{json, Value};
    use std::io::pipe;

    let (peer_input, client_output) = pipe().unwrap();
    let (client_input, mut peer_output) = pipe().unwrap();
    let peer = std::thread::spawn(move || {
        let mut reader = LineReader::new(peer_input);
        let mut recv =
            || -> Value { serde_json::from_slice(&reader.read_frame().unwrap().unwrap()).unwrap() };
        let mut send = |value: Value| {
            let mut line = serde_json::to_vec(&value).unwrap();
            line.push(b'\n');
            // Deliberately fragment at byte boundaries, including UTF-8 sequences.
            for chunk in line.chunks(3) {
                peer_output.write_all(chunk).unwrap();
            }
            peer_output.flush().unwrap();
        };
        let init = recv();
        assert_eq!(init["method"], "initialize");
        send(json!({"jsonrpc":"2.0","id":init["id"],"result":{
            "protocolVersion":1,"agentCapabilities":{},"authMethods":[]
        }}));
        let session = recv();
        assert_eq!(session["method"], "session/new");
        send(json!({"jsonrpc":"2.0","id":init["id"],"result":{}})); // stale
        send(json!({"jsonrpc":"2.0","id":session["id"],"result":{"sessionId":"fixture"}}));
        let prompt = recv();
        assert_eq!(prompt["method"], "session/prompt");
        send(json!({"jsonrpc":"2.0","method":"session/update","params":{
            "sessionId":"foreign","update":{"sessionUpdate":"agent_message_chunk",
            "content":{"type":"text","text":"not ours"}}
        }}));
        send(json!({"jsonrpc":"2.0","method":"session/update","params":{
            "sessionId":"fixture","update":{"sessionUpdate":"agent_message_chunk",
            "content":{"type":"text","text":"Chào 🦀\r\n"}}
        }}));
        send(
            json!({"jsonrpc":"2.0","id":"permission","method":"session/request_permission",
            "params":{"sessionId":"fixture"}}),
        );
        let denial = recv();
        assert_eq!(denial["id"], "permission");
        assert_eq!(denial["result"]["outcome"]["outcome"], "cancelled");
        let cancel = recv();
        assert_eq!(cancel["method"], "session/cancel");
        send(json!({"jsonrpc":"2.0","id":prompt["id"],"result":{"stopReason":"cancelled"}}));
        assert_eq!(reader.read_frame(), Ok(None)); // actual writer closed
    });
    let mut connection = StdioClient::new(client_input, client_output);
    assert_eq!(
        connection.prompt("not ready"),
        Err(TransportError::Protocol(Fault::State))
    );
    connection.initialize().unwrap();
    assert_eq!(connection.receive_one(), Ok(Event::Updated));
    connection.new_session("/synthetic").unwrap();
    assert_eq!(connection.receive_one(), Ok(Event::Ignored));
    assert_eq!(connection.receive_one(), Ok(Event::Updated));
    connection.prompt("synthetic only").unwrap();
    assert_eq!(connection.receive_one(), Ok(Event::Ignored));
    assert_eq!(connection.receive_one(), Ok(Event::Updated));
    assert_eq!(connection.client().output(), "Chào 🦀\r\n");
    assert_eq!(connection.receive_one(), Ok(Event::CallbackDenied));
    connection.cancel().unwrap();
    assert_eq!(connection.client().state(), State::Cancelling);
    assert_eq!(connection.receive_one(), Ok(Event::Updated));
    assert_eq!(
        connection.client().end(),
        Some(End::Stopped(Stop::Cancelled))
    );
    connection.close();
    peer.join().unwrap();
}

#[test]
fn read_io_failure_after_prefix_cannot_publish_partial_line() {
    struct Broken(bool);
    impl Read for Broken {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            if self.0 {
                Err(io::ErrorKind::BrokenPipe.into())
            } else {
                self.0 = true;
                out[..2].copy_from_slice(b"{}");
                Ok(2)
            }
        }
    }
    let mut reader = LineReader::new(Broken(false));
    assert_eq!(reader.read_frame(), Err(FrameError::Io));
    assert_eq!(reader.read_frame(), Err(FrameError::Closed));
}

#[test]
fn partial_turn_output_survives_truncated_next_message_but_stays_incomplete() {
    use serde_json::json;
    let mut bytes = Vec::new();
    for value in [
        json!({"jsonrpc":"2.0","id":0,"result":{"protocolVersion":1,"agentCapabilities":{}}}),
        json!({"jsonrpc":"2.0","id":1,"result":{"sessionId":"fixture"}}),
        json!({"jsonrpc":"2.0","method":"session/update","params":{
            "sessionId":"fixture","update":{"sessionUpdate":"agent_message_chunk",
            "content":{"type":"text","text":"partial"}
        }}}),
    ] {
        bytes.extend(serde_json::to_vec(&value).unwrap());
        bytes.push(b'\n');
    }
    bytes.extend_from_slice(b"{\"jsonrpc\":\"2.0\"");
    let mut connection = StdioClient::new(Cursor::new(bytes), Vec::new());
    connection.initialize().unwrap();
    assert_eq!(connection.receive_one(), Ok(Event::Updated));
    connection.new_session("/synthetic").unwrap();
    assert_eq!(connection.receive_one(), Ok(Event::Updated));
    connection.prompt("fixture").unwrap();
    assert_eq!(connection.receive_one(), Ok(Event::Updated));
    assert_eq!(connection.client().output(), "partial");
    assert_eq!(
        connection.receive_one(),
        Err(TransportError::Frame(FrameError::Truncated))
    );
    assert!(connection.is_closed());
    assert_eq!(connection.client().state(), State::Failed);
    assert_eq!(connection.client().end(), Some(End::Disconnected));
    assert_eq!(connection.client().output(), "partial");
    assert!(connection.client().session_id().is_none());
}
