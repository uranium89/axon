use crate::wire;
use serde_json::Value;
use std::{
    io::{self, BufReader, Write},
    process::Child,
    sync::mpsc::{self, Receiver, SyncSender, TrySendError},
    thread,
    time::{Duration, Instant},
};

pub(crate) const CAPACITY: usize = 8;

pub(crate) struct Transport {
    pub tx: SyncSender<Vec<u8>>,
    pub rx: Receiver<io::Result<Value>>,
    pub child: Option<Child>,
}

impl Transport {
    pub fn attach(child: Child) -> io::Result<Self> {
        let (tx, outbound) = mpsc::sync_channel::<Vec<u8>>(CAPACITY);
        let (inbound, rx) = mpsc::sync_channel(CAPACITY);
        let mut transport = Self {
            tx,
            rx,
            child: Some(child),
        };
        let child = transport.child.as_mut().ok_or_else(wire::invalid)?;
        let mut output = child.stdin.take().ok_or_else(wire::invalid)?;
        let mut input = BufReader::new(child.stdout.take().ok_or_else(wire::invalid)?);
        thread::Builder::new().spawn(move || {
            for bytes in outbound {
                if output
                    .write_all(&bytes)
                    .and_then(|_| output.flush())
                    .is_err()
                {
                    break;
                }
            }
        })?;
        thread::Builder::new().spawn(move || loop {
            let result = wire::read(&mut input);
            let failed = result.is_err();
            if inbound.send(result).is_err() || failed {
                break;
            }
        })?;
        Ok(transport)
    }

    pub fn send(&self, message: Value) -> io::Result<()> {
        self.tx
            .try_send(wire::encode(&message)?)
            .map_err(|error| match error {
                TrySendError::Full(_) => io::ErrorKind::WouldBlock.into(),
                TrySendError::Disconnected(_) => io::ErrorKind::BrokenPipe.into(),
            })
    }

    pub fn wait(&mut self, timeout: Duration) -> io::Result<()> {
        let start = Instant::now();
        if let Some(child) = self.child.as_mut() {
            loop {
                if let Some(status) = child.try_wait()? {
                    return if status.success() {
                        Ok(())
                    } else {
                        Err(io::ErrorKind::BrokenPipe.into())
                    };
                }
                if start.elapsed() >= timeout {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                thread::sleep(Duration::from_millis(5));
            }
        }
        Ok(())
    }
}
impl Drop for Transport {
    fn drop(&mut self) {
        if let Some(child) = self.child.as_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}
