use crate::guest_pass::{Passes, RESULT_LIMIT, validate_options};
use crate::reviewer::{Failure, interrupted};
use crate::{commit::Repository, review, reviewer};
use serde::Serialize;
use serde_json::Value;
use std::cell::Cell;
use std::io::{self, BufRead, Read, Write};
use std::path::Path;
use std::sync::atomic::AtomicUsize;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::time::Duration;

const TERMINAL_LIMIT: usize = 8 * 1024 * 1024;
const SIGNAL_CHECK: Duration = Duration::from_millis(50);

fn read_reply(input: &mut impl BufRead) -> Result<Vec<u8>, Failure> {
    let mut bytes = Vec::new();
    let size = input
        .take(RESULT_LIMIT + 1)
        .read_until(b'\n', &mut bytes)
        .map_err(|_| Failure::new("guest_disconnected"))?;
    if size == 0 {
        return Err(Failure::new("guest_disconnected"));
    }
    if bytes.pop() != Some(b'\n') || bytes.contains(&b'\r') {
        return Err(Failure::new("invalid_report"));
    }
    Ok(bytes)
}

pub struct Stream<'a> {
    passes: Passes,
    output: &'a Output,
    request_read: SyncSender<()>,
    replies: Receiver<Result<Vec<u8>, Failure>>,
}

impl<'a> Stream<'a> {
    pub fn new(passes: Passes, output: &'a Output) -> io::Result<Self> {
        let (request_read, requested) = mpsc::sync_channel(1);
        let (send, replies) = mpsc::sync_channel(1);
        // The host may hold stdin open on revoke. Keep the process's signal
        // handler effective while a platform pipe read waits for another byte.
        std::thread::Builder::new().spawn(move || {
            let mut input = io::stdin().lock();
            while requested.recv().is_ok() {
                if send.send(read_reply(&mut input)).is_err() {
                    break;
                }
            }
        })?;
        Ok(Self {
            passes,
            output,
            request_read,
            replies,
        })
    }

    pub fn run(
        &mut self,
        prompt: &str,
        signal: &AtomicUsize,
        models: &mut Vec<String>,
    ) -> Result<Vec<u8>, Failure> {
        interrupted(signal)?;
        let (encoded, digest) = self.passes.next(prompt)?;
        interrupted(signal)?;
        self.output.write(encoded, signal)?;
        self.request_read
            .send(())
            .map_err(|_| Failure::new("guest_disconnected"))?;
        loop {
            interrupted(signal)?;
            match self.replies.recv_timeout(SIGNAL_CHECK) {
                Ok(raw) => return self.passes.complete(&raw?, &digest, models, true),
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(Failure::new("guest_disconnected"));
                }
                Err(RecvTimeoutError::Timeout) => (),
            }
        }
    }
}

pub struct Output {
    records: SyncSender<Vec<u8>>,
    receipts: Receiver<io::Result<()>>,
    abandoned: Cell<bool>,
}

impl Output {
    fn open() -> io::Result<Self> {
        let (records, deliveries) = mpsc::sync_channel::<Vec<u8>>(1);
        let (done, receipts) = mpsc::sync_channel(1);
        // One outstanding frame at a time. Keep a blocked stdout write off
        // the signal-handling thread, including delivery of the final status.
        std::thread::Builder::new().spawn(move || {
            for bytes in deliveries {
                let mut out = io::stdout().lock();
                let result = out
                    .write_all(&bytes)
                    .and_then(|_| out.write_all(b"\n"))
                    .and_then(|_| out.flush());
                if done.send(result).is_err() {
                    break;
                }
            }
        })?;
        Ok(Self {
            records,
            receipts,
            abandoned: Cell::new(false),
        })
    }

