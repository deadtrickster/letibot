//! What the operator pastes and what the composer makes of it: an image on the clipboard, a
//! bracketed paste of existing files, and the empty bracketed paste a Cmd+V on an image sends. A
//! chip is text in the composer's own buffer, so cursor, undo and submit carry the words shown.

use std::path::{Path, PathBuf};
use std::process::Command;

use letibot_sessionlog::protocol::{Attachment, AttachmentKind};

/// One chip in the composer - the text the operator sees and the attachment it stands for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Chip {
    /// The exact string inserted into the editor, and the thing this chip is found by.
    pub(crate) text: String,
    pub(crate) attachment: Attachment,
}

/// What one read of the clipboard found - a picture this head can take, or what the clipboard
/// holds instead, so a press that found nothing can say what it found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Read {
    /// A picture, as PNG bytes.
    Png(Vec<u8>),
    /// Text.
    Text,
    /// A file in Finder's hand, whose path is what to paste.
    File,
    /// A picture in a flavour this head cannot read, by the types it was offered as.
    Picture(String),
    /// Nothing at all.
    Empty,
    /// Something else, by the types it was offered as.
    Other(String),
}

impl Read {
    /// What the clipboard holds, read off the types it declares. A type is a UTI (`public.png`) or
    /// the legacy name beside it (`Apple PNG pasteboard type`), so the match is by word.
    pub(crate) fn of_types(types: &[&str]) -> Read {
        if types.is_empty() {
            return Read::Empty;
        }
        let has = |words: &[&str]| {
            types.iter().any(|t| {
                let t = t.to_ascii_lowercase();
                words.iter().any(|w| t.contains(w))
            })
        };
        // Text first: a rich copy carries both, and the terminal's own paste is the answer to it.
        if has(&[
            "plain-text",
            "public.text",
            "public.rtf",
            "public.html",
            "stringpboardtype",
            "rtfpboardtype",
            "htmlpboardtype",
        ]) {
            return Read::Text;
        }
        if has(&["file-url", "filenamespboardtype"]) {
            return Read::File;
        }
        let pictures: Vec<&str> = types.iter().filter(|t| is_picture(t)).copied().collect();
        if pictures.is_empty() {
            return Read::Other(types.join(", "));
        }
        // The UTI when there is one: the legacy name beside it is a sentence, with spaces.
        let utis: Vec<&str> = pictures
            .iter()
            .filter(|t| !t.contains(' '))
            .copied()
            .collect();
        if utis.is_empty() {
            Read::Picture(pictures.join(", "))
        } else {
            Read::Picture(utis.join(", "))
        }
    }

    /// The one sentence for a press that found this instead of a picture.
    pub(crate) fn said(&self) -> Option<String> {
        Some(match self {
            Read::Png(_) => return None,
            Read::Text => "the clipboard holds text, not a picture — nothing was pasted".to_string(),
            Read::File => "the clipboard holds a file, not a picture — paste its path instead (in Finder: Edit, Copy as Pathname)".to_string(),
            Read::Picture(t) => format!("the clipboard holds a picture as {t}, which this head cannot read — save it as PNG and paste the file's path instead"),
            Read::Empty => "the clipboard is empty — nothing was pasted".to_string(),
            Read::Other(t) => format!("the clipboard holds {t}, not a picture — nothing was pasted"),
        })
    }
}

/// Whether a declared type is a picture's - by word, since a UTI and the legacy name beside it
/// both count.
fn is_picture(t: &str) -> bool {
    let t = t.to_ascii_lowercase();
    [
        "png", "tiff", "jpeg", "jp2", "heic", "heif", "gif", "bmp", "webp", "avif", "icns",
    ]
    .iter()
    .any(|w| t.contains(w))
}

/// What the terminal's clipboard holds as far as this head is concerned. `Err` is *the reader could
/// not be asked* - the one answer with an install to suggest - and collapsing it into a quiet read
/// would hide a missing tool behind silence.
pub(crate) trait Clipboard: Send + Sync {
    /// One read. `dir` is where a reader that has to convert may put its intermediate.
    fn read(&self, dir: &Path) -> Result<Read, String>;
}

/// The real clipboard: `osascript` on macOS, `wl-paste` and then `xclip` on Linux.
#[cfg_attr(test, allow(dead_code))]
pub(crate) struct SystemClipboard;

impl Clipboard for SystemClipboard {
    fn read(&self, dir: &Path) -> Result<Read, String> {
        #[cfg(target_os = "macos")]
        {
            macos_image_in(dir)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = dir;
            linux_image()
        }
    }
}

/// The clipboard a head starts with. A test build starts with the fake one, and the rule lives here
/// rather than in each test's `app()`, because a real read is a subprocess against the operator's
/// desktop: it would attach their picture to a fixture or answer about their box, not this head.
pub(crate) fn default_clipboard() -> std::sync::Arc<dyn Clipboard> {
    #[cfg(test)]
    {
        std::sync::Arc::new(FakeClipboard::one(Ok(Read::Empty)))
    }
    #[cfg(not(test))]
    {
        std::sync::Arc::new(SystemClipboard)
    }
}

/// The flavours a picture is taken as, in the order they are asked for: PNG as it is, then the
/// ones `sips` converts - TIFF from Preview or Safari, and the rest. `type=extension`: the
/// extension is what the flavour is written as, and `sips` reads by it.
#[cfg(target_os = "macos")]
const WANTED: &[&str] = &[
    "public.png=png",
    "public.tiff=tiff",
    "public.jpeg=jpg",
    "public.heic=heic",
    "com.compuserve.gif=gif",
    "com.microsoft.bmp=bmp",
];

/// The one program that reads the pasteboard: `argv[0]` is [`WANTED`] joined, `argv[1]` the path
/// stem to write under. It answers `data:<type> <path>` for the first flavour that is there, or
/// `types:<list>` with none of them. JavaScript for Automation and not AppleScript's `the
/// clipboard`: that command coerces the picture into every standard type before answering, and
/// this asks for the one type.
#[cfg(target_os = "macos")]
const CLIPBOARD_JS: &str = r#"function run(argv) {
	ObjC.import("AppKit");
	var pb = $.NSPasteboard.generalPasteboard;
	var wanted = argv[0].split(",");
	for (var i = 0; i < wanted.length; i++) {
		var pair = wanted[i].split("=");
		var d = pb.dataForType($(pair[0]));
		if (!d.isNil()) {
			var path = argv[1] + "." + pair[1];
			return d.writeToFileAtomically($(path), true) ? "data:" + pair[0] + " " + path : "nowhere:" + path;
		}
	}
	return "types:" + ObjC.unwrap(pb.types.componentsJoinedByString($(",")));
}"#;

