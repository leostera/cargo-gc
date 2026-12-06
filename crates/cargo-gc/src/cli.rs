//! The command line: `cargo gc [OPTIONS] [CARGO_COMMAND [ARGS]...]`.

use std::ffi::OsString;
use std::fmt;
use std::num::NonZeroU64;

use crate::store::Retention;

pub const HELP: &str = "\
Generational garbage collection for Cargo build directories

Usage: cargo gc [OPTIONS] [CARGO_COMMAND [ARGS]...]

Runs a Cargo command, like `cargo gc build --release`, then removes the build artifacts no
recent generation used. A generation is a run that built units never seen before, as after a
dependency, feature, flag or toolchain change. Rebuilding and switching between known
configurations age nothing.

Without a command, collects the current workspace's build directory.

Options:
  -k, --keep <N>         Keep artifacts for N generations after their last use [default: 8]
                         [env: CARGO_GC_KEEP]
      --max-size <SIZE>  Past SIZE per profile directory (like 20G), also remove the oldest
                         generations, never the newest [env: CARGO_GC_MAX_SIZE]
  -u, --unused           Also remove what no command run through cargo gc has used yet, like
                         everything built before it started tracking a directory
  -n, --dry-run          Show what would be removed, and change nothing
  -v, --verbose          List every artifact removed
  -h, --help             Print help
  -V, --version          Print version

Options go before the Cargo command; everything after it is Cargo's.

Cargo config files can set --keep and --max-size too, as gc.keep and gc.max-size: a
project's .cargo/config.toml, or ~/.cargo/config.toml for every project, the nearest first.
The environment overrides config files, and flags override both.
";

/// What to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Parsed {
    Help,
    Version,
    Run(Invocation),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invocation {
    pub options: Options,
    /// The Cargo command and its arguments, or `None` to only collect.
    pub command: Option<Vec<OsString>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Options {
    /// What flags and the environment set; Cargo config files can set the rest.
    pub retention: RetentionSettings,
    /// `--unused`.
    pub drop_unused: bool,
    pub dry_run: bool,
    pub verbose: bool,
}

/// Retention settings from one source, each unset where that source does not set it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RetentionSettings {
    pub keep: Option<NonZeroU64>,
    pub max_bytes: Option<u64>,
}

impl RetentionSettings {
    /// These settings, with `fallback`'s where these are unset.
    pub fn or(self, fallback: Self) -> Self {
        Self { keep: self.keep.or(fallback.keep), max_bytes: self.max_bytes.or(fallback.max_bytes) }
    }