    fn write(&self, bytes: Vec<u8>, signal: &AtomicUsize) -> Result<(), Failure> {
        let disconnected = || Failure::new("guest_disconnected");
        // Once a blocked write is abandoned, even a failure terminal would
        // append to a potentially partial record. The host must discard it.
        if self.abandoned.get() {
            interrupted(signal)?;
            return Err(disconnected());
        }
        self.records.send(bytes).map_err(|_| disconnected())?;
        loop {
            match self.receipts.recv_timeout(SIGNAL_CHECK) {
                Ok(Ok(())) => return Ok(()),
                Ok(Err(_)) | Err(RecvTimeoutError::Disconnected) => {
                    self.abandoned.set(true);
                    return Err(disconnected());
                }
                Err(RecvTimeoutError::Timeout) => {
                    if let Err(failure) = interrupted(signal) {
                        self.abandoned.set(true);
                        return Err(failure);
                    }
                }
            }
        }
    }
}

#[derive(Serialize, Default)]
pub struct Terminal {
    pub code: u8,
    pub report: Option<Value>,
    pub status: Option<Value>,
}

#[derive(Default)]
struct TerminalBytes(Vec<u8>);
impl Write for TerminalBytes {
    fn write(&mut self, part: &[u8]) -> io::Result<usize> {
        if part.len() > TERMINAL_LIMIT - self.0.len() {
            return Err(io::Error::other(
                "Auto Review report exceeds 8 MiB; split the review into smaller changes.",
            ));
        }
        self.0.extend_from_slice(part);
        Ok(part.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub fn run(flags: &[String]) -> io::Result<u8> {
    let signal = reviewer::signals()?;
    let output = Output::open()?;
    let mut terminal = Terminal::default();
    let result = (|| {
        validate_options(flags)?;
        review::run_with_repository(
            flags,
            &signal,
            &mut io::sink(),
            review::Delivery::StreamGuest(&mut terminal, &output),
            || Repository::open_stream_guest(&std::env::current_dir()?),
        )
    })();
    terminal.code = result.unwrap_or_else(|error| {
        eprintln!("autoreview: {error}");
        if error.kind() == io::ErrorKind::InvalidInput {
            2
        } else {
            1
        }
    });
    let mut bytes = TerminalBytes::default();
    if let Err(e) = serde_json::to_writer(&mut bytes, &terminal) {
        // Never expose a partial terminal record or a successful report if
        // serialization exceeded the caller's terminal-record limit.
        eprintln!("autoreview: {e}");
        bytes.0 = br#"{"code":1,"report":null,"status":null}"#.to_vec();
        terminal.code = 1;
    }
    if let Err(failure) = interrupted(&signal) {
        let exit = 128 + failure.signal as u8;
        if terminal.code != exit {
            return Ok(exit);
        }
    }
    match output.write(bytes.0, &signal) {
        Ok(()) => Ok(interrupted(&signal)
            .err()
            .map_or(terminal.code, |f| 128 + f.signal as u8)),
        Err(failure) if failure.signal != 0 => Ok(128 + failure.signal as u8),
        Err(failure) => Err(io::Error::other(failure.reason)),
    }
}

pub fn verify(directory: &str) -> io::Result<u8> {
    let path = Path::new(directory);
    if !path.is_absolute() {
        return Err(io::Error::other("guest directory must be absolute"));
    }
    crate::skill::verify(path)?;
    print!("autoreview-stdio-v1");
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_limits_exclude_lf_and_stop_before_another_record() {
        let mut exact = vec![b' '; RESULT_LIMIT as usize];
        exact.extend_from_slice(b"\n{}\n");
        let mut input = exact.as_slice();
        assert_eq!(
            read_reply(&mut input).ok().unwrap().len(),
            RESULT_LIMIT as usize
        );
        assert_eq!(
            read_reply(&mut input).ok().as_deref(),
            Some(b"{}".as_slice())
        );
        assert_eq!(
            read_reply(&mut input).unwrap_err().reason,
            "guest_disconnected"
        );
        assert!(read_reply(&mut b"{}\r\n".as_slice()).is_err());

        let mut bytes = TerminalBytes::default();
        bytes.write_all(&vec![b'x'; TERMINAL_LIMIT]).unwrap();
        assert!(bytes.write_all(b"x").is_err());
        assert_eq!(bytes.0.len(), TERMINAL_LIMIT);
    }
}
