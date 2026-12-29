//! The `rano://` link: what a file named on the screen opens at.
//!
//! A head runs on a box and is read on another machine, so the `file://HOST/PATH` rano's
//! `term::links` draws is a half-truth: it names a file the box holds and is opened on the laptop,
//! where the host does not resolve and the path is not there. Every file link the frame carries is
//! therefore rewritten to `rano://HOST/PATH[:LINE]`, which the reader's machine answers by running
//! rano where the file is - the grammar, and what a handler must do with one, are
//! `docs/rano-links.md`. An `https://` URL is left exactly as it is: an artifact at
//! `https://chat.h.khaprov.com/artifacts/a/<id>` is a page, and a browser is the right answer for
//! a page.
//!
//! Two things happen to a finished row: the scheme swap, and an `id=` on every opener, so the rows
//! one link was wrapped over carry the same id and the terminal joins them instead of offering
//! fragments of one link.
//!
//! A click inside this head never leaves the process: [`crate::app::App::open_link`] asks
//! [`RanoLinks::local_file`], which reads the URL back to the path it came from, and opens the
//! editor pane - the same rano the URL would have started.

use std::fmt::Write as _;

/// The scheme a file link carries. `docs/rano-links.md` is its contract.
pub(crate) const SCHEME: &str = "rano://";

/// The opening of an OSC 8 sequence, before its parameters.
const OSC8: &str = "\x1b]8;";

/// What a file link names: the host to carry in the URL, which is `[links] host` over this box's
/// own name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RanoLinks {
    /// The host a `rano://` URL carries for a file on this box.
    host: String,
    /// This machine as `gethostname` answers it - the name rano spells into the `file://` URLs this
    /// frame carries, and the one host whose files are here.
    own: String,
}

impl Default for RanoLinks {
    fn default() -> Self {
        Self::new(None)
    }
}

impl RanoLinks {
    /// `[links] host` over the box's own name: the first label of `gethostname()`, the word
    /// `ssh lab2x1` takes when the reader's `~/.ssh/config` holds no alias for the box.
    pub(crate) fn new(host: Option<String>) -> Self {
        let own = hostname();
        let short = own.split('.').next().unwrap_or("").to_string();
        RanoLinks {
            host: host.filter(|h| !h.trim().is_empty()).unwrap_or(short),
            own,
        }
    }

    /// Is this the machine the head is sitting on? The full `gethostname`, its first label and
    /// loopback all spell it. Another name is another box's file, and its link keeps that name so
    /// the handler connects there rather than opening a file of this box that was never meant.
    fn is_own(&self, host: &str) -> bool {
        host.is_empty()
            || host == self.own
            || host == self.own.split('.').next().unwrap_or("")
            || host == self.host
            || host == "localhost"
    }

    /// The `rano://` URL for the `file://` URL a row carries, or `None` when it is not one. The
    /// percent-encoded path and the `:LINE` this head put on its end are kept byte for byte; the
    /// scheme and the host are what change.
    fn file_to_rano(&self, url: &str) -> Option<String> {
        let rest = url.strip_prefix("file://")?;
        let at = rest.find('/')?;
        let (host, path) = (&rest[..at], &rest[at..]);
        let host = if self.is_own(host) {
            self.host.as_str()
        } else {
            host
        };
        Some(format!("{SCHEME}{host}{path}"))
    }

    /// The file a `rano://` URL of THIS box names, as a path and a line: the reader's machine would
    /// `ssh` to open it, and a click inside this head has the file already. A URL naming another
    /// box answers `None`, so it goes to the platform's opener as any other URL does.
    pub(crate) fn local_file(&self, url: &str) -> Option<(String, usize)> {
        let rest = url.strip_prefix(SCHEME)?;
        let at = rest.find('/')?;
        if !self.is_own(&rest[..at]) {
            return None;
        }
        Some(super::links::path_and_line(&rest[at..]))
    }

    /// The row with every OSC 8 link rewritten: a `file://` URL becomes `rano://HOST/PATH[:LINE]`,
    /// and every opener carries `id=`, the same value for the same URL however many rows a wrap
    /// spread it over. `None` when the row holds no link, which is almost every row.
    pub(crate) fn rewrite_row(&self, row: &str) -> Option<String> {
        if !row.contains(OSC8) {
            return None;
        }
        let mut out = String::with_capacity(row.len() + 32);
        let mut rest = row;
        loop {
            let Some(at) = rest.find(OSC8) else {
                out.push_str(rest);
                break;
            };
            out.push_str(&rest[..at]);
            let body = &rest[at + OSC8.len()..];
            let Some((seq, term, tail)) = osc8_body(body) else {
                // A sequence nothing terminates: the row goes through as drawn rather than having
                // an end invented for it.
                out.push_str(&rest[at..]);
                break;
            };
            // `params;URI`. A URI is empty only in the closer, which carries no parameters and
            // goes through exactly as it came.
            match seq.split_once(';') {
                Some((_, uri)) if !uri.is_empty() => {
                    let url = self.file_to_rano(uri).unwrap_or_else(|| uri.to_string());
                    let _ = write!(out, "{OSC8}id={};{url}{term}", link_id(&url));
                }
                _ => out.push_str(&rest[at..rest.len() - tail.len()]),
            }
            rest = tail;
        }
        Some(out)
    }
}

