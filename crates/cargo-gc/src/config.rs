//! Settings in Cargo's config files, `gc.keep` and `gc.max-size`:
//!
//! ```toml
//! # .cargo/config.toml in a project, or ~/.cargo/config.toml for every project
//! [gc]
//! keep = 4
//! max-size = "20G"
//! ```
//!
//! The files are the ones Cargo reads, in its order: `.cargo/config.toml`, or the older
//! `.cargo/config`, in the current directory and in each directory above it, then
//! `$CARGO_HOME/config.toml`. A nearer file wins, setting by setting. Cargo ignores both keys;
//! its own collection of `~/.cargo`, on nightly, reads the `gc.auto` table, which is Cargo's.

use std::fs;
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};

use crate::cli::{RetentionSettings, parse_size};

/// What the config files set.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Found {
    pub settings: RetentionSettings,
    /// Keys in `gc` that cargo-gc does not know, like a misspelled `gc.max_size`, with the
    /// file each is in.
    pub unknown: Vec<String>,
}

/// What one config file's `gc` table sets.
#[derive(Debug, Default, PartialEq, Eq)]
struct GcTable {
    settings: RetentionSettings,
    /// Keys in it that cargo-gc does not know, as `gc.<key>`.
    unknown: Vec<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    /// A file could not be read, or is not TOML. Cargo reports it too.
    Unreadable(String),
    /// A `gc` setting has a value cargo-gc cannot use.
    Invalid(String),
}

/// The config files Cargo reads when run in `cwd`, nearest first.
pub fn files(cwd: &Path, cargo_home: Option<&Path>) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = cwd.ancestors().map(|dir| dir.join(".cargo")).collect();
    dirs.extend(cargo_home.map(Path::to_path_buf));
    let mut seen = Vec::new();
    let mut files = Vec::new();
    for dir in dirs {
        // Cargo reads the file without the extension when there are both.
        let Some(file) = [dir.join("config"), dir.join("config.toml")].into_iter().find(|file| file.is_file()) else {
            continue;
        };
        // `$CARGO_HOME` is usually `~/.cargo`, already read if `cwd` is under the home directory.
        let identity = fs::canonicalize(&file).unwrap_or_else(|_| file.clone());
        if !seen.contains(&identity) {
            seen.push(identity);
            files.push(file);
        }
    }
    files
}

/// Where Cargo keeps its home: `$CARGO_HOME`, relative to `cwd` if it is relative, or
/// `~/.cargo`.
pub fn cargo_home(cwd: &Path, cargo_home: Option<PathBuf>, home_dir: Option<PathBuf>) -> Option<PathBuf> {
    match cargo_home.filter(|dir| !dir.as_os_str().is_empty()) {
        Some(dir) => Some(cwd.join(dir)),
        None => home_dir.map(|home| home.join(".cargo")),
    }
}

/// The settings `files` hold, nearest first, each from the nearest file that sets it.
pub fn read(files: &[PathBuf]) -> Result<Found, Error> {
    let mut found = Found::default();
    for file in files {
        let text = fs::read_to_string(file).map_err(|err| Error::Unreadable(format!("{}: {err}", file.display())))?;
        let table = parse(&text).map_err(|err| match err {
            Error::Unreadable(message) => Error::Unreadable(format!("{}: {message}", file.display())),
            Error::Invalid(message) => Error::Invalid(format!("{}: {message}", file.display())),
        })?;
        found.settings = found.settings.or(table.settings);
        found.unknown.extend(table.unknown.into_iter().map(|key| format!("{key} in {}", file.display())));
    }
    Ok(found)
}

/// The `gc` settings in one config file, and the `gc` keys it has that cargo-gc does not know.
fn parse(text: &str) -> Result<GcTable, Error> {
    let table: toml::Table = text.parse().map_err(|err: toml::de::Error| Error::Unreadable(err.to_string()))?;
    let Some(gc) = table.get("gc") else { return Ok(GcTable::default()) };
    let Some(gc) = gc.as_table() else { return Err(Error::Invalid("gc is a table, like [gc]".to_owned())) };
    let mut settings = RetentionSettings::default();
    let mut unknown = Vec::new();
    for (key, value) in gc {
        match key.as_str() {
            "keep" => settings.keep = Some(keep(value)?),
            "max-size" => settings.max_bytes = Some(max_size(value)?),
            "auto" => {}
            _ => unknown.push(format!("gc.{key}")),
        }
    }
    Ok(GcTable { settings, unknown })
}

fn keep(value: &toml::Value) -> Result<NonZeroU64, Error> {
    value.as_integer().and_then(|n| u64::try_from(n).ok()).and_then(NonZeroU64::new).ok_or_else(|| {
        Error::Invalid(format!("gc.keep takes a number of generations, at least 1, not {}", shown(value)))
    })
}

