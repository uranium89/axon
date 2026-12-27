//! Bounded ACP v1 newline framing over caller-owned byte streams.
//! This transport runs on a blocking I/O worker, not the UI thread. It
//! neither spawns agents nor enforces wall-clock/process deadlines.
use crate::{Client, Fault, Receive, State, MAX_FRAME};
use std::io::{self, BufRead, BufReader, Read, Write};

const READ_CHUNK: usize = 8 << 10;
/// Connection lifetime budget in each direction, including callbacks and LF.
pub const MAX_WIRE_FRAMES: usize = 8192;
pub const MAX_WIRE_BYTES: usize = 16 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameError {
    Closed,
    TooLarge,
    Empty,
    Truncated,
    InvalidUtf8,
    EmbeddedNewline,
    Allocation,
    Io,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReaderState {
    Open,
    Eof,
    Failed,
}

fn validate_payload(frame: &[u8]) -> Result<(), FrameError> {
    if frame.is_empty() {
        return Err(FrameError::Empty);
    }
    if frame.len() > MAX_FRAME {
        return Err(FrameError::TooLarge);
    }
    if frame.contains(&b'\n') {
        return Err(FrameError::EmbeddedNewline);
    }
    std::str::from_utf8(frame).map_err(|_| FrameError::InvalidUtf8)?;
    Ok(())
}

/// Read exactly one complete UTF-8 line without an unbounded line buffer.
/// The delimiter LF is excluded; a preceding CR is ordinary JSON whitespace
/// and counts toward the frame bound. An invalid line poisons this reader.
pub struct LineReader<R: Read> {
    input: BufReader<R>,
    state: ReaderState,
}

impl<R: Read> LineReader<R> {
    pub fn new(input: R) -> Self {
        Self {
            input: BufReader::with_capacity(READ_CHUNK, input),
            state: ReaderState::Open,
        }
    }

    pub fn read_frame(&mut self) -> Result<Option<Vec<u8>>, FrameError> {
        self.read_limited(MAX_FRAME)
    }

    fn read_limited(&mut self, limit: usize) -> Result<Option<Vec<u8>>, FrameError> {
        match self.state {
            ReaderState::Eof => return Ok(None),
            ReaderState::Failed => return Err(FrameError::Closed),
            ReaderState::Open => (),
        }
        let result = self.read_inner(limit);
        match &result {
            Ok(None) => self.state = ReaderState::Eof,
            Err(_) => self.state = ReaderState::Failed,
            Ok(Some(_)) => (),
        }
        result
    }

    fn read_inner(&mut self, limit: usize) -> Result<Option<Vec<u8>>, FrameError> {
        let mut payload = Vec::new();
        loop {
            let chunk = match self.input.fill_buf() {
                Ok(chunk) => chunk,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => return Err(FrameError::Io),
            };
            if chunk.is_empty() {
                return if payload.is_empty() {
                    Ok(None)
                } else {
                    Err(FrameError::Truncated)
                };
            }
            let newline = chunk.iter().position(|&byte| byte == b'\n');
            let take = newline.unwrap_or(chunk.len());
            // The fixed 8 KiB prefetch is the only input beyond the
            // requested payload cap; fail before growing the payload.
            if take > limit - payload.len() {
                return Err(FrameError::TooLarge);
            }
            let required = payload.len() + take;
            if required > payload.capacity() {
                // Amortized growth without requesting beyond the effective cap.
                let capacity = required
                    .max(payload.capacity().saturating_mul(2))
                    .min(limit);
                payload
                    .try_reserve_exact(capacity - payload.len())
                    .map_err(|_| FrameError::Allocation)?;
            }
            payload.extend_from_slice(&chunk[..take]);
            self.input.consume(take + usize::from(newline.is_some()));
            if newline.is_some() {
                validate_payload(&payload)?;
                return Ok(Some(payload));
            }
        }
    }
}

/// One LF-delimited message per write, flushed immediately. No frame retry:
/// an I/O/flush failure may already have sent an arbitrary prefix.
pub struct LineWriter<W: Write> {
    output: W,
    failed: bool,
}

impl<W: Write> LineWriter<W> {
    pub fn new(output: W) -> Self {
        Self {
            output,
            failed: false,
        }
    }

    pub fn write_frame(&mut self, payload: &[u8]) -> Result<(), FrameError> {
        if self.failed {
            return Err(FrameError::Closed);
        }
        let result = validate_payload(payload).and_then(|()| {
            self.output
                .write_all(payload)
                .and_then(|()| self.output.write_all(b"\n"))
                .and_then(|()| self.output.flush())
                .map_err(|_| FrameError::Io)
        });
        if result.is_err() {
            self.failed = true;
        }
        result
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransportError {
    Closed,
    Frame(FrameError),
    TrafficLimit,
    Protocol(Fault),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    Updated,
    Ignored,
    CallbackDenied,
    Disconnected,
}

struct Budget {
    frames: usize,
    bytes: usize,
}

impl Budget {
    fn new() -> Self {
        Self {
            frames: MAX_WIRE_FRAMES,
            bytes: MAX_WIRE_BYTES,
        }
    }

    fn payload_limit(&self) -> Option<usize> {
        // A nonempty frame and its LF must fit.
        (self.frames > 0 && self.bytes >= 2).then(|| MAX_FRAME.min(self.bytes - 1))
    }

    fn charge(&mut self, payload: usize) -> Result<(), TransportError> {
        if self.payload_limit().is_none_or(|limit| payload > limit) {
            return Err(TransportError::TrafficLimit);
        }
        self.frames -= 1;
        self.bytes -= payload + 1;
        Ok(())
    }
}

/// Single connection, one state machine and no message queue. Owned endpoints
/// are dropped on close, failure or correlated timeout; nothing is replayed.
/// The host must supervise the actual worker and child process independently:
/// a blocking Read/Write cannot be preempted by borrowing this object.
pub struct StdioClient<R: Read, W: Write> {
    client: Client,
    input: Option<LineReader<R>>,
    output: Option<LineWriter<W>>,
    inbound: Budget,
    outbound: Budget,
}

impl<R: Read, W: Write> StdioClient<R, W> {
    pub fn new(input: R, output: W) -> Self {
        Self {
            client: Client::new(),
            input: Some(LineReader::new(input)),
            output: Some(LineWriter::new(output)),
            inbound: Budget::new(),
            outbound: Budget::new(),
        }
    }

    pub fn client(&self) -> &Client {
        &self.client
    }

    pub fn is_closed(&self) -> bool {
        self.input.is_none()
    }

    fn ensure_open(&self) -> Result<(), TransportError> {
        if self.is_closed() {
            Err(TransportError::Closed)
        } else {
            Ok(())
        }
    }

    fn seal(&mut self) {
        self.input = None;
        self.output = None;
    }

    pub fn close(&mut self) {
        if !self.is_closed() {
            self.client.disconnect();
            self.seal();
        }
    }

    fn fail(&mut self, error: TransportError) -> TransportError {
        // Preserve a specific terminal protocol error already recorded by
        // Client; transport failures otherwise invalidate the session.
        if self.client.state() != State::Failed {
            self.client.disconnect();
        }
        self.seal();
        error
    }

    fn send(&mut self, payload: &[u8]) -> Result<(), TransportError> {
        self.ensure_open()?;
        if let Err(error) = self.outbound.charge(payload.len()) {
            return Err(self.fail(error));
        }
        let result = self
            .output
            .as_mut()
            .ok_or(TransportError::Closed)?
            .write_frame(payload);
        result.map_err(|error| self.fail(TransportError::Frame(error)))
    }

    fn request(
        &mut self,
        generate: impl FnOnce(&mut Client) -> Result<Vec<u8>, Fault>,
    ) -> Result<(), TransportError> {
        self.ensure_open()?;
        // Invalid local input/state has not written anything; preserve the
        // usable connection. Once generation succeeds, a send failure seals it.
        let payload = generate(&mut self.client).map_err(TransportError::Protocol)?;
        self.send(&payload)
    }

    pub fn initialize(&mut self) -> Result<(), TransportError> {
        self.request(Client::initialize)
    }

    pub fn new_session(&mut self, virtual_cwd: &str) -> Result<(), TransportError> {
        self.request(|client| client.new_session(virtual_cwd))
    }

    pub fn authenticate(&mut self, method: &str) -> Result<(), TransportError> {
        self.request(|client| client.authenticate(method))
    }

    pub fn prompt(&mut self, text: &str) -> Result<(), TransportError> {
        self.request(|client| client.prompt(text))
    }

    pub fn cancel(&mut self) -> Result<(), TransportError> {
        self.request(Client::cancel)
    }

    /// Call after an independently enforced deadline. Stale timers are inert.
    /// This drops owned endpoints but cannot prove that a child exited.
    pub fn timeout(&mut self, request_id: u32) -> Result<(), TransportError> {
        self.ensure_open()?;
        self.client
            .timeout(request_id)
            .map_err(TransportError::Protocol)?;
        self.seal();
        Ok(())
    }

    /// Read one message, run the strict protocol client and immediately send
    /// its fixed callback denial. No external capability is activated here.
    pub fn receive_one(&mut self) -> Result<Event, TransportError> {
        self.ensure_open()?;
        let Some(limit) = self.inbound.payload_limit() else {
            return Err(self.fail(TransportError::TrafficLimit));
        };
        let frame = self
            .input
            .as_mut()
            .ok_or(TransportError::Closed)?
            .read_limited(limit);
        let payload = match frame {
            Ok(Some(payload)) => payload,
            Ok(None) => {
                self.close();
                return Ok(Event::Disconnected);
            }
            Err(FrameError::TooLarge) if limit < MAX_FRAME => {
                return Err(self.fail(TransportError::TrafficLimit));
            }
            Err(error) => return Err(self.fail(TransportError::Frame(error))),
        };
        if let Err(error) = self.inbound.charge(payload.len()) {
            return Err(self.fail(error));
        }
        match self.client.receive(&payload) {
            Ok(Receive::Updated) => {
                if self.client.state() == State::Failed {
                    self.seal();
                }
                Ok(Event::Updated)
            }
            Ok(Receive::Ignored) | Err(Fault::Uncorrelated | Fault::UnknownSession) => {
                Ok(Event::Ignored)
            }
            Ok(Receive::Respond(bytes)) => {
                self.send(&bytes)?;
                Ok(Event::CallbackDenied)
            }
            Err(fault) => Err(self.fail(TransportError::Protocol(fault))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn inbound_byte_and_frame_budget_are_enforced_before_next_payload() {
        let mut transport = StdioClient::new(Cursor::new(b"{}\n"), Vec::new());
        transport.initialize().unwrap();
        transport.inbound.bytes = 2;
        assert_eq!(transport.receive_one(), Err(TransportError::TrafficLimit));
        assert!(transport.is_closed());
        assert_eq!(transport.client.state(), State::Failed);

        let line = b"{\"jsonrpc\":\"2.0\",\"method\":\"unknown\",\"params\":{}}\n";
        let mut transport = StdioClient::new(Cursor::new(line.repeat(2)), Vec::new());
        transport.initialize().unwrap();
        transport.inbound.frames = 1;
        assert_eq!(transport.receive_one(), Ok(Event::Ignored));
        assert_eq!(transport.receive_one(), Err(TransportError::TrafficLimit));
        assert!(transport.is_closed());
    }

    #[test]
    fn outbound_limit_never_writes_or_retries_after_generation() {
        let mut transport = StdioClient::new(Cursor::new([]), Vec::new());
        transport.outbound.frames = 0;
        assert_eq!(transport.initialize(), Err(TransportError::TrafficLimit));
        assert_eq!(transport.initialize(), Err(TransportError::Closed));
        assert!(transport.client.pending_request_id().is_none());
    }
}