/// Numbers the intermediates, so two reads never share a name.
#[cfg(target_os = "macos")]
static INTERMEDIATES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// macOS: the pasteboard by [`CLIPBOARD_JS`]. The intermediate is written under the directory the
/// caller names - a test build's own, never the operator's ([`attachments_dir`]).
#[cfg(target_os = "macos")]
#[cfg_attr(test, allow(dead_code))]
fn macos_image_in(dir: &Path) -> Result<Read, String> {
    std::fs::create_dir_all(dir)
        .map_err(|e| format!("nowhere to put the picture ({}): {e}", dir.display()))?;
    let stem = dir.join(format!(
        "clipboard-{}-{}",
        std::process::id(),
        INTERMEDIATES.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let mut cmd = Command::new("osascript");
    cmd.arg("-l")
        .arg("JavaScript")
        .arg("-e")
        .arg(CLIPBOARD_JS)
        .arg(WANTED.join(","))
        .arg(&stem);
    let out = crate::gitfield::output_until(cmd, CLIPBOARD_DEADLINE).map_err(|e| match e {
        Some(e) if e.kind() == std::io::ErrorKind::NotFound => {
            "no `osascript` on this box, so the clipboard cannot be read — copy the file's \
             path and paste that instead"
                .to_string()
        }
        Some(e) => format!("the clipboard could not be read: {e}"),
        None => format!(
            "`osascript` did not answer within {}s, so nothing was pasted - the program that \
             owns the clipboard may be stuck",
            CLIPBOARD_DEADLINE.as_secs()
        ),
    })?;
    if !out.status.success() {
        return Err(
            match refused(&out, "`osascript` could not read the clipboard") {
                Some(Missing::Other(why)) => why,
                _ => "`osascript` could not read the clipboard, and said nothing".to_string(),
            },
        );
    }
    match parse_clipboard_answer(&String::from_utf8_lossy(&out.stdout))? {
        Answered::Data { kind, path } => {
            if kind == "public.png" {
                return read_png(&path);
            }
            convert(&path, &kind, &stem)
        }
        Answered::Types(types) => {
            let names: Vec<&str> = types.iter().map(String::as_str).collect();
            Ok(Read::of_types(&names))
        }
    }
}

/// The PNG the script wrote, as bytes; the file goes.
#[cfg(target_os = "macos")]
fn read_png(path: &Path) -> Result<Read, String> {
    let bytes = std::fs::read(path)
        .map_err(|e| format!("the picture could not be read from {}: {e}", path.display()))?;
    let _ = std::fs::remove_file(path);
    Ok(Read::Png(bytes))
}

/// `sips` turns the flavour `from` holds into a PNG beside it; both files go.
#[cfg(target_os = "macos")]
fn convert(from: &Path, kind: &str, stem: &Path) -> Result<Read, String> {
    let png = PathBuf::from(format!("{}.png", stem.display()));
    let mut cmd = Command::new("sips");
    cmd.args(["-s", "format", "png"])
        .arg(from)
        .arg("--out")
        .arg(&png);
    let out = crate::gitfield::output_until(cmd, SIPS_DEADLINE).map_err(|e| match e {
        Some(e) => format!("`sips` could not be started for the clipboard's {kind}: {e}"),
        None => format!(
            "`sips` did not convert the clipboard's {kind} within {}s",
            SIPS_DEADLINE.as_secs()
        ),
    })?;
    let _ = std::fs::remove_file(from);
    if !out.status.success() {
        return Err(format!(
            "the clipboard holds a picture as {kind} and `sips` could not convert it: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    read_png(&png)
}

/// What [`CLIPBOARD_JS`] answered.
#[derive(Debug, PartialEq, Eq)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
enum Answered {
    /// The flavour it wrote, and where.
    Data { kind: String, path: PathBuf },
    /// The types the clipboard declares, with none of the wanted ones there.
    Types(Vec<String>),
}

/// The script's one line, read. Anything else is a refusal to say which.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn parse_clipboard_answer(said: &str) -> Result<Answered, String> {
    let said = said.trim();
    let unknown = || format!("`osascript` answered `{said}`, which this head cannot read");
    if let Some(rest) = said.strip_prefix("data:") {
        let Some((kind, path)) = rest.split_once(' ') else {
            return Err(unknown());
        };
        return Ok(Answered::Data {
            kind: kind.to_string(),
            path: PathBuf::from(path),
        });
    }
    if let Some(types) = said.strip_prefix("types:") {
        let types = types
            .split(',')
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_string)
            .collect();
        return Ok(Answered::Types(types));
    }
    if let Some(path) = said.strip_prefix("nowhere:") {
        return Err(format!(
            "the picture could not be written to {path}: nowhere to put it"
        ));
    }
    Err(unknown())
}

/// Linux: `wl-paste` on Wayland, `xclip` on X11. With no PNG, the types either one lists name
/// what the clipboard holds instead; with neither installed, a sentence says what to install.
#[cfg(not(target_os = "macos"))]
#[cfg_attr(test, allow(dead_code))]
fn linux_image() -> Result<Read, String> {
    let readers: [(&str, &[&str]); 2] = [
        ("wl-paste", &["--type", "image/png", "--no-newline"]),
        (
            "xclip",
            &["-selection", "clipboard", "-t", "image/png", "-o"],
        ),
    ];
    let listings: [(&str, &[&str]); 2] = [
        ("wl-paste", &["--list-types"]),
        ("xclip", &["-selection", "clipboard", "-t", "TARGETS", "-o"]),
    ];
    let mut ran = false;
    for (program, args) in readers {
        match run(program, args) {
            Ok(Some(bytes)) => return Ok(Read::Png(bytes)),
            Ok(None) => ran = true,
            Err(Missing::Tool) => {}
            Err(Missing::Other(e)) => return Err(e),
        }
    }
    for (program, args) in listings {
        match run(program, args) {
            Ok(Some(out)) => {
                let text = String::from_utf8_lossy(&out);
                let types: Vec<&str> = text.split_whitespace().collect();
                return Ok(Read::of_types(&types));
            }
            Ok(None) => {}
            Err(Missing::Tool) => {}
            Err(Missing::Other(e)) => return Err(e),
        }
    }
    if ran {
        return Ok(Read::Empty);
    }
    Err(
        "no clipboard reader on this box: install `wl-clipboard` (wl-paste) for Wayland or \
         `xclip` for X11, then paste again"
            .to_string(),
    )
}

/// A reader that ran and said why it failed - the answer between *install it* and *there is no
/// picture*. An empty stderr has no sentence to show.
#[cfg(target_os = "macos")]
fn refused(out: &std::process::Output, what: &str) -> Option<Missing> {
    if out.status.success() {
        return None;
    }
    let said = String::from_utf8_lossy(&out.stderr);
    let said = said.trim();
    if said.is_empty() {
        return None;
    }
    Some(Missing::Other(format!("{what}: {said}")))
}

/// A subprocess's stdout, with the two answers worth telling apart: [`Missing::Tool`] is *install
/// it*, and `Ok(None)` from [`run`] is *it ran and had nothing*.
#[cfg_attr(target_os = "macos", allow(dead_code))]
enum Missing {
    /// The program is not installed.
    Tool,
    /// It ran and said something else went wrong.
    Other(String),
}

/// How long one press keeps asking a clipboard that has no picture yet - a writer still putting
/// the flavours up, a paste key that arrived first - before one sentence says what it held.
const CLIPBOARD_WAIT: std::time::Duration = std::time::Duration::from_millis(1500);
/// How the wait asks again.
const CLIPBOARD_POLL: std::time::Duration = std::time::Duration::from_millis(200);
/// How long one reader (`osascript`) may take. It runs on its own thread, so this bounds a reader
/// whose clipboard owner never answers and freezes nothing.
const CLIPBOARD_DEADLINE: std::time::Duration = std::time::Duration::from_secs(8);
/// The same for `sips`, converting a flavour nothing else can take.
#[cfg(target_os = "macos")]
const SIPS_DEADLINE: std::time::Duration = std::time::Duration::from_secs(20);

/// Run a program and take its stdout, or say which of the two failures it was.
#[cfg_attr(target_os = "macos", allow(dead_code))]
fn run(program: &str, args: &[&str]) -> Result<Option<Vec<u8>>, Missing> {
    run_within(program, args, CLIPBOARD_DEADLINE)
}

#[cfg_attr(target_os = "macos", allow(dead_code))]
fn run_within(
    program: &str,
    args: &[&str],
    limit: std::time::Duration,
) -> Result<Option<Vec<u8>>, Missing> {
    use crate::gitfield::Ran;
    let mut cmd = Command::new(program);
    cmd.args(args);
    match crate::gitfield::run_until(cmd, limit) {
        Ran::Ok(out) if !out.is_empty() => Ok(Some(out)),
        Ran::Ok(_) | Ran::Failed => Ok(None),
        Ran::NotStarted(e) if e.kind() == std::io::ErrorKind::NotFound => Err(Missing::Tool),
        Ran::NotStarted(e) => Err(Missing::Other(format!(
            "the clipboard could not be read: {e}"
        ))),
        Ran::TimedOut => Err(Missing::Other(format!(
            "`{program}` did not answer within {}s, so nothing was pasted - the program that \
             owns the clipboard may be stuck",
            limit.as_secs()
        ))),
    }
}

/// The files a paste names - one path, several, quoted, or with their spaces escaped. `[]` for a
/// paste that is not entirely existing files, which is the whole rule: a chip in the middle of
/// somebody's prose would rewrite what they wrote.
pub(crate) fn dropped_paths(text: &str) -> Vec<PathBuf> {
    let words = split_escaped(text);
    if words.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(words.len());
    for w in words {
        let p = Path::new(&w);
        if !p.is_file() {
            return Vec::new();
        }
        // Absolute, so what the head stat'ed is what the daemon opens: its working directory is
        // its own.
        match std::fs::canonicalize(p) {
            Ok(abs) => out.push(abs),
            Err(_) => return Vec::new(),
        }
    }
    out
}

/// Split on whitespace, honouring `'…'`, `"…"` and backslash escapes.
fn split_escaped(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut any = false;
    let mut chars = text.trim().chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => {
                cur.push(c);
                any = true;
            }
            (None, '\'') | (None, '"') => {
                quote = Some(c);
                any = true;
            }
            (None, '\\') => {
                if let Some(n) = chars.next() {
                    cur.push(n);
                    any = true;
                }
            }
            (None, c) if c.is_whitespace() => {
                if any {
                    out.push(std::mem::take(&mut cur));
                    any = false;
                }
            }
            (None, c) => {
                cur.push(c);
                any = true;
            }
        }
    }
    // An unterminated quote is not a path list - a paste that started a `"` is prose that
    // happens to be shaped like one, and guessing at where it ends would swallow the rest.
    if quote.is_some() {
        return Vec::new();
    }
    if any {
        out.push(cur);
    }
    out
}

/// One file as a chip, or the reason it cannot be one. The kind is what the BYTES are, not what the
/// name says, because the two ends agreeing matters more than the name the operator saw.
pub(crate) fn attachment_of(path: &Path) -> Result<Attachment, String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("could not be read: {e}"))?;
    if meta.is_dir() {
        return Err("that is a directory; attach a file".to_string());
    }
    let path_s = path.display().to_string();
    // Four kilobytes is more than every magic number this tree sniffs, and it keeps a chip from
    // reading a 200 MB shard to decide what to call it.
    let head = read_head(path, 4096);
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| path_s.clone());
    let media = letibot_transcript::media::sniff_mime(&path_s, &head);
    Ok(Attachment {
        // The kind is which CHANNEL the daemon will hand the model, so only a picture is `Image`: a
        // document (`application/pdf`) is a file chip whose bytes the daemon reads into a document
        // part, and a chip that called it an image would promise the model something it cannot take.
        kind: match media {
            Some(m) if m.starts_with("image/") => AttachmentKind::Image,
            _ => AttachmentKind::File,
        },
        path: path_s,
        media_type: match media {
            Some(m) => m.to_string(),
            None => text_mime(&name).to_string(),
        },
        bytes_len: meta.len(),
        name,
    })
}

