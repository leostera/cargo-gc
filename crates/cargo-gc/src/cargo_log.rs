//! Cargo's own log, which names every unit a build consults.
//!
//! While planning a build, Cargo checks every unit in the graph, fresh or not, and with
//! [`DIRECTIVE`] in `CARGO_LOG` it logs `fingerprint at: <path>` for each one, to stderr. That
//! is the one signal that covers every unit kind: JSON messages do not name the unit of an
//! uplifted binary, and file access times are not kept on most macOS and Linux mounts.
//!
//! [`LogFilter`] reads that stderr as it streams, collects the fingerprint paths, with the
//! package each line names in its `package_id` field, and passes everything else through
//! byte for byte. A line is held back only while it could still be a
//! log line, which is decided within its first few characters; progress bars and partial
//! lines otherwise pass through as soon as they arrive.
//!
//! This depends on the wording of a debug log line, which Cargo does not promise to keep. If
//! it changes, a run observes no units, and cargo-gc changes nothing.

#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use crate::outdated::PackageVersion;

/// A unit Cargo's log named.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoggedUnit {
    pub fingerprint: PathBuf,
    pub package: Option<LoggedPackage>,
}

/// The package of a logged unit: `<name> v<version>`, then the source in parentheses unless
/// it is crates.io, which for a path package is its directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoggedPackage {
    pub version: PackageVersion,
    pub dir: Option<PathBuf>,
}

/// The `CARGO_LOG` directives that log each unit's fingerprint path, and little else: only
/// events within planning (`prepare_target`), from the fingerprint module. Cargo moved that
/// module from `cargo::core::compiler` to `cargo::compiler` between 1.95 and 1.99, so this
/// names both; a directive for a module a Cargo does not have matches nothing.
pub const DIRECTIVE: &str =
    "cargo::core::compiler::fingerprint[prepare_target]=debug,cargo::compiler::fingerprint[prepare_target]=debug";

/// What the event's message says before the path.
const FINGERPRINT_AT: &[u8] = b"fingerprint at: ";

/// A line is passed through once this much of it arrived without telling whether it is a
/// log line, which takes some 30 bytes, or 300 with colors.
const MAX_UNDECIDED: usize = 4096;

/// Whether log lines reach the terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Echo {
    /// cargo-gc asked for the log, so its lines are removed.
    Strip,
    /// The person set `CARGO_LOG` themselves, so they see every line.
    Keep,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LineState {
    /// At the start of a line, or early enough that it could still be a log line.
    Deciding,
    /// Not a log line: passing through until the line ends.
    Passing,
    /// A log line, or the continuation of one: held until its end, to read it.
    Held(Held),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Held {
    Log,
    Continuation,
}

/// Where the line being read stands in the error a log line goes on with.
///
/// One event spans several lines: when a unit's old fingerprint cannot be read, as for every
/// new unit, Cargo logs `    err: {error:?}`, and anyhow formats that as the message, a
/// blank line, `Caused by:`, the causes, indented by four spaces and numbered when there are
/// several, and maybe a blank line and a `Stack backtrace:`. Each step says which line may
/// come next; any other line ends the error. Cargo's own lines can also start with four
/// spaces, so the single unnumbered cause is exactly one line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ErrorChain {
    /// Not within an error.
    Outside,
    Blank,
    CausedBy,
    FirstCause,
    AfterOneCause,
    NumberedCauses,
    /// A blank line after the causes, swallowed unless `Stack backtrace:` follows it.
    BacktraceHeader,
    Backtrace,
}

pub struct LogFilter {
    echo: Echo,
    state: LineState,
    chain: ErrorChain,
    line: Vec<u8>,
    units: Vec<LoggedUnit>,
}

impl LogFilter {
    pub fn new(echo: Echo) -> Self {
        Self { echo, state: LineState::Deciding, chain: ErrorChain::Outside, line: Vec::new(), units: Vec::new() }
    }