    /// The retention these settings give, with the defaults where they are unset.
    pub fn retention(self, drop_unused: bool) -> Retention {
        let defaults = Retention::default();
        Retention { keep: self.keep.unwrap_or(defaults.keep), max_bytes: self.max_bytes, drop_unused }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageError(String);

impl fmt::Display for UsageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Parses `args`, the program's arguments after its name. Cargo runs `cargo gc ...` as
/// `cargo-gc gc ...`, so a leading `gc` is skipped; so is a second one, as from `cargo gc`
/// with `cargo` aliased to `cargo gc`. `env` reads the environment.
pub fn parse(args: Vec<OsString>, env: impl Fn(&str) -> Option<String>) -> Result<Parsed, UsageError> {
    let mut args = args.into_iter().skip_while(|arg| arg == "gc").peekable();
    let mut retention = settings_from_env(&env)?;
    let mut drop_unused = false;
    let mut dry_run = false;
    let mut verbose = false;

    while let Some(arg) = args.next_if(|arg| arg.as_encoded_bytes().starts_with(b"-")) {
        let Some(arg) = arg.to_str().map(str::to_owned) else {
            return Err(UsageError(format!("unexpected argument {arg:?}")));
        };
        let (flag, inline_value) = match arg.split_once('=') {
            Some((flag, value)) if flag.starts_with("--") => (flag.to_owned(), Some(value.to_owned())),
            Some(_) | None => (arg.clone(), None),
        };
        let mut value = || -> Result<String, UsageError> {
            match inline_value.clone() {
                Some(value) => Ok(value),
                None => args
                    .next()
                    .and_then(|value| value.into_string().ok())
                    .ok_or_else(|| UsageError(format!("{flag} needs a value"))),
            }
        };
        match flag.as_str() {
            "-h" | "--help" => return Ok(Parsed::Help),
            "-V" | "--version" => return Ok(Parsed::Version),
            "-n" | "--dry-run" => dry_run = true,
            "-v" | "--verbose" => verbose = true,
            "-u" | "--unused" => drop_unused = true,
            "-k" | "--keep" => retention.keep = Some(parse_keep(&value()?)?),
            "--max-size" => retention.max_bytes = Some(parse_size(&value()?)?),
            "--" => break,
            _ => {
                return Err(UsageError(format!(
                    "unknown option {arg}; cargo-gc's options go before the Cargo command"
                )));
            }
        }
    }
    let command: Vec<OsString> = args.collect();
    let command = (!command.is_empty()).then_some(command);
    Ok(Parsed::Run(Invocation { options: Options { retention, drop_unused, dry_run, verbose }, command }))
}

fn settings_from_env(env: &impl Fn(&str) -> Option<String>) -> Result<RetentionSettings, UsageError> {
    let mut settings = RetentionSettings::default();
    if let Some(keep) = env("CARGO_GC_KEEP").filter(|value| !value.is_empty()) {
        settings.keep = Some(parse_keep(&keep).map_err(|err| UsageError(format!("CARGO_GC_KEEP: {err}")))?);
    }
    if let Some(size) = env("CARGO_GC_MAX_SIZE").filter(|value| !value.is_empty()) {
        settings.max_bytes = Some(parse_size(&size).map_err(|err| UsageError(format!("CARGO_GC_MAX_SIZE: {err}")))?);
    }
    Ok(settings)
}

pub fn parse_keep(text: &str) -> Result<NonZeroU64, UsageError> {
    text.parse().map_err(|_| UsageError(format!("--keep takes a number of generations, at least 1, not {text:?}")))
}

/// Parses a size like `512M`, `20G`, `1.5GiB` or `1000000`. Units are powers of 1024.
pub fn parse_size(text: &str) -> Result<u64, UsageError> {
    let invalid = || UsageError(format!("not a size: {text:?}; try 512M or 20G"));
    let trimmed = text.trim();
    let digits_end = trimmed.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(trimmed.len());
    let (number, unit) = trimmed.split_at(digits_end);
    let number: f64 = number.parse().map_err(|_| invalid())?;
    let unit = unit.trim().to_ascii_lowercase();
    let unit = unit.strip_suffix('b').unwrap_or(&unit);
    let unit = unit.strip_suffix('i').unwrap_or(unit);
    let multiplier: u64 = match unit {
        "" => 1,
        "k" => 1 << 10,
        "m" => 1 << 20,
        "g" => 1 << 30,
        "t" => 1 << 40,
        _ => return Err(invalid()),
    };
    let bytes = number * multiplier as f64;
    if !bytes.is_finite() || bytes < 0.0 || bytes > u64::MAX as f64 {
        return Err(invalid());
    }
    Ok(bytes as u64)
}

/// The release this is, as `--version` prints it: `0.1`. Releases have no patch versions, so
/// the crate's version is always `<release>.0`, which a test checks.
pub const RELEASE: &str = concat!(env!("CARGO_PKG_VERSION_MAJOR"), ".", env!("CARGO_PKG_VERSION_MINOR"));

#[cfg(test)]
mod tests {
    #[test]
    fn the_release_is_the_crate_version_without_its_patch_zero() {
        assert_eq!(format!("{RELEASE}.0"), env!("CARGO_PKG_VERSION"));
        assert_eq!(env!("CARGO_PKG_VERSION_PRE"), "");
    }

    use super::*;

    fn args(list: &[&str]) -> Vec<OsString> {
        list.iter().map(OsString::from).collect()
    }

    fn no_env(_: &str) -> Option<String> {
        None
    }

    fn run(list: &[&str]) -> Invocation {
        match parse(args(list), no_env).unwrap() {
            Parsed::Run(invocation) => invocation,
            other => panic!("not a run: {other:?}"),
        }
    }

    #[test]
    fn options_come_before_the_cargo_command() {
        let invocation = run(&["gc", "--keep", "3", "-n", "-u", "build", "--release", "-v"]);
        assert_eq!(invocation.options.retention.keep.map(NonZeroU64::get), Some(3));
        assert!(invocation.options.drop_unused);
        assert!(invocation.options.dry_run);
        assert!(!invocation.options.verbose);
        assert_eq!(invocation.command, Some(args(&["build", "--release", "-v"])));
    }

    #[test]
    fn without_a_command_it_only_collects() {
        assert_eq!(run(&["gc"]).command, None);
        assert_eq!(run(&[]).command, None);
        assert_eq!(run(&["gc", "gc", "--max-size=1G"]).options.retention.max_bytes, Some(1 << 30));
    }

    #[test]
    fn a_double_dash_ends_options() {
        assert_eq!(run(&["gc", "--", "--version"]).command, Some(args(&["--version"])));
        assert_eq!(run(&["+nightly", "build"]).command, Some(args(&["+nightly", "build"])));
    }

    #[test]
    fn bad_options_are_rejected() {
        for bad in [&["--release"][..], &["--keep", "0"], &["--keep"], &["-k", "x"], &["--max-size", "lots"]] {
            assert!(parse(args(bad), no_env).is_err(), "{bad:?}");
        }
        assert_eq!(parse(args(&["gc", "-h", "build"]), no_env), Ok(Parsed::Help));
    }

    #[test]
    fn the_environment_sets_defaults_that_flags_override() {
        let env = |key: &str| match key {
            "CARGO_GC_KEEP" => Some("2".to_owned()),
            "CARGO_GC_MAX_SIZE" => Some("10M".to_owned()),
            _ => None,
        };
        let Ok(Parsed::Run(from_env)) = parse(args(&["build"]), env) else { panic!() };
        assert_eq!(from_env.options.retention.keep.map(NonZeroU64::get), Some(2));
        assert_eq!(from_env.options.retention.max_bytes, Some(10 << 20));
        let Ok(Parsed::Run(flagged)) = parse(args(&["-k", "5", "build"]), env) else { panic!() };
        assert_eq!(flagged.options.retention.keep.map(NonZeroU64::get), Some(5));
        assert!(parse(args(&[]), |_| Some("nope".to_owned())).is_err());
        // Neither sets what it does not name, so config files can.
        assert_eq!(run(&["build"]).options.retention, RetentionSettings::default());
    }

    #[test]
    fn set_settings_win_and_defaults_fill_the_rest() {
        let keep = |n: u64| NonZeroU64::new(n);
        let flags = RetentionSettings { keep: keep(2), max_bytes: None };
        let file = RetentionSettings { keep: keep(5), max_bytes: Some(9) };
        assert_eq!(flags.or(file), RetentionSettings { keep: keep(2), max_bytes: Some(9) });
        let retention = RetentionSettings::default().retention(true);
        assert_eq!(retention, Retention { drop_unused: true, ..Retention::default() });
        assert_eq!(file.retention(false).keep.get(), 5);
    }

    #[test]
    fn sizes_use_powers_of_1024() {
        assert_eq!(parse_size("1000"), Ok(1000));
        assert_eq!(parse_size("512M"), Ok(512 << 20));
        assert_eq!(parse_size("20g"), Ok(20 << 30));
        assert_eq!(parse_size("1.5GiB"), Ok(3 << 29));
        assert_eq!(parse_size("2 TB"), Ok(2 << 40));
        assert!(parse_size("-1G").is_err());
        assert!(parse_size("G").is_err());
        assert!(parse_size("1P").is_err());
    }
}