/// The first `n` bytes of a file, or nothing it could read - a chip is not refused for a header
/// this cannot read, it is just called a file.
fn read_head(path: &Path, n: usize) -> Vec<u8> {
    use std::io::Read;
    let Ok(mut f) = std::fs::File::open(path) else {
        return Vec::new();
    };
    let mut buf = vec![0u8; n];
    match f.read(&mut buf) {
        Ok(got) => {
            buf.truncate(got);
            buf
        }
        Err(_) => Vec::new(),
    }
}

/// A text file's mime, from its name. Advisory only - the daemon reads the bytes - so a type
/// this does not know is `""` rather than an invented one.
fn text_mime(name: &str) -> &'static str {
    let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "txt" | "log" | "rs" | "py" | "go" | "c" | "h" | "sh" | "toml" | "lisp" => "text/plain",
        "md" => "text/markdown",
        "json" => "application/json",
        "csv" | "tsv" => "text/csv",
        "html" | "htm" => "text/html",
        "sql" => "text/plain",
        _ => "",
    }
}

/// The chip the composer draws, from the attachment alone. The number is a LABEL and not an index:
/// a chip deleted from the middle leaves the ones after it numbered as they were, because
/// renumbering would mean rewriting text the operator may have edited.
pub(crate) fn chip_text(nth: usize, a: &Attachment) -> String {
    let kind = match a.kind {
        AttachmentKind::Image => "image",
        AttachmentKind::File => "file",
    };
    let label = match a.kind {
        // `image/png` → `png`: the chip is 28 columns wide and the type is what a person reads.
        AttachmentKind::Image => a
            .media_type
            .split_once('/')
            .map(|(_, t)| t.to_string())
            .unwrap_or_else(|| a.media_type.clone()),
        AttachmentKind::File => a.name.clone(),
    };
    format!("[{kind} {nth} · {label} · {}]", size_said(a.bytes_len))
}