    /// Reads `chunk` of stderr, appending what should reach the terminal to `out`.
    pub fn feed(&mut self, chunk: &[u8], out: &mut Vec<u8>) {
        if self.echo == Echo::Keep {
            out.extend_from_slice(chunk);
        }
        for &byte in chunk {
            self.feed_byte(byte, out);
        }
    }

    fn feed_byte(&mut self, byte: u8, out: &mut Vec<u8>) {
        let ends_line = byte == b'\n' || byte == b'\r';
        match self.state {
            LineState::Passing => {
                self.emit(&[byte], out);
                if ends_line {
                    self.state = LineState::Deciding;
                }
            }
            LineState::Deciding => {
                self.line.push(byte);
                match self.classify_line() {
                    Kind::Undecided if ends_line || self.line.len() > MAX_UNDECIDED => self.pass_line(byte, out),
                    Kind::Undecided => {}
                    Kind::Other => self.pass_line(byte, out),
                    Kind::Held(held) if byte == b'\n' => self.end_held_line(held, out),
                    Kind::Held(held) => self.state = LineState::Held(held),
                }
            }
            LineState::Held(held) => {
                self.line.push(byte);
                if byte == b'\n' {
                    self.end_held_line(held, out);
                } else if byte == b'\r' && held == Held::Log && !is_fingerprint_log(&self.line) {
                    self.pass_line(byte, out);
                }
            }
        }
    }

    /// What the line read so far is: a log line, the next line of an error, or neither.
    fn classify_line(&self) -> Kind {
        match (classify_prefix(&self.line), continues(self.chain, &self.line)) {
            (Prefix::Log, _) => Kind::Held(Held::Log),
            (_, Prefix::Log) => Kind::Held(Held::Continuation),
            (Prefix::NotLog, Prefix::NotLog) => Kind::Other,
            _ => Kind::Undecided,
        }
    }

    /// The line is not cargo-gc's: it passes through, and ends any error.
    fn pass_line(&mut self, byte: u8, out: &mut Vec<u8>) {
        self.end_chain(out);
        let line = std::mem::take(&mut self.line);
        self.emit(&line, out);
        let ends_line = byte == b'\n' || byte == b'\r';
        self.state = if ends_line { LineState::Deciding } else { LineState::Passing };
    }

    fn end_held_line(&mut self, held: Held, out: &mut Vec<u8>) {
        match held {
            Held::Log => {
                self.end_chain(out);
                if is_fingerprint_log(&self.line) {
                    if let Some(unit) = logged_unit(&self.line) {
                        self.units.push(unit);
                    }
                    if starts_error(&self.line) {
                        self.chain = ErrorChain::Blank;
                    }
                } else {
                    self.emit(&self.line, out);
                }
            }
            Held::Continuation => self.chain = next_in_chain(self.chain, &self.line),
        }
        self.line.clear();
        self.state = LineState::Deciding;
    }

    /// Ends an error. A blank line swallowed in case `Caused by:` or a backtrace followed
    /// belonged to stderr, not the error chain.
    fn end_chain(&mut self, out: &mut Vec<u8>) {
        if matches!(self.chain, ErrorChain::CausedBy | ErrorChain::BacktraceHeader) {
            self.emit(b"\n", out);
        }
        self.chain = ErrorChain::Outside;
    }

    /// Ends the stream: a line still held is passed through, or read if it is a log line.
    pub fn finish(&mut self, out: &mut Vec<u8>) {
        match self.state {
            LineState::Held(held) => self.end_held_line(held, out),
            LineState::Deciding | LineState::Passing => {
                self.end_chain(out);
                let line = std::mem::take(&mut self.line);
                self.emit(&line, out);
            }
        }
        self.end_chain(out);
    }

    /// Every unit read so far, in the order Cargo logged them.
    pub fn units(&self) -> &[LoggedUnit] {
        &self.units
    }

