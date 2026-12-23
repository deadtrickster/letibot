//! The spill seam: `[... N bytes, L lines omitted; read_blob id=H offset=O length=N returns them ...]`.
//! Rows written before the blob store spell it `read_spill hash=H`; both read back.

/// What a spill took out of the middle of a result, and where `read_blob` finds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seam {
    pub bytes: usize,
    pub lines: usize,
    pub hash: String,
    /// The first omitted byte in the full output.
    pub offset: usize,
}

const OPEN: &str = "[... ";
const CLOSE: &str = " returns them ...]";
const LOCATOR: &str = " lines omitted; read_blob id=";
const LEGACY_LOCATOR: &str = " lines omitted; read_spill hash=";

impl Seam {
    /// The line the model reads. Everything `read_blob` needs is in it, so one call follows.
    pub fn render(&self) -> String {
        format!(
            "{OPEN}{} bytes, {}{LOCATOR}{} offset={} length={}{CLOSE}",
            self.bytes, self.lines, self.hash, self.offset, self.bytes
        )
    }

    /// The widest line a payload of `n` bytes can carry, for reserving room before the hash is
    /// known: every number is at most `n`, and the hash is a full blob id.
    pub fn widest_len(n: usize) -> usize {
        Seam {
            bytes: n,
            lines: n,
            hash: "0".repeat(64),
            offset: n,
        }
        .render()
        .len()
    }

    /// The seam back from a line of a result, or `None` for any other line.
    pub fn parse(line: &str) -> Option<Seam> {
        let body = line.trim().strip_prefix(OPEN)?.strip_suffix(CLOSE)?;
        let (bytes, rest) = body.split_once(" bytes, ")?;
        let (lines, rest) = rest
            .split_once(LOCATOR)
            .or_else(|| rest.split_once(LEGACY_LOCATOR))?;
        let (hash, rest) = rest.split_once(" offset=")?;
        let (offset, length) = rest.split_once(" length=")?;
        let seam = Seam {
            bytes: bytes.parse().ok()?,
            lines: lines.parse().ok()?,
            hash: hash.to_string(),
            offset: offset.parse().ok()?,
        };
        (length.parse::<usize>().ok()? == seam.bytes && !seam.hash.is_empty()).then_some(seam)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_seam_reads_back_as_itself_and_nothing_else_does() {
        let s = Seam {
            bytes: 150_123,
            lines: 3_011,
            hash: "0123456789abcdef".into(),
            offset: 25_000,
        };
        assert_eq!(Seam::parse(&s.render()), Some(s.clone()));
        assert_eq!(Seam::parse(&format!("  {}  ", s.render())), Some(s));
        assert_eq!(Seam::parse("[... ordinary text ...]"), None);
        assert_eq!(Seam::parse("line 42"), None);
        let blob = Seam {
            bytes: 1_000,
            lines: 999,
            hash: "f".repeat(64),
            offset: 1_000,
        };
        assert!(Seam::widest_len(1_000) >= blob.render().len());
    }

    /// A row written before the blob store still names its spill.
    #[test]
    fn the_legacy_spelling_still_parses() {
        let old = "[... 10 bytes, 1 lines omitted; read_spill hash=0123456789abcdef offset=4 length=10 returns them ...]";
        let s = Seam::parse(old).expect("the old spelling");
        assert_eq!(
            (s.hash.as_str(), s.offset, s.bytes),
            ("0123456789abcdef", 4, 10)
        );
        assert!(s.render().contains("read_blob id=0123456789abcdef"));
    }
}