/// A byte count a person reads - `92 KiB`. The same shape the daemon's own sentences use.
pub(crate) fn size_said(bytes: u64) -> String {
    const K: u64 = 1024;
    if bytes >= K * K {
        format!("{:.1} MiB", bytes as f64 / (K * K) as f64)
    } else if bytes >= K {
        format!("{} KiB", bytes / K)
    } else {
        format!("{bytes} B")
    }
}

/// Where a head keeps the pictures it was given: one function, so a test can be given a directory of
/// its own and no test can reach the operator's. Production is a per-user 0700 runtime directory and
/// never `/tmp`; a test build resolves a directory of its own under `$TMPDIR` instead.
pub(crate) fn attachments_dir() -> PathBuf {
    #[cfg(test)]
    {
        // A directory per test PROCESS, so two test binaries cannot collide either.
        std::env::temp_dir().join(format!(
            "letibot-tui-tests-{}/attachments",
            std::process::id()
        ))
    }
    #[cfg(not(test))]
    {
        crate::app::panes::head_runtime_dir().join("attachments")
    }
}

/// A clipboard picture kept for the session - the file the chip points at. Under the runtime
/// directory and not `/tmp`, because whatever was on somebody's clipboard at a world-readable
/// predictable name is a disclosure and the classic symlink target. The name is session + counter.
pub(crate) fn save_clipboard_image(
    session_id: &str,
    n: u64,
    png: &[u8],
) -> Result<PathBuf, String> {
    save_clipboard_image_under(&attachments_dir(), session_id, n, png)
}

/// The same write, into a directory the caller names - the seam `spill_sub_out_under` is, and
/// for the same reason: a test must be able to put the file somewhere of its own, and there must be
/// one implementation of the write for it to reach.
pub(crate) fn save_clipboard_image_under(
    dir: &Path,
    session_id: &str,
    n: u64,
    png: &[u8],
) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir)
        .map_err(|e| format!("nowhere to put the picture ({}): {e}", dir.display()))?;
    let safe: String = session_id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let ext = match letibot_transcript::media::sniff_mime("", png) {
        Some("image/jpeg") => "jpg",
        _ => "png",
    };
    let path = dir.join(format!("{safe}-{n}.{ext}"));
    std::fs::write(&path, png).map_err(|e| {
        format!(
            "the picture could not be written to {}: {e}",
            path.display()
        )
    })?;
    Ok(path)
}

/// The tests' clipboard: the answers the test wrote down, in order, the last one for every read
/// after it - so a test can hold a picture back for three reads and let it land on the fourth.
#[cfg(test)]
pub(crate) struct FakeClipboard {
    answers: std::sync::Mutex<Vec<Result<Read, String>>>,
    reads: std::sync::atomic::AtomicUsize,
    /// How long the first read takes, as a reader on a loaded box does.
    stall: std::time::Duration,
}

#[cfg(test)]
impl FakeClipboard {
    /// One answer, for every read.
    pub(crate) fn one(answer: Result<Read, String>) -> Self {
        FakeClipboard::over(vec![answer])
    }

    /// The answers in the order the reads will take them, the last one for ever after.
    pub(crate) fn over(answers: Vec<Result<Read, String>>) -> Self {
        assert!(!answers.is_empty(), "a fake clipboard needs an answer");
        FakeClipboard {
            answers: std::sync::Mutex::new(answers),
            reads: std::sync::atomic::AtomicUsize::new(0),
            stall: std::time::Duration::ZERO,
        }
    }

    /// A fake whose first read takes this long, so a test can press again while the first press is
    /// still being answered.
    pub(crate) fn stalling(mut self, stall: std::time::Duration) -> Self {
        self.stall = stall;
        self
    }

    /// Behind the `Arc` the head holds it by, shared with the test so the test can count the reads.
    pub(crate) fn shared(self) -> std::sync::Arc<Self> {
        std::sync::Arc::new(self)
    }

    /// How many reads were made.
    pub(crate) fn reads(&self) -> usize {
        self.reads.load(std::sync::atomic::Ordering::Relaxed)
    }
}