    fn emit(&self, bytes: &[u8], out: &mut Vec<u8>) {
        if self.echo == Echo::Strip {
            out.extend_from_slice(bytes);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Held(Held),
    Other,
    Undecided,
}

/// Whether a complete log line came from one of the Cargo fingerprint modules cargo-gc asked for.
fn is_fingerprint_log(line: &[u8]) -> bool {
    without_ansi(line).is_some_and(|visible| {
        find(&visible, b"cargo::compiler::fingerprint:").is_some()
            || find(&visible, b"cargo::core::compiler::fingerprint:").is_some()
    })
}

/// Whether a complete log line is the `err:` event, which goes on with an error.
fn starts_error(line: &[u8]) -> bool {
    without_ansi(line).is_some_and(|visible| find(&visible, b"fingerprint:     err: ").is_some())
}

/// Whether the start of `line` is the next line of the error, as [`Prefix::Log`].
fn continues(chain: ErrorChain, line: &[u8]) -> Prefix {
    match chain {
        ErrorChain::Outside => Prefix::NotLog,
        ErrorChain::Blank => exactly(line, b"\n"),
        ErrorChain::CausedBy => exactly(line, b"Caused by:\n"),
        ErrorChain::FirstCause => indented_text(line),
        ErrorChain::AfterOneCause => exactly(line, b"\n"),
        ErrorChain::NumberedCauses => either(exactly(line, b"\n"), numbered_cause(line)),
        ErrorChain::BacktraceHeader => exactly(line, b"Stack backtrace:\n"),
        ErrorChain::Backtrace => backtrace_line(line),
    }
}

/// The step after a complete continuation `line`.
fn next_in_chain(chain: ErrorChain, line: &[u8]) -> ErrorChain {
    let blank = line == b"\n";
    match chain {
        ErrorChain::Blank => ErrorChain::CausedBy,
        ErrorChain::CausedBy => ErrorChain::FirstCause,
        ErrorChain::FirstCause if numbered_cause(line) == Prefix::Log => ErrorChain::NumberedCauses,
        ErrorChain::FirstCause => ErrorChain::AfterOneCause,
        ErrorChain::AfterOneCause | ErrorChain::NumberedCauses if blank => ErrorChain::BacktraceHeader,
        ErrorChain::NumberedCauses => ErrorChain::NumberedCauses,
        ErrorChain::BacktraceHeader | ErrorChain::Backtrace => ErrorChain::Backtrace,
        ErrorChain::AfterOneCause | ErrorChain::Outside => ErrorChain::Outside,
    }
}

fn either(a: Prefix, b: Prefix) -> Prefix {
    match (a, b) {
        (Prefix::Log, _) | (_, Prefix::Log) => Prefix::Log,
        (Prefix::NotLog, Prefix::NotLog) => Prefix::NotLog,
        _ => Prefix::Undecided,
    }
}

/// Whether `line` is exactly `expected`, as far as it arrived.
fn exactly(line: &[u8], expected: &[u8]) -> Prefix {
    if line == expected {
        Prefix::Log
    } else if expected.starts_with(line) {
        Prefix::Undecided
    } else {
        Prefix::NotLog
    }
}

/// Four spaces, then text: `    No such file or directory (os error 2)`.
fn indented_text(line: &[u8]) -> Prefix {
    let mut rest = line;
    match take_run(&mut rest, |b| b == b' ', 4) {
        Run::Incomplete => Prefix::Undecided,
        Run::Mismatch => Prefix::NotLog,
        Run::Matched if line.len() - rest.len() == 4 && rest[0] != b'\n' => Prefix::Log,
        Run::Matched => Prefix::NotLog,
    }
}

/// A numbered cause, which anyhow writes as `{n:>5}: `: `    0: failed to read ...`.
fn numbered_cause(line: &[u8]) -> Prefix {
    let mut rest = line;
    match take_runs(&mut rest, &[(|b| b == b' ', 1), (|b| b.is_ascii_digit(), 1)]) {
        Prefix::Log => {}
        decided @ (Prefix::Undecided | Prefix::NotLog) => return decided,
    }
    if line.len() - rest.len() != 5 {
        return Prefix::NotLog;
    }
    exactly_prefix(rest, b": ")
}

/// `   0: std::backtrace::...` or `             at /rustc/...`.
fn backtrace_line(line: &[u8]) -> Prefix {
    let mut rest = line;
    match take_run(&mut rest, |b| b == b' ', 1) {
        Run::Incomplete => return Prefix::Undecided,
        Run::Mismatch => return Prefix::NotLog,
        Run::Matched => {}
    }
    let frame = {
        let mut frame = rest;
        match take_run(&mut frame, |b| b.is_ascii_digit(), 1) {
            Run::Incomplete => Prefix::Undecided,
            Run::Mismatch => Prefix::NotLog,
            Run::Matched => exactly_prefix(frame, b": "),
        }
    };
    either(frame, exactly_prefix(rest, b"at "))
}

/// Whether `rest` starts with `expected`, as far as it arrived.
fn exactly_prefix(rest: &[u8], expected: &[u8]) -> Prefix {
    if rest.starts_with(expected) {
        Prefix::Log
    } else if expected.starts_with(rest) {
        Prefix::Undecided
    } else {
        Prefix::NotLog
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Prefix {
    Log,
    NotLog,
    Undecided,
}

/// Whether the start of a line is the start of a log line: `<uptime>s <LEVEL> `, as in
/// `   0.022458584s DEBUG `, with or without ANSI colors.
fn classify_prefix(line: &[u8]) -> Prefix {
    let Some(visible) = without_ansi(line) else { return Prefix::Undecided };
    let mut rest = visible.as_slice();
    let uptime: [Step; 5] = [
        (|b| b == b' ', 0),
        (|b| b.is_ascii_digit(), 1),
        (|b| b == b'.', 1),
        (|b| b.is_ascii_digit(), 1),
        (|b| b == b's', 1),
    ];
    match take_runs(&mut rest, &uptime) {
        Prefix::Log => {}
        decided @ (Prefix::Undecided | Prefix::NotLog) => return decided,
    }
    let after_seconds = rest;
    let spaces = after_seconds.iter().take_while(|b| **b == b' ').count();
    if spaces == 0 {
        return Prefix::NotLog;
    }
    let after_spaces = &after_seconds[spaces..];
    let level_len = after_spaces.iter().take_while(|b| b.is_ascii_uppercase()).count();
    let (level, after_level) = after_spaces.split_at(level_len);
    const LEVELS: [&[u8]; 5] = [b"TRACE", b"DEBUG", b"INFO", b"WARN", b"ERROR"];
    if !LEVELS.iter().any(|known| known.starts_with(level)) {
        return Prefix::NotLog;
    }
    match after_level.first() {
        None => Prefix::Undecided,
        Some(b' ') if LEVELS.contains(&level) => Prefix::Log,
        Some(_) => Prefix::NotLog,
    }
}

#[derive(PartialEq, Eq)]
enum Run {
    Matched,
    /// The line ended within the run: more of it may still arrive.
    Incomplete,
    Mismatch,
}

/// A run of bytes that a predicate holds for, at least so many of them.
type Step = (fn(u8) -> bool, usize);

/// Takes each step's run from the front of `rest`, in order: [`Prefix::Log`] when every step
/// matched.
fn take_runs(rest: &mut &[u8], steps: &[Step]) -> Prefix {
    for &(accept, at_least) in steps {
        match take_run(rest, accept, at_least) {
            Run::Incomplete => return Prefix::Undecided,
            Run::Mismatch => return Prefix::NotLog,
            Run::Matched => {}
        }
    }
    Prefix::Log
}

/// Takes the bytes `accept` holds for from the front of `rest`: at least `at_least` of them.
fn take_run(rest: &mut &[u8], accept: fn(u8) -> bool, at_least: usize) -> Run {
    let count = rest.iter().take_while(|b| accept(**b)).count();
    *rest = &rest[count..];
    if rest.is_empty() {
        Run::Incomplete
    } else if count < at_least {
        Run::Mismatch
    } else {
        Run::Matched
    }
}

/// The text of `line` without ANSI escape sequences, or `None` if it ends inside one.
fn without_ansi(line: &[u8]) -> Option<Vec<u8>> {
    const ESC: u8 = 0x1b;
    let mut visible = Vec::with_capacity(line.len());
    let mut bytes = line.iter().copied();
    while let Some(byte) = bytes.next() {
        if byte != ESC {
            visible.push(byte);
            continue;
        }
        // A CSI sequence ends with a byte in 0x40..=0x7e; other escapes are two bytes.
        if bytes.next()? == b'[' {
            while !(0x40..=0x7e).contains(&bytes.next()?) {}
        }
    }
    Some(visible)
}

/// The unit a complete log line names, if it is that event.
fn logged_unit(line: &[u8]) -> Option<LoggedUnit> {
    let visible = without_ansi(line)?;
    let start = find(&visible, FINGERPRINT_AT)? + FINGERPRINT_AT.len();
    let path = visible[start..].trim_ascii_end();
    if path.is_empty() {
        return None;
    }
    Some(LoggedUnit { fingerprint: path_from_bytes(path), package: logged_package(&visible[..start]) })
}

/// The span's `package_id` field: `package_id=<name> v<version>[ (<source>)]`, ended by the
/// next field, ` target="`, or the span's end.
fn logged_package(span: &[u8]) -> Option<LoggedPackage> {
    const FIELD: &[u8] = b"package_id=";
    let rest = &span[find(span, FIELD)? + FIELD.len()..];
    let end = find(rest, b" target=\"").or_else(|| find(rest, b"}:"))?;
    let id = std::str::from_utf8(&rest[..end]).ok()?;
    let (name, rest) = id.split_once(" v")?;
    let (version, source) = match rest.split_once(' ') {
        Some((version, source)) => (version, Some(source)),
        None => (rest, None),
    };
    if name.is_empty() || version.is_empty() || name.contains(char::is_whitespace) {
        return None;
    }
    let dir = source
        .and_then(|source| source.strip_prefix('(')?.strip_suffix(')'))
        .map(Path::new)
        .filter(|dir| dir.is_absolute())
        .map(Path::to_path_buf);
    Some(LoggedPackage { version: PackageVersion { name: name.to_owned(), version: version.to_owned() }, dir })
}

/// A path as Cargo printed it: raw bytes on Unix, where paths are bytes; text on Windows,
/// where Cargo prints them as UTF-8.
#[cfg(unix)]
fn path_from_bytes(bytes: &[u8]) -> PathBuf {
    PathBuf::from(std::ffi::OsStr::from_bytes(bytes))
}

#[cfg(not(unix))]
fn path_from_bytes(bytes: &[u8]) -> PathBuf {
    PathBuf::from(String::from_utf8_lossy(bytes).into_owned())
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|window| window == needle)
}

#[cfg(test)]
mod tests {
    use super::*;
    use quickcheck::{QuickCheck, TestResult};

    const PLAIN: &str = "   0.022028000s DEBUG prepare_target{force=false package_id=cr-probe v0.1.0 (/private/tmp/cr-probe) target=\"cr-probe\"}: cargo::compiler::fingerprint: fingerprint at: /private/tmp/cr-probe/target/debug/build/cr-probe/79e076832f50e6da/fingerprint/bin-cr-probe\n";
    const COLORED: &str = "\x1b[2m   0.022028000s\x1b[0m \x1b[34mDEBUG\x1b[0m \x1b[1mprepare_target\x1b[0m\x1b[1m{\x1b[0m\x1b[3mforce\x1b[0m\x1b[2m=\x1b[0mfalse\x1b[1m}\x1b[0m\x1b[2m:\x1b[0m \x1b[2mcargo::compiler::fingerprint\x1b[0m\x1b[2m:\x1b[0m fingerprint at: /t/debug/build/serde/855cbe78cdaa3efc/fingerprint/lib-serde\n";
    const INFO: &str = "   0.022458584s  INFO prepare_target{force=false}:calculate: cargo::compiler::fingerprint: stale: changed \"/private/tmp/cr-probe/src/main.rs\"\n";
    const ERR: &str = "   0.022972583s  INFO prepare_target{force=false}: cargo::compiler::fingerprint:     err: failed to read `/t/debug/build/app/79e076832f50e6da/fingerprint/bin-app`\n\nCaused by:\n    No such file or directory (os error 2)\n";
    const CARGO_OUTPUT: &str = "\x1b[1m\x1b[92m   Compiling\x1b[0m cr-probe v0.1.0 (/private/tmp/cr-probe)\n\x1b[1m\x1b[96m    Building\x1b[0m [=====>  ] 17/18: cr-probe(bin)   \r\x1b[K\x1b[1m\x1b[33mwarning\x1b[0m: unused\n7 | serde = { version = \"1\" }\n  12.5 is a number\n   0.5s left\n    Finished `dev` profile in 0.48s";

    fn filter_chunks(echo: Echo, chunks: &[&[u8]]) -> (Vec<u8>, Vec<PathBuf>) {
        let mut filter = LogFilter::new(echo);
        let mut out = Vec::new();
        for chunk in chunks {
            filter.feed(chunk, &mut out);
        }
        filter.finish(&mut out);
        (out, filter.units().iter().map(|unit| unit.fingerprint.clone()).collect())
    }

    #[test]
    fn log_lines_name_the_package_and_a_path_package_its_directory() {
        let mut filter = LogFilter::new(Echo::Strip);
        let registry = PLAIN.replace("cr-probe v0.1.0 (/private/tmp/cr-probe)", "itoa v1.0.19");
        let git = PLAIN
            .replace("cr-probe v0.1.0 (/private/tmp/cr-probe)", "gix v0.70.0 (https://github.com/x/gix?rev=1#abc)");
        let colored = "\x1b[2m   0.022028000s\x1b[0m \x1b[34mDEBUG\x1b[0m \x1b[1mprepare_target\x1b[0m\x1b[1m{\x1b[0m\x1b[3mforce\x1b[0m\x1b[2m=\x1b[0mfalse \x1b[3mpackage_id\x1b[0m\x1b[2m=\x1b[0mserde v1.0.228 \x1b[3mtarget\x1b[0m\x1b[2m=\x1b[0m\"serde\"\x1b[1m}\x1b[0m\x1b[2m:\x1b[0m cargo::compiler::fingerprint: fingerprint at: /t/debug/build/serde/855cbe78cdaa3efc/fingerprint/lib-serde\n";
        let mut out = Vec::new();
        for line in [PLAIN, &registry, &git, COLORED, colored] {
            filter.feed(line.as_bytes(), &mut out);
        }
        filter.finish(&mut out);
        let packages: Vec<Option<(String, String, Option<PathBuf>)>> = filter
            .units()
            .iter()
            .map(|unit| unit.package.clone().map(|p| (p.version.name, p.version.version, p.dir)))
            .collect();
        let some =
            |name: &str, version: &str, dir: Option<&str>| Some((name.into(), version.into(), dir.map(PathBuf::from)));
        // Cargo prints a path package's directory as an absolute path of the platform.
        let probe = if cfg!(windows) { None } else { Some("/private/tmp/cr-probe") };
        assert_eq!(
            packages,
            [
                some("cr-probe", "0.1.0", probe),
                some("itoa", "1.0.19", None),
                some("gix", "0.70.0", None),
                None,
                some("serde", "1.0.228", None),
            ]
        );
    }

    fn filter_all(echo: Echo, input: &str) -> (Vec<u8>, Vec<PathBuf>) {
        filter_chunks(echo, &[input.as_bytes()])
    }

    #[test]
    fn log_lines_are_read_and_removed() {
        let input = format!("{PLAIN}{INFO}{COLORED}{CARGO_OUTPUT}");
        let (out, fingerprints) = filter_all(Echo::Strip, &input);
        assert_eq!(String::from_utf8(out).unwrap(), CARGO_OUTPUT);
        assert_eq!(
            fingerprints,
            vec![
                PathBuf::from(
                    "/private/tmp/cr-probe/target/debug/build/cr-probe/79e076832f50e6da/fingerprint/bin-cr-probe"
                ),
                PathBuf::from("/t/debug/build/serde/855cbe78cdaa3efc/fingerprint/lib-serde"),
            ]
        );
    }

    #[test]
    fn log_lines_are_kept_when_the_person_asked_for_them() {
        let input = format!("{PLAIN}{CARGO_OUTPUT}");
        let (out, fingerprints) = filter_all(Echo::Keep, &input);
        assert_eq!(String::from_utf8(out).unwrap(), input);
        assert_eq!(fingerprints.len(), 1);
    }

    #[test]
    fn blank_line_after_cause_free_error_log_passes_through() {
        let err_only = "   0.022972583s  INFO prepare_target{force=false}: cargo::compiler::fingerprint:     err: fingerprint is stale\n";
        let user = "\n   Compiling app v0.1.0 (/work/app)\n";
        let input = format!("{err_only}{user}");

        let (whole_out, _) = filter_all(Echo::Strip, &input);
        assert_eq!(String::from_utf8(whole_out).unwrap(), user);

        let one_byte: Vec<&[u8]> = input.as_bytes().chunks(1).collect();
        let (chunked_out, _) = filter_chunks(Echo::Strip, &one_byte);
        assert_eq!(String::from_utf8(chunked_out).unwrap(), user);
    }

    #[test]
    fn carriage_return_in_non_cargo_log_line_flushes_immediately_and_survives_following_cargo_log() {
        let progress = "   0.500s INFO downloading 50%\r";
        let mut filter = LogFilter::new(Echo::Strip);
        let mut out = Vec::new();
        filter.feed(progress.as_bytes(), &mut out);
        assert_eq!(
            String::from_utf8(out.clone()).unwrap(),
            progress,
            "non-Cargo \\r progress line must flush immediately without waiting for \\n"
        );

        // A Cargo fingerprint log arriving right after `\r` must still be stripped and parsed
        // without swallowing the user's progress line.
        filter.feed(PLAIN.as_bytes(), &mut out);
        filter.finish(&mut out);
        assert_eq!(String::from_utf8(out).unwrap(), progress);
        assert_eq!(filter.units().len(), 1);

        // And a CRLF-terminated Cargo fingerprint log must still be stripped completely with no
        // stray `\n`.
        let crlf_plain = format!("{}\r\n", PLAIN.trim_end_matches('\n'));
        let (crlf_out, crlf_units) = filter_all(Echo::Strip, &crlf_plain);
        assert!(crlf_out.is_empty(), "CRLF Cargo log leaked {:?}", String::from_utf8_lossy(&crlf_out));
        assert_eq!(crlf_units.len(), 1);
    }

    #[test]
    fn non_cargo_tracing_uptime_logs_pass_through_unchanged() {
        let user_plain = "   0.145231000s  INFO my_app::server: listening on 127.0.0.1:8080\n";
        let user_colored = "\x1b[2m   1.234567890s\x1b[0m \x1b[31mERROR\x1b[0m \x1b[2mmy_app::db\x1b[0m\x1b[2m:\x1b[0m connection refused\n";
        let user_no_newline = "   2.000000000s ERROR my_app: fatal";
        let input = format!("{PLAIN}{user_plain}{ERR}{user_colored}{INFO}{user_no_newline}");
        let expected = format!("{user_plain}{user_colored}{user_no_newline}");

        let (whole_out, whole_units) = filter_all(Echo::Strip, &input);
        assert_eq!(String::from_utf8(whole_out).unwrap(), expected);
        assert_eq!(whole_units.len(), 1);

        let one_byte_chunks: Vec<&[u8]> = input.as_bytes().chunks(1).collect();
        let (chunked_out, chunked_units) = filter_chunks(Echo::Strip, &one_byte_chunks);
        assert_eq!(String::from_utf8(chunked_out).unwrap(), expected);
        assert_eq!(chunked_units, whole_units);
    }

    #[test]
    fn lines_that_only_start_like_a_log_line_pass_through() {
        for line in ["   0.5s left\n", "  1.0s\n", "1.0s DEBUGGER here\n", "1.0s DEBUG", "12 | x\n", "0.\n"] {
            let (out, fingerprints) = filter_all(Echo::Strip, line);
            assert_eq!(String::from_utf8(out).unwrap(), line);
            assert!(fingerprints.is_empty());
        }
    }

    #[test]
    fn errors_a_log_line_goes_on_with_are_removed_too() {
        let numbered = ERR.replace(
            "    No such file or directory (os error 2)\n",
            "    0: failed to read\n    1: No such file\n   10: deeper\n",
        );
        let backtrace = format!(
            "{ERR}\nStack backtrace:\n   0: std::backtrace::capture\n             at /rustc/x/backtrace.rs:331:13\n  12: main\n"
        );
        for chain in [ERR.to_owned(), numbered, backtrace] {
            let mut nexts = vec!["    Checking app v0.1.0 (/t)\n", "   Compiling app\n", "\n   Compiling app\n"];
            // After numbered causes or frames, a numbered line is one more of them.
            if chain == ERR {
                nexts.push("    0: not ours\n");
            }
            for next in nexts {
                let (out, _) = filter_all(Echo::Strip, &format!("{PLAIN}{chain}{next}{PLAIN}"));
                assert_eq!(String::from_utf8(out).unwrap(), next, "{chain:?} then {next:?}");
            }
        }
    }

    #[test]
    fn error_lines_without_their_log_line_pass_through() {
        let text = "\nCaused by:\n    No such file or directory (os error 2)\n";
        let (out, _) = filter_all(Echo::Strip, &format!("{PLAIN}{text}"));
        assert_eq!(String::from_utf8(out).unwrap(), text);
    }

    #[test]
    fn a_progress_bar_passes_through_before_its_line_ends() {
        let mut filter = LogFilter::new(Echo::Strip);
        let mut out = Vec::new();
        filter.feed(b"\x1b[1m\x1b[96m    Building\x1b[0m [==>   ] 3/18", &mut out);
        assert_eq!(out, b"\x1b[1m\x1b[96m    Building\x1b[0m [==>   ] 3/18");
    }

    /// However stderr is split into reads, the output and the paths are the same, and
    /// everything that is not a log line passes through unchanged.
    #[test]
    fn any_chunking_gives_the_same_result() {
        fn property(cuts: Vec<usize>, extra: Vec<u8>) -> TestResult {
            let non_log = String::from_utf8_lossy(&extra).replace(['\n', '\r'], " ");
            let input = format!("{PLAIN}{ERR}{CARGO_OUTPUT}\n{COLORED}{non_log}\n{INFO}");
            let bytes = input.as_bytes();
            let mut cuts: Vec<usize> = cuts.into_iter().map(|c| c % (bytes.len() + 1)).collect();
            cuts.sort();
            let mut chunks = Vec::new();
            let mut start = 0;
            for cut in cuts.into_iter().chain([bytes.len()]) {
                chunks.push(&bytes[start..cut]);
                start = cut;
            }
            let whole = filter_chunks(Echo::Strip, &[bytes]);
            let split = filter_chunks(Echo::Strip, &chunks);
            let expected = format!("{CARGO_OUTPUT}\n{non_log}\n");
            let passes_non_log =
                non_log.trim_start().starts_with(|c: char| c.is_ascii_digit()) || whole.0 == expected.as_bytes();
            TestResult::from_bool(whole == split && whole.1.len() == 2 && passes_non_log)
        }
        QuickCheck::new().tests(2000).quickcheck(property as fn(Vec<usize>, Vec<u8>) -> TestResult);
    }
}
