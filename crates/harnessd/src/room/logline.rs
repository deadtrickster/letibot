//! The time in front of every line the room's coordinator writes.
//!
//! A Mac's log is launchd's `StandardErrorPath` (`~/Library/Logs/letibot/rooms.log`): a file the
//! daemon appends to and nobody stamps. On a box whose log is the journal, journald puts its own
//! time on each line; in the file there is only the line's own, and a log whose 190 entries say
//! `memory caps OFF` and nothing about when cannot be read.
//!
//! The prefix is installed by moving fd 2 onto a pipe this process owns, and draining it on a
//! thread that stamps each line. Every writer is covered without touching a call site: the room's
//! own `eprintln!`s, the daemon's, a panic message, and a child that inherited the descriptor.

use std::io::{BufRead, BufReader, Write};
use std::os::fd::{FromRawFd, RawFd};
use std::sync::atomic::{AtomicBool, Ordering};

/// Whether the prefix is installed. A second [`install`] is a no-op: two pipes and two threads
/// would stamp every line twice.
static INSTALLED: AtomicBool = AtomicBool::new(false);

/// Put a local ISO-ish date and time in front of every line this process writes to stderr. Called
/// where the process becomes the room's coordinator, which is the process whose stderr is a log
/// file - launchd's, a test's pipe, or a terminal a person is watching.
pub fn install() {
    if INSTALLED.swap(true, Ordering::SeqCst) {
        return;
    }
    let mut fds: [RawFd; 2] = [0, 0];
    // SAFETY: `pipe` writes two live descriptors into `fds` and nothing else.
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return;
    }
    // SAFETY: `dup` on the live descriptor 2; the answer is another one or -1.
    let saved = unsafe { libc::dup(2) };
    if saved < 0 {
        // SAFETY: both descriptors came from the `pipe` above and are ours.
        unsafe {
            libc::close(fds[0]);
            libc::close(fds[1]);
        }
        return;
    }
    // SAFETY: `dup2` puts the pipe's write end at 2, so every later write to stderr lands in the
    // pipe. The descriptor that was there is held by `saved`, so nothing is lost.
    if unsafe { libc::dup2(fds[1], 2) } < 0 {
        // SAFETY: as above; `saved` is ours too.
        unsafe {
            libc::close(fds[0]);
            libc::close(fds[1]);
            libc::close(saved);
        }
        return;
    }
    // SAFETY: both are ours alone now - the reader is closed nowhere else and `saved` is a second
    // handle on the real stderr.
    let (reader, out) = unsafe {
        (
            std::fs::File::from_raw_fd(fds[0]),
            std::fs::File::from_raw_fd(saved),
        )
    };
    // SAFETY: the write end is at 2 now; this process holds no other handle on it.
    unsafe { libc::close(fds[1]) };
    let _ = std::thread::Builder::new()
        .name("room-log".into())
        .spawn(move || drain(reader, out));
}

/// Read the pipe forever and stamp what comes out of it. This thread ends with the process; a line
/// still in the pipe when it ends is a line written as the process died.
fn drain(reader: std::fs::File, mut out: std::fs::File) {
    let mut input = BufReader::new(reader);
    let _ = stamp_lines(&mut input, &mut out, &now_prefix);
}

/// Put `stamp()` in front of every line of `input`, writing to `out`. Split out of [`drain`] so a
/// test drives it with bytes and a clock of its own: the rule - one stamp per line, and none
/// dropped - is this function, and the pipe is only how the lines reach it.
pub fn stamp_lines(
    input: &mut dyn BufRead,
    out: &mut dyn Write,
    stamp: &dyn Fn() -> String,
) -> std::io::Result<()> {
    let mut buf: Vec<u8> = Vec::new();
    loop {
        buf.clear();
        if input.read_until(b'\n', &mut buf)? == 0 {
            return Ok(());
        }
        let body = match buf.last() {
            Some(b'\n') => &buf[..buf.len() - 1],
            _ => &buf[..],
        };
        let mut line = Vec::with_capacity(buf.len() + 32);
        line.extend_from_slice(stamp().as_bytes());
        line.extend_from_slice(body);
        line.push(b'\n');
        out.write_all(&line)?;
        out.flush()?;
    }
}

/// The prefix: `2026-12-12T18:03:41 ` - local time, because the person reading a log is in one
/// place and the box is in the same one.
pub fn now_prefix() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as libc::time_t)
        .unwrap_or(0);
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: `localtime_r` writes into `tm` and reads `secs`; both are this function's own, and
    // the `_r` form keeps it usable from the two threads that may print at once.
    let ok = unsafe { !libc::localtime_r(&secs, &mut tm).is_null() };
    if !ok {
        return String::new();
    }
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02} ",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every line carries the stamp and nothing is dropped, whether the input ends with a newline
    /// or not - a shutdown's last line is written without one often enough.
    #[test]
    fn every_line_gets_the_stamp_and_none_is_dropped() {
        let clock = || "2026-12-12T18:03:41 ".to_string();
        let mut input =
            std::io::Cursor::new(b"harnessd: one\nroom: two\nlast with no newline".to_vec());
        let mut out: Vec<u8> = Vec::new();
        stamp_lines(&mut input, &mut out, &clock).expect("stamped");
        assert_eq!(
            String::from_utf8(out).expect("utf8"),
            "2026-12-12T18:03:41 harnessd: one\n\
             2026-12-12T18:03:41 room: two\n\
             2026-12-12T18:03:41 last with no newline\n"
        );
    }

    /// The stamp is a date and a time a person can read and a script can cut: 19 characters and a
    /// space, in the order a log sorts by.
    #[test]
    fn the_stamp_is_an_iso_date_and_a_local_time() {
        let at = now_prefix();
        assert_eq!(at.len(), 20, "YYYY-MM-DDTHH:MM:SS and a space: {at:?}");
        assert_eq!(&at[4..5], "-");
        assert_eq!(&at[7..8], "-");
        assert_eq!(&at[10..11], "T");
        assert_eq!(&at[13..14], ":");
        assert_eq!(&at[16..17], ":");
        assert!(at.ends_with(' '), "{at:?}");
        let year: i32 = at[..4].parse().expect("a four-digit year");
        assert!((2020..2100).contains(&year), "{at:?}");
    }
}