#[cfg(test)]
impl Clipboard for FakeClipboard {
    fn read(&self, _dir: &Path) -> Result<Read, String> {
        let at = self
            .reads
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if at == 0 {
            std::thread::sleep(self.stall);
        }
        let answers = self
            .answers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        answers[at.min(answers.len() - 1)].clone()
    }
}

/// Which door asked. An empty bracketed paste is the terminal saying there is no text, so text
/// found there is news; a `cmd-v` the terminal forwarded keeps quiet about it, because the
/// terminal's own paste answers there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Ask {
    EmptyPaste,
    Key,
}

/// The one answer a press's read comes back with.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Answer {
    /// The picture, as PNG bytes.
    Picture(Vec<u8>),
    /// No picture the head can take, and what the clipboard held instead.
    Nothing(Read),
    /// The reader could not be asked, or said why it could not read.
    Refused(String),
}

/// Read the clipboard for the thread a press starts, until there is a picture, the reader refuses,
/// or [`CLIPBOARD_WAIT`] has passed. Off the head's thread, because the read is a subprocess against
/// the desktop and the loop must not wait on one.
fn wait_for(clipboard: &dyn Clipboard, dir: &Path) -> Answer {
    wait_for_within(clipboard, dir, CLIPBOARD_WAIT, CLIPBOARD_POLL)
}

/// [`wait_for`] with the patience named, so a test does not sit through the real one.
fn wait_for_within(
    clipboard: &dyn Clipboard,
    dir: &Path,
    wait: std::time::Duration,
    poll: std::time::Duration,
) -> Answer {
    let began = std::time::Instant::now();
    loop {
        match clipboard.read(dir) {
            Ok(Read::Png(png)) => return Answer::Picture(png),
            Err(why) => return Answer::Refused(why),
            Ok(found) if began.elapsed() >= wait => return Answer::Nothing(found),
            Ok(_) => std::thread::sleep(poll),
        }
    }
}

impl crate::app::App {
    /// A test's clipboard - the one door, so no test can reach the operator's own.
    #[cfg(test)]
    pub(crate) fn set_clipboard(&mut self, c: std::sync::Arc<FakeClipboard>) {
        self.clipboard = c;
    }

    /// A test's directory for pasted pictures - the other door, and the one that keeps a
    /// fixture's screenshot out of the operator's paste directory. See [`attachments_dir`].
    #[cfg(test)]
    pub(crate) fn set_attachments_dir(&mut self, dir: std::path::PathBuf) {
        self.attachments_dir = Some(dir);
    }

    /// Put one file in the composer as a chip, at the caret, with one space before it unless the
    /// line already ends in whitespace: so `explain <chip>` reads as one sentence and a chip in an
    /// empty composer gets no leading space to trip over.
    pub(crate) fn chip_in(&mut self, a: Attachment) {
        let nth = self.chips.len() + 1;
        let text = chip_text(nth, &a);
        let before = self.input()[..self.editor.cursor().min(self.input().len())].to_string();
        let lead = if before.is_empty() || before.ends_with(char::is_whitespace) {
            ""
        } else {
            " "
        };
        self.editor.insert(&format!("{lead}{text} "));
        self.chips.push(Chip {
            text,
            attachment: a,
        });
    }

    /// A bracketed paste read as what it is: files when it names files, a picture when the terminal
    /// sent no text at all (a Cmd+V on an image), and text in every other case. Answers whether the
    /// paste was consumed - `false` means the editor should take it.
    pub(crate) fn paste_arrived(&mut self, pasted: String) -> bool {
        let files = crate::app::attachments::dropped_paths(&pasted);
        if !files.is_empty() {
            let mut refused: Vec<String> = Vec::new();
            for f in files {
                match crate::app::attachments::attachment_of(&f) {
                    Ok(a) => self.chip_in(a),
                    Err(why) => refused.push(format!("{}: {why}", f.display())),
                }
            }
            if !refused.is_empty() {
                self.say(&format!("not attached — {}", refused.join("; ")));
            }
            return true;
        }
        // An empty paste is the terminal's way of saying “no text”. A clipboard holding a
        // picture is exactly that case, and it is the one the operator's question was about.
        if !pasted.trim().is_empty() {
            return false;
        }
        self.ask_clipboard(Ask::EmptyPaste);
        true
    }