/// An OSC 8 string as `(parameters;URI, its terminator, the rest of the row)`, the terminator being
/// the BEL or the ST that ends it - whichever comes first. `None` when the row simply stops, which
/// is a sequence no terminal would read.
fn osc8_body(body: &str) -> Option<(&str, &str, &str)> {
    let bel = body.find('\u{7}');
    let st = body.find("\x1b\\");
    let (end, term) = match (bel, st) {
        (Some(b), Some(s)) if b < s => (b, "\u{7}"),
        (Some(b), None) => (b, "\u{7}"),
        (_, Some(s)) => (s, "\x1b\\"),
        (None, None) => return None,
    };
    Some((&body[..end], term, &body[end + term.len()..]))
}

/// The `id=` a link carries: the URL's own hash, so the rows one link was wrapped over agree and a
/// frame redraw does not move the id out from under a terminal that is tracking the link. A
/// collision joins two links that are not one link, which a reader sees as a highlight that covers
/// one link too many; 32 bits is far past the few dozen links a frame holds.
fn link_id(url: &str) -> String {
    // FNV-1a, 64 bits, folded to 32 so the id stays a short word.
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in url.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x100_0000_01b3);
    }
    format!("{:08x}", ((h >> 32) ^ h) as u32)
}

/// `gethostname()` - the same call rano's `term::links` spells a `file://` host with, so the two
/// agree about which name is this machine's.
fn hostname() -> String {
    static NAME: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    NAME.get_or_init(|| {
        let mut buf = [0u8; 256];
        let ok = unsafe { libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) };
        if ok != 0 {
            return String::new();
        }
        let end = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
        String::from_utf8_lossy(&buf[..end]).into_owned()
    })
    .clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn links(host: &str) -> RanoLinks {
        RanoLinks {
            host: host.into(),
            own: "lab2x1.home.khaprov.com".into(),
        }
    }

    /// The file URL rano draws becomes a `rano://` URL carrying the same path and the same
    /// `:LINE`, with the configured host standing for this box.
    #[test]
    fn a_file_url_becomes_a_rano_url_with_its_path_and_line() {
        let l = links("lab2x1");
        assert_eq!(
            l.file_to_rano("file://lab2x1.home.khaprov.com/home/dead/w/src/main.rs:120")
                .unwrap(),
            "rano://lab2x1/home/dead/w/src/main.rs:120"
        );
        // The short spelling is this box too, and a percent-encoded path and a line-less URL keep
        // what they had.
        assert_eq!(
            l.file_to_rano("file://lab2x1/w/my%20file.txt").unwrap(),
            "rano://lab2x1/w/my%20file.txt"
        );
        assert_eq!(
            l.file_to_rano("file:///w/src/main.rs:7").unwrap(),
            "rano://lab2x1/w/src/main.rs:7"
        );
    }

    /// A URL naming ANOTHER box keeps that box's name: the handler is meant to connect there, and
    /// rewriting it to this head's host would open a file of this box that was never meant.
    #[test]
    fn a_file_url_of_another_box_keeps_that_host() {
        let l = links("lab2x1");
        assert_eq!(
            l.file_to_rano("file://lab1x1.home.khaprov.com/home/dead/x.rs:3")
                .unwrap(),
            "rano://lab1x1.home.khaprov.com/home/dead/x.rs:3"
        );
    }

    /// `https://` is a page and stays a page - the artifact viewer included.
    #[test]
    fn an_https_url_is_not_a_file() {
        let l = links("lab2x1");
        assert_eq!(
            l.file_to_rano("https://chat.h.khaprov.com/artifacts/a/weekly-report"),
            None
        );
        assert_eq!(l.file_to_rano("mailto:dead@lab2x1"), None);
    }

    /// A click inside the head reads its own URL back to the file, so the editor pane still opens;
    /// a URL of another box is not this box's file and goes to the opener.
    #[test]
    fn a_rano_url_of_this_box_is_read_back_to_the_file() {
        let l = links("lab2x1");
        assert_eq!(
            l.local_file("rano://lab2x1/home/dead/w/src/main.rs:120"),
            Some(("/home/dead/w/src/main.rs".to_string(), 120))
        );
        assert_eq!(
            l.local_file("rano://lab2x1.home.khaprov.com/w/a%20b.rs"),
            Some(("/w/a b.rs".to_string(), 1))
        );
        assert_eq!(
            l.local_file("rano://localhost/w/x.rs:9"),
            Some(("/w/x.rs".to_string(), 9))
        );
        assert_eq!(l.local_file("rano://lab1x1/w/x.rs"), None);
        assert_eq!(l.local_file("https://example.com/x"), None);
    }

    /// The bytes on the row: the opener carries `id=` and the `rano://` URL, the label and the
    /// closer are what rano drew, and the URL a click answers with is the one the row carries.
    #[test]
    fn a_rows_opener_carries_the_id_and_the_rano_url() {
        let l = links("lab2x1");
        let url = "file://lab2x1.home.khaprov.com/w/src/main.rs:12";
        let row = format!("the bug is in \x1b]8;;{url}\x1b\\src/main.rs:12\x1b]8;;\x1b\\ ok");
        let rano = "rano://lab2x1/w/src/main.rs:12";
        assert_eq!(
            l.rewrite_row(&row).unwrap(),
            format!(
                "the bug is in \x1b]8;id={};{rano}\x1b\\src/main.rs:12\x1b]8;;\x1b\\ ok",
                link_id(rano)
            )
        );
        // The span is half-open over the row's own cells: 14 cells of prose, then the fourteen
        // cells of `src/main.rs:12`, so it ends at 28 - the same reading as the `to - from ==
        // visible_width` assertion a frame test makes.
        assert_eq!(
            crate::app::osc8_spans(&l.rewrite_row(&row).unwrap()),
            vec![(14, 28, rano.to_string())]
        );
    }

    /// The same URL is the same id on every row, which is the parameter's whole point: a label
    /// wrapped over three rows is one link to the terminal, not three.
    #[test]
    fn the_same_url_is_the_same_id_on_every_row() {
        let l = links("lab2x1");
        // The `id=` of the one link a row carries, read off the row after the rewrite.
        let id = |row: &str| {
            let linked = l.rewrite_row(row).unwrap();
            linked
                .split("\x1b]8;")
                .nth(1)
                .unwrap()
                .split(';')
                .next()
                .unwrap()
                .to_string()
        };
        let one = id("\x1b]8;;https://example.com/g\x1b\\first half\x1b]8;;\x1b\\");
        let two = id("\x1b]8;;https://example.com/g\x1b\\second half\x1b]8;;\x1b\\");
        assert_eq!(one, two);
        let other = id("\x1b]8;;https://example.com/other\x1b\\x\x1b]8;;\x1b\\");
        assert_ne!(one, other);
    }

    /// A row with no link is the same row: the rewrite costs a `None`, not a copy. An SGR-only row
    /// is not a link row either, and a BEL-terminated sequence keeps the terminator it came with.
    #[test]
    fn a_row_with_no_link_is_left_alone() {
        let l = links("lab2x1");
        assert_eq!(l.rewrite_row("plain words, 12:30 and a/b.rs"), None);
        assert_eq!(l.rewrite_row("\x1b[1;31merror\x1b[0m"), None);
        assert_eq!(
            l.rewrite_row("\x1b]8;;https://x.org\x07go\x1b]8;;\x07")
                .unwrap(),
            format!(
                "\x1b]8;id={};https://x.org\x07go\x1b]8;;\x07",
                link_id("https://x.org")
            )
        );
    }

    /// The id is the URL's own, so it does not move between frames or between heads.
    #[test]
    fn the_id_is_the_urls_own_and_does_not_move() {
        let url = "rano://lab2x1/w/x.rs";
        assert_eq!(link_id(url), link_id(url));
        assert_eq!(link_id(url).len(), 8);
    }

    /// With no `[links] host`, the URL carries the box's own short name, and a click on it is
    /// still read back as this box's file.
    #[test]
    fn with_no_configured_host_the_box_names_itself() {
        let l = RanoLinks::default();
        let short = hostname();
        let short = short.split('.').next().unwrap_or("").to_string();
        assert_eq!(l.host, short);
        let url = l
            .file_to_rano(&format!("file://{}/w/x.rs:4", hostname()))
            .unwrap();
        assert_eq!(url, format!("{SCHEME}{short}/w/x.rs:4"));
        assert_eq!(l.local_file(&url), Some(("/w/x.rs".to_string(), 4)));
    }
}