fn max_size(value: &toml::Value) -> Result<u64, Error> {
    match value {
        toml::Value::String(text) => parse_size(text).map_err(|err| Error::Invalid(format!("gc.max-size: {err}"))),
        toml::Value::Integer(bytes) => u64::try_from(*bytes)
            .map_err(|_| Error::Invalid(format!("gc.max-size takes a size, like \"20G\", not {bytes}"))),
        toml::Value::Float(_)
        | toml::Value::Boolean(_)
        | toml::Value::Datetime(_)
        | toml::Value::Array(_)
        | toml::Value::Table(_) => {
            Err(Error::Invalid(format!("gc.max-size takes a size, like \"20G\", not {}", shown(value))))
        }
    }
}

/// A value as an error message shows it: numbers and text as written, others by their type.
fn shown(value: &toml::Value) -> String {
    match value {
        toml::Value::Integer(n) => n.to_string(),
        toml::Value::String(text) => format!("{text:?}"),
        other @ (toml::Value::Float(_)
        | toml::Value::Boolean(_)
        | toml::Value::Datetime(_)
        | toml::Value::Array(_)
        | toml::Value::Table(_)) => format!(
            "a{} {}",
            if other.type_str().starts_with(['a', 'e', 'i', 'o', 'u']) { "n" } else { "" },
            other.type_str()
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn settings(keep: Option<u64>, max_bytes: Option<u64>) -> RetentionSettings {
        RetentionSettings { keep: keep.and_then(NonZeroU64::new), max_bytes }
    }

    #[test]
    fn cargo_reads_the_files_above_the_current_directory_then_its_home() {
        let root = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(root.path()).unwrap();
        let project = root.join("project");
        let member = project.join("crates/member");
        fs::create_dir_all(&member).unwrap();
        write(&root.join(".cargo/config.toml"), "");
        write(&project.join(".cargo/config.toml"), "");
        let home = root.join("home/.cargo");
        write(&home.join("config.toml"), "");
        assert_eq!(
            files(&member, Some(&home)),
            [project.join(".cargo/config.toml"), root.join(".cargo/config.toml"), home.join("config.toml")]
        );
        // Without the extension, it is the one Cargo reads.
        write(&project.join(".cargo/config"), "");
        assert_eq!(files(&member, None)[0], project.join(".cargo/config"));
        // A home that is also above the current directory is read once, where it is.
        assert_eq!(files(&member, Some(&root.join(".cargo"))).len(), 2);
    }

    #[test]
    fn the_nearest_file_sets_each_setting() {
        let dir = tempfile::tempdir().unwrap();
        let near = dir.path().join("near.toml");
        let far = dir.path().join("far.toml");
        write(&near, "[gc]\nkeep = 2\n");
        write(&far, "gc.keep = 9\ngc.max-size = \"1G\"\n");
        let found = read(&[near, far]).unwrap();
        assert_eq!(found.settings, settings(Some(2), Some(1 << 30)));
        assert!(found.unknown.is_empty());
    }

    #[test]
    fn sizes_are_text_or_bytes_and_cargo_keeps_its_auto_table() {
        let parsed = |text: &str| parse(text).map(|table| table.settings);
        assert_eq!(parsed("[gc]\nmax-size = \"2GiB\"\n"), Ok(settings(None, Some(2 << 30))));
        assert_eq!(parsed("[gc]\nmax-size = 4096\n"), Ok(settings(None, Some(4096))));
        assert_eq!(
            parse("[gc.auto]\nfrequency = \"1 day\"\n[build]\njobs = 4\n"),
            Ok(GcTable { settings: settings(None, None), unknown: Vec::new() })
        );
        assert_eq!(parse("[gc]\nmax_size = \"2G\"\n").unwrap().unknown, ["gc.max_size"]);
    }

    #[test]
    fn values_cargo_gc_cannot_use_are_errors() {
        for text in [
            "[gc]\nkeep = 0\n",
            "[gc]\nkeep = -1\n",
            "[gc]\nkeep = \"4\"\n",
            "[gc]\nmax-size = \"lots\"\n",
            "[gc]\nmax-size = -5\n",
            "gc = 3\n",
        ] {
            assert!(matches!(parse(text), Err(Error::Invalid(_))), "{text}");
        }
        assert!(matches!(parse("[gc\n"), Err(Error::Unreadable(_))));
    }

    #[test]
    fn errors_name_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("config.toml");
        write(&file, "[gc]\nkeep = 0\n");
        let Err(Error::Invalid(message)) = read(std::slice::from_ref(&file)) else { panic!() };
        assert!(message.starts_with(&file.display().to_string()), "{message}");
        let missing = dir.path().join("missing.toml");
        assert!(matches!(read(&[missing]), Err(Error::Unreadable(_))));
    }

    #[test]
    fn cargo_home_is_the_variable_or_the_home_directory() {
        let cwd = Path::new("/work");
        assert_eq!(cargo_home(cwd, Some("ch".into()), None), Some(PathBuf::from("/work/ch")));
        assert_eq!(cargo_home(cwd, Some("/abs".into()), None), Some(PathBuf::from("/abs")));
        assert_eq!(cargo_home(cwd, None, Some("/home/me".into())), Some(PathBuf::from("/home/me/.cargo")));
        assert_eq!(cargo_home(cwd, Some("".into()), Some("/h".into())), Some(PathBuf::from("/h/.cargo")));
    }
}