    /// Start the read a press asks for: the clipboard is read on a thread of its own ([`wait_for`])
    /// and the loop collects the answer ([`App::poll_clipboard`]).
    pub(crate) fn ask_clipboard(&mut self, ask: Ask) {
        // One press at a time: a second press while the first is being answered is the same press.
        if self.clipboard_job.is_some() {
            return;
        }
        let clipboard = std::sync::Arc::clone(&self.clipboard);
        let dir = self.attachments_dir.clone().unwrap_or_else(attachments_dir);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(wait_for(clipboard.as_ref(), &dir));
        });
        self.clipboard_job = Some((rx, ask));
    }

    /// Collect the read a press started, if it has answered: the chip, or the sentence. Called from
    /// the loop (`Driver::tick`), never from a paint; it never waits.
    pub(crate) fn poll_clipboard(&mut self) {
        let Some((rx, _)) = &self.clipboard_job else {
            return;
        };
        let answer = match rx.try_recv() {
            Ok(answer) => answer,
            Err(std::sync::mpsc::TryRecvError::Empty) => return,
            // A reader that died without answering leaves the silence it left; the next press asks.
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.clipboard_job = None;
                return;
            }
        };
        let (_, ask) = self.clipboard_job.take().expect("a job was just read");
        self.clipboard_answered(answer, ask);
    }

    /// The same collection, waiting for the answer: a test has no loop to collect it.
    #[cfg(test)]
    pub(crate) fn clipboard_settled(&mut self, limit: std::time::Duration) -> bool {
        let Some((rx, _)) = &self.clipboard_job else {
            return false;
        };
        let answer = match rx.recv_timeout(limit) {
            Ok(answer) => answer,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                panic!("the clipboard's read did not answer within {limit:?}")
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                self.clipboard_job = None;
                return false;
            }
        };
        let (_, ask) = self.clipboard_job.take().expect("a job was just read");
        self.clipboard_answered(answer, ask);
        true
    }

    /// What one read came to: the chip, the reader's refusal, or - once - what the clipboard held.
    fn clipboard_answered(&mut self, answer: Answer, ask: Ask) {
        match answer {
            Answer::Picture(png) => self.attach_picture(&png, "image/png"),
            Answer::Refused(why) => self.say(&format!("{why}{}", self.tmux_hint())),
            // The forwarded key keeps quiet about text: the terminal's own paste answers there.
            Answer::Nothing(Read::Text) if ask == Ask::Key => {}
            Answer::Nothing(found) => {
                if let Some(said) = found.said() {
                    self.say(&format!("{said}{}", self.tmux_hint()));
                }
            }
        }
    }

    /// What to change when only tmux keeps this head from the clipboard of the machine the person
    /// is at: the read above was of this box's.
    fn tmux_hint(&self) -> &'static str {
        if self.features.tmux_focus_off {
            ". That is this box's clipboard; to paste from your terminal's: tmux set -s focus-events on, reattach, restart this head"
        } else {
            ""
        }
    }

    /// The bytes the clipboard handed over, as a chip in the composer.
    pub(crate) fn attach_picture(&mut self, bytes: &[u8], mime: &str) {
        // What the clipboard hands over has to be a picture, not a claim of one: a header with no
        // body was sent and stored once, and a provider then refused every request carrying it for
        // ever. The check is the one `read` and the daemon make, at the one moment a person can re-paste.
        if !letibot_transcript::media::complete_image(mime, bytes) {
            let kind = if mime == "image/jpeg" { "JPEG" } else { "PNG" };
            self.say(&format!(
                "the clipboard's picture is not a complete {kind} — nothing was attached. Copy it \
                 again, or save it and paste the file's path instead.",
            ));
            return;
        }
        self.pasted_images += 1;
        let n = self.pasted_images;
        let session = self.session_id.clone();
        let path = match &self.attachments_dir {
            Some(dir) => {
                crate::app::attachments::save_clipboard_image_under(dir, &session, n, bytes)
            }
            None => crate::app::attachments::save_clipboard_image(&session, n, bytes),
        };
        let path = match path {
            Ok(p) => p,
            Err(why) => {
                self.say(&why);
                return;
            }
        };
        match crate::app::attachments::attachment_of(&path) {
            Ok(a) => {
                let chip = crate::app::attachments::chip_text(self.chips.len() + 1, &a);
                self.chip_in(a);
                self.say(&format!(
                    "attached {chip} — enter sends it with your message"
                ));
            }
            Err(why) => self.say(&format!(
                "the clipboard picture could not be attached: {why}"
            )),
        }
    }

    /// Backspace inside a chip takes the whole chip. Answers whether it did: the ledger entry goes
    /// with it, and so does the attachment, so what is left in the composer is what will be sent.
    pub(crate) fn backspace_chip(&mut self) -> bool {
        let text = self.input().to_string();
        let caret = self.editor.cursor().min(text.len());
        let Some((start, end, chip_text)) = self
            .chips
            .iter()
            .filter_map(|c| {
                // The occurrence the caret is at the end of, or inside of: a chip is a span and the
                // caret is where the next character would go. The space a chip is inserted with
                // counts as part of it, so the press right after a paste takes the chip, not the space.
                text.match_indices(c.text.as_str())
                    .map(|(i, m)| {
                        let e = i + m.len();
                        (i, if text[e..].starts_with(' ') { e + 1 } else { e })
                    })
                    .find(|(i, e)| caret > *i && caret <= *e)
                    .map(|(i, e)| (i, e, c.text.clone()))
            })
            .next()
        else {
            return false;
        };
        // And the space it was inserted with, when that is what stands between it and the word
        // before it: a chip deleted out of `explain [image 1 …]` must not leave `explain ` where a
        // caret was.
        let start = if start > 0 && text.as_bytes()[start - 1] == b' ' {
            start - 1
        } else {
            start
        };
        self.editor.kill_range(start..end);
        self.chips.retain(|c| c.text != chip_text);
        true
    }

    /// The chips this message carries, or `None` when one of them has gone and the send must not
    /// happen. A chip whose file is gone refuses the send and keeps the line: the words are the
    /// operator's, and a send that dropped the picture silently would answer about a file never seen.
    pub(crate) fn chips_to_send(&mut self, text: &str) -> Option<Vec<Attachment>> {
        let mut out = Vec::new();
        for chip in &self.chips {
            if !text.contains(&chip.text) {
                continue;
            }
            let path = Path::new(&chip.attachment.path);
            if !path.is_file() {
                let name = chip.attachment.name.clone();
                self.set_composer(text);
                self.say(&format!(
                    "{name} is gone — nothing was sent. Take the chip out and send again, or put \
                     the file back where it was."
                ));
                return None;
            }
            out.push(chip.attachment.clone());
        }
        Some(out)
    }
}

#[cfg(test)]
mod tests {

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn a_clipboard_reader_that_never_answers_is_cut_off() {
        let began = std::time::Instant::now();
        let r = run_within("sleep", &["30"], std::time::Duration::from_millis(300));
        assert!(began.elapsed() < std::time::Duration::from_secs(5));
        assert!(matches!(r, Err(Missing::Other(ref e)) if e.contains("did not answer")));
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn a_missing_reader_is_missing_and_an_empty_one_is_no_picture() {
        let limit = std::time::Duration::from_secs(5);
        assert!(matches!(
            run_within("letibot-no-such-clipboard-tool", &[], limit),
            Err(Missing::Tool)
        ));
        assert!(matches!(run_within("true", &[], limit), Ok(None)));
        assert!(matches!(run_within("false", &[], limit), Ok(None)));
        assert!(matches!(run_within("echo", &["x"], limit), Ok(Some(ref b)) if b == b"x\n"));
    }
    use super::*;

    fn dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "letibot-paste-{}-{tag}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.subsec_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&d).expect("a temp dir");
        d
    }

    /// A real PNG - the shared fixture, so this module's tests cannot drift back into a header
    /// that is not a picture. See `letibot_transcript::testing` for why that matters.
    fn png() -> Vec<u8> {
        letibot_transcript::testing::png(2, 2)
    }

