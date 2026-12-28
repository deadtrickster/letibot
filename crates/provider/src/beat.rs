//! The beat: how a provider waits for a silent door without going deaf. `ureq` blocks and the
//! engine asks its callback only at a delta, so an `Idle` goes out on each beat over the POST and
//! the body; a `Stop` leaves the thread to its own deadlines, as ureq cannot shut the socket.

use letibot_backend::{BackendError, Delta, StreamFlow};

/// How long a silent wait goes before the caller is asked whether to stop.
pub(crate) const BEAT: std::time::Duration = std::time::Duration::from_millis(250);

/// Run a blocking exchange on a thread of its own and wait for it in beats, saying
/// [`Delta::Idle`] at each: a `Stop` leaves the thread to finish on its own and answers `Aborted`.
pub(crate) fn off_thread<T: Send + 'static>(
    on_delta: &mut dyn FnMut(&Delta) -> StreamFlow,
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, BackendError> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(work());
    });
    loop {
        match rx.recv_timeout(BEAT) {
            Ok(v) => return Ok(v),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                if on_delta(&Delta::Idle) == StreamFlow::Stop {
                    return Err(BackendError::Aborted);
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                return Err(BackendError::unreachable(
                    "the request's thread ended without an answer".to_string(),
                    None,
                ));
            }
        }
    }
}

/// The body's lines, read on a thread of its own: `None` at the end. Once the receiver is gone the
/// thread stops at the next line, which drops the connection.
pub(crate) fn lines_off_thread(
    body: impl std::io::Read + Send + 'static,
) -> std::sync::mpsc::Receiver<Option<std::io::Result<String>>> {
    use std::io::BufRead as _;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in std::io::BufReader::new(body).lines() {
            let stop = line.is_err();
            if tx.send(Some(line)).is_err() || stop {
                return;
            }
        }
        let _ = tx.send(None);
    });
    rx
}

/// The body, with a bound on its silence: `idle` with no byte at all fails the read as
/// `io::ErrorKind::TimedOut`. ureq's `timeout_recv_body` is a total and not a per-read one, and it
/// flattens its own timeout into `io::Error::other`, so a gap in a stream needs a bound of its own.
pub(crate) fn silent_body(
    body: impl std::io::Read + Send + 'static,
    idle: std::time::Duration,
) -> impl std::io::Read {
    let (tx, rx) = std::sync::mpsc::channel::<std::io::Result<Vec<u8>>>();
    std::thread::spawn(move || {
        let mut body = body;
        let mut buf = vec![0u8; 8192];
        loop {
            match body.read(&mut buf) {
                // The body is over. Dropping the sender is what the reader reads as EOF.
                Ok(0) => return,
                Ok(n) => {
                    if tx.send(Ok(buf[..n].to_vec())).is_err() {
                        return;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    let _ = tx.send(Err(e));
                    return;
                }
            }
        }
    });
    SilentBody {
        rx,
        idle,
        held: Vec::new(),
    }
}

/// See [`silent_body`].
struct SilentBody {
    rx: std::sync::mpsc::Receiver<std::io::Result<Vec<u8>>>,
    idle: std::time::Duration,
    /// A chunk can be longer than the caller's buffer; what one read left over.
    held: Vec<u8>,
}

impl std::io::Read for SilentBody {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.held.is_empty() {
            // No silence deadline given (`stream_silence_seconds = 0`): the stream's own budget alone.
            let next = if self.idle.is_zero() {
                self.rx.recv().ok()
            } else {
                match self.rx.recv_timeout(self.idle) {
                    Ok(v) => Some(v),
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::TimedOut,
                            format!("the stream went silent for {} ms", self.idle.as_millis()),
                        ));
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => None,
                }
            };
            // The reader thread is gone without a verdict, and it only ever leaves there at an EOF.
            let Some(v) = next else { return Ok(0) };
            self.held = v?;
        }
        let n = buf.len().min(self.held.len());
        buf[..n].copy_from_slice(&self.held[..n]);
        self.held.drain(..n);
        Ok(n)
    }
}