    /// The write goes where it is told, and the seam is the reason a test can say so.
    #[test]
    fn a_clipboard_picture_is_written_into_the_directory_it_is_given() {
        let d = dir("under");
        let path = save_clipboard_image_under(&d, "s-1", 3, &png()).expect("a write");
        assert_eq!(path, d.join("s-1-3.png"), "{} ", path.display());
        assert_eq!(std::fs::read(&path).expect("the file"), png());
        // A session id with punctuation is a NAME, not a path: a separator here would be a write
        // somewhere else entirely.
        let odd = save_clipboard_image_under(&d, "a/b", 1, &png()).expect("a write");
        assert_eq!(odd, d.join("a-b-1.png"));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The default this build resolves is not the operator's directory - the guard, from the
    /// module that owns the answer. `tests/paste.rs` holds the same rule as behaviour.
    #[test]
    fn a_test_build_resolves_a_directory_of_its_own() {
        let mine = attachments_dir();
        assert_ne!(
            mine,
            crate::app::panes::head_runtime_dir().join("attachments")
        );
        assert!(
            mine.starts_with(std::env::temp_dir()),
            "a test build's directory is not under the temp dir: {}",
            mine.display()
        );
        assert!(
            !mine.starts_with(crate::app::panes::head_runtime_dir()),
            "{}",
            mine.display()
        );
    }

    /// One path is one chip.
    #[test]
    fn a_single_path_is_one_dropped_file() {
        let d = dir("single");
        let p = d.join("report.csv");
        std::fs::write(&p, "a,b\n").unwrap();
        let got = dropped_paths(&p.display().to_string());
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0], std::fs::canonicalize(&p).unwrap());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A drag-and-drop pastes SEVERAL, space-separated with the spaces escaped - the shape
    /// every terminal on this box produces, and the one a naive `split_whitespace` breaks.
    #[test]
    fn several_names_and_an_escaped_space_are_all_paths() {
        let d = dir("several");
        let one = d.join("one file.txt");
        let two = d.join("two.png");
        std::fs::write(&one, "one").unwrap();
        std::fs::write(&two, png()).unwrap();
        // Every space escaped, which is what Finder and iTerm2 paste for a dragged file.
        let pasted = format!(
            "{} {}",
            one.display().to_string().replace(' ', "\\ "),
            two.display()
        );
        let got = dropped_paths(&pasted);
        assert_eq!(got.len(), 2, "a path with a space is ONE path: {got:?}");
        assert_eq!(got[0], std::fs::canonicalize(&one).unwrap());
        assert_eq!(got[1], std::fs::canonicalize(&two).unwrap());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Quoted paths, both kinds of quote - Finder quotes a name with a space when the
    /// terminal's setting says to.
    #[test]
    fn a_quoted_path_is_one_path() {
        let d = dir("quoted");
        let p = d.join("my file.txt");
        std::fs::write(&p, "x").unwrap();
        for quoted in [format!("\"{}\"", p.display()), format!("'{}'", p.display())] {
            let got = dropped_paths(&quoted);
            assert_eq!(got.len(), 1, "{quoted} → {got:?}");
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A paste that is not a file stays text, which is the rule that keeps a sentence from
    /// being rewritten: the words were the operator's.
    #[test]
    fn text_that_is_not_a_file_stays_text() {
        assert!(dropped_paths("explain what README.md says about retries").is_empty());
        assert!(dropped_paths("").is_empty());
        assert!(dropped_paths("/definitely/not/here.png").is_empty());
        // One path and one word is a sentence, not a list of files - no chip is minted from a
        // half-recognised paste.
        let d = dir("mixed");
        let p = d.join("real.txt");
        std::fs::write(&p, "x").unwrap();
        assert!(
            dropped_paths(&format!("{} please", p.display())).is_empty(),
            "a paste that is only PARTLY files is not a paste of files"
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The kind comes from the bytes, and then from the name - the same order `read` keeps, so the
    /// chip and the part the daemon builds agree. The far end is the authority on what it can read.
    #[test]
    fn the_chip_is_named_for_what_the_bytes_are() {
        let d = dir("kinds");
        let picture = d.join("shot.txt");
        std::fs::write(&picture, png()).unwrap();
        let a = attachment_of(&std::fs::canonicalize(&picture).unwrap()).unwrap();
        assert_eq!(a.kind, AttachmentKind::Image);
        assert_eq!(a.media_type, "image/png");
        // Bytes that are neither a picture nor a `.png` by name are a FILE, which is the case
        // that matters: a log or a CSV must never be announced as a picture the model cannot read.
        let text = d.join("notes.txt");
        std::fs::write(&text, "this is not a picture at all").unwrap();
        let b = attachment_of(&std::fs::canonicalize(&text).unwrap()).unwrap();
        assert_eq!(b.kind, AttachmentKind::File);
        assert_eq!(b.media_type, "text/plain");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A PDF is a DOCUMENT, and the chip says so: calling it `Image` promises the model a picture
    /// of a file the daemon hands over as bytes.
    #[test]
    fn a_pdf_is_a_file_chip_and_not_an_image() {
        let d = dir("document");
        let memo = d.join("memo.pdf");
        std::fs::write(&memo, letibot_transcript::testing::pdf("the answer is 42")).unwrap();
        let a = attachment_of(&std::fs::canonicalize(&memo).unwrap()).unwrap();
        assert_eq!(
            a.kind,
            AttachmentKind::File,
            "a pdf was announced as an image"
        );
        assert_eq!(
            a.media_type, "application/pdf",
            "the chip states the type the daemon will read the bytes as"
        );
        // And the chip's words are the file's name, which is what a person recognises.
        assert_eq!(
            chip_text(1, &a),
            format!("[file 1 · memo.pdf · {}]", size_said(a.bytes_len))
        );
        // A picture under a `.pdf` name is still a picture: the bytes decide, as everywhere else.
        let lying = d.join("shot.pdf");
        std::fs::write(&lying, png()).unwrap();
        let b = attachment_of(&std::fs::canonicalize(&lying).unwrap()).unwrap();
        assert_eq!(b.kind, AttachmentKind::Image);
        assert_eq!(b.media_type, "image/png");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The chip's words, which the row in the transcript will show too.
    #[test]
    fn a_chip_says_what_it_is_and_how_big() {
        let image = Attachment {
            kind: AttachmentKind::Image,
            path: "/tmp/shot.png".into(),
            media_type: "image/png".into(),
            bytes_len: 94_208,
            name: "shot.png".into(),
        };
        assert_eq!(chip_text(1, &image), "[image 1 · png · 92 KiB]");
        let file = Attachment {
            kind: AttachmentKind::File,
            path: "/tmp/report.csv".into(),
            media_type: "text/csv".into(),
            bytes_len: 12_288,
            name: "report.csv".into(),
        };
        assert_eq!(chip_text(2, &file), "[file 2 · report.csv · 12 KiB]");
    }

    /// What the script answers, read: the flavour and its file, the types, and nothing else.
    #[test]
    fn the_clipboard_scripts_answer_is_the_flavour_it_wrote_or_the_types_it_found() {
        assert_eq!(
            parse_clipboard_answer("data:public.png /tmp/x/clipboard-1-0.png\n"),
            Ok(Answered::Data {
                kind: "public.png".to_string(),
                path: PathBuf::from("/tmp/x/clipboard-1-0.png"),
            })
        );
        assert_eq!(
            parse_clipboard_answer("types:public.png, Apple PNG pasteboard type,"),
            Ok(Answered::Types(vec![
                "public.png".to_string(),
                "Apple PNG pasteboard type".to_string()
            ]))
        );
        assert_eq!(
            parse_clipboard_answer("types:"),
            Ok(Answered::Types(Vec::new()))
        );
        let nowhere = parse_clipboard_answer("nowhere:/tmp/x.png").unwrap_err();
        assert!(nowhere.contains("/tmp/x.png"), "{nowhere}");
        for odd in ["data:public.png", "", "missing value"] {
            assert!(
                parse_clipboard_answer(odd)
                    .unwrap_err()
                    .contains("cannot read"),
                "{odd}"
            );
        }
    }

    /// The types a pasteboard declares, named - what it holds, in the words the sentence uses.
    #[test]
    fn the_types_a_pasteboard_declares_say_what_it_holds() {
        assert_eq!(Read::of_types(&[]), Read::Empty);
        assert_eq!(
            Read::of_types(&["public.utf8-plain-text", "NSStringPboardType"]),
            Read::Text
        );
        assert_eq!(Read::of_types(&["public.file-url"]), Read::File);
        // A screenshot's four: the UTIs, without the legacy names beside them.
        assert_eq!(
            Read::of_types(&[
                "public.png",
                "Apple PNG pasteboard type",
                "public.tiff",
                "NeXT TIFF v5.0 pasteboard type",
            ]),
            Read::Picture("public.png, public.tiff".to_string())
        );
        assert_eq!(
            Read::of_types(&["public.jpeg-2000"]),
            Read::Picture("public.jpeg-2000".to_string())
        );
        assert_eq!(
            Read::of_types(&["public.vcard"]),
            Read::Other("public.vcard".to_string())
        );
        // And each has its one sentence, naming it.
        for found in [
            Read::Text,
            Read::File,
            Read::Empty,
            Read::Picture("public.jpeg-2000".into()),
            Read::Other("public.vcard".into()),
        ] {
            let said = found.said().expect("a sentence");
            assert!(said.starts_with("the clipboard"), "{said}");
        }
        assert!(
            Read::Picture("public.jpeg-2000".into())
                .said()
                .unwrap()
                .contains("public.jpeg-2000")
        );
        assert!(Read::File.said().unwrap().contains("path"));
        assert_eq!(Read::Png(Vec::new()).said(), None);
    }

    /// The wait asks until the picture is there, and says what it held once the patience is gone.
    #[test]
    fn the_wait_asks_until_the_picture_is_there_and_then_says_what_it_held() {
        let d = dir("wait");
        let tick = std::time::Duration::from_millis(1);
        let late = FakeClipboard::over(vec![
            Ok(Read::Empty),
            Ok(Read::Empty),
            Ok(Read::Empty),
            Ok(Read::Png(png())),
        ]);
        assert_eq!(
            wait_for_within(&late, &d, std::time::Duration::from_millis(600), tick),
            Answer::Picture(png())
        );
        assert_eq!(late.reads(), 4, "three empty reads, then the picture");
        let stubborn = FakeClipboard::one(Ok(Read::Picture("public.jpeg-2000".into())));
        assert_eq!(
            wait_for_within(&stubborn, &d, std::time::Duration::from_millis(50), tick),
            Answer::Nothing(Read::Picture("public.jpeg-2000".into()))
        );
        assert!(stubborn.reads() >= 2, "one read is not a wait");
        // A reader that could not be asked ends the wait at once.
        let broken = FakeClipboard::one(Err("no `osascript` on this box".to_string()));
        assert_eq!(
            wait_for_within(&broken, &d, std::time::Duration::from_secs(10), tick),
            Answer::Refused("no `osascript` on this box".to_string())
        );
        assert_eq!(broken.reads(), 1);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A refusal is not an empty clipboard. `osascript` exits non-zero when the automation permission
    /// is denied, and answering `Ok(None)` to that made the chord do nothing and say nothing: exit 0
    /// is no picture, a failure with a sentence is that sentence, and an empty stderr is no picture.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_refused_clipboard_read_says_why_and_a_silent_one_is_no_picture() {
        use std::os::unix::process::ExitStatusExt;
        let out = |code: i32, stderr: &str| std::process::Output {
            status: std::process::ExitStatus::from_raw(code),
            stdout: Vec::new(),
            stderr: stderr.as_bytes().to_vec(),
        };
        // Exit 0 is the reader answering, whatever it said on stderr.
        assert!(refused(&out(0, "a warning nobody asked for"), "the clipboard").is_none());
        // A failure with a sentence is that sentence, named.
        let said = match refused(
            &out(
                1 << 8,
                "execution error: Not authorized to send Apple events. (-1743)\n",
            ),
            "`osascript` could not read the clipboard as «class PNGf»",
        ) {
            Some(Missing::Other(why)) => why,
            _ => panic!("a refusal that said why is a sentence"),
        };
        assert_eq!(
            said,
            "`osascript` could not read the clipboard as «class PNGf»: execution error: Not \
             authorized to send Apple events. (-1743)"
        );
        // A failure that said nothing has nothing to say.
        assert!(refused(&out(1 << 8, "  \n"), "the clipboard").is_none());
    }
}
