//! Where Cargo keeps each unit's artifacts in a profile directory, like `target/debug`.
//!
//! Cargo names every compilation unit with a 16-hex-digit hash of what it was built with, and
//! lays out a profile directory in one of two ways:
//!
//! - [`Layout::Split`] (newer Cargo): everything a unit produced is in
//!   `build/<package>/<hash>/`, with its fingerprint in `build/<package>/<hash>/fingerprint/`.
//! - [`Layout::Flat`] (older Cargo): the fingerprint is in `.fingerprint/<package>-<hash>/`, a
//!   build script's output in `build/<package>-<hash>/`, and compiled files are spread across
//!   `deps/` and `examples/`, named `<crate>-<hash>` with any prefix and extensions.
//!
//! Both can share a profile directory, when Cargo versions share a target directory.
//! Incremental compilation caches, `incremental/<crate>-<id>/`, are named by rustc with an id
//! that cannot be mapped back to a unit, so they are tracked as artifacts of their own, and
//! matched to units only by crate name (see [`crate::outdated`]).
//!
//! Anything this module does not recognize is not an artifact, and is never removed.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

/// The 16 lowercase hex digits Cargo names a unit with.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct UnitHash(String);

impl UnitHash {
    pub fn parse(text: &str) -> Option<Self> {
        let is_hash = text.len() == 16 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        is_hash.then(|| Self(text.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for UnitHash {
    type Error = String;

    fn try_from(text: String) -> Result<Self, String> {
        Self::parse(&text).ok_or_else(|| format!("not a unit hash: {text:?}"))
    }
}

impl From<UnitHash> for String {
    fn from(hash: UnitHash) -> Self {
        hash.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Layout {
    /// `build/<package>/<hash>/` holds the whole unit.
    Split,
    /// `.fingerprint/<package>-<hash>/`, with files in `build/`, `deps/` and `examples/`.
    Flat,
}

/// One compilation unit in a profile directory.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct UnitId {
    pub layout: Layout,
    /// The package's directory name, as Cargo wrote it.
    pub package: String,
    pub hash: UnitHash,
}

impl fmt::Display for UnitId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}-{}", self.package, self.hash.as_str())
    }
}

/// Something in a profile directory that can be collected.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactId {
    Unit(UnitId),
    /// An incremental compilation cache, by its directory name under `incremental/`.
    Incremental(String),
}

impl ArtifactId {
    /// Only new units start a generation: an incremental cache comes and goes with them.
    pub fn starts_generation(&self) -> bool {
        matches!(self, ArtifactId::Unit(_))
    }
}

impl fmt::Display for ArtifactId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ArtifactId::Unit(unit) => write!(f, "{unit}"),
            ArtifactId::Incremental(name) => write!(f, "incremental/{name}"),
        }
    }
}

/// The unit a fingerprint file belongs to, and the profile directory it is in.
#[derive(Debug, PartialEq, Eq)]
pub struct FingerprintOwner {
    pub profile: PathBuf,
    pub unit: UnitId,
}

/// `<package>-<hash>`, split.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct PackageHash<'a> {
    pub package: &'a str,
    pub hash: UnitHash,
}

/// Finds the profile directory and unit a fingerprint file belongs to, from the path Cargo
/// reported for it. Returns `None` for any other shape.
pub fn unit_of_fingerprint(path: &Path) -> Option<FingerprintOwner> {
    let unit_dir = path.parent()?;
    if unit_dir.file_name()? == "fingerprint" {
        // <profile>/build/<package>/<hash>/fingerprint/<file>
        let hash_dir = unit_dir.parent()?;
        let package_dir = hash_dir.parent()?;
        let build_dir = package_dir.parent()?;
        if build_dir.file_name()? != "build" {
            return None;
        }
        let hash = UnitHash::parse(hash_dir.file_name()?.to_str()?)?;
        let package = package_dir.file_name()?.to_str()?.to_owned();
        let profile = build_dir.parent()?.to_path_buf();
        return Some(FingerprintOwner { profile, unit: UnitId { layout: Layout::Split, package, hash } });
    }
    // <profile>/.fingerprint/<package>-<hash>/<file>
    let fingerprints = unit_dir.parent()?;
    if fingerprints.file_name()? != ".fingerprint" {
        return None;
    }
    let PackageHash { package, hash } = split_package_hash(unit_dir.file_name()?.to_str()?)?;
    let profile = fingerprints.parent()?.to_path_buf();
    Some(FingerprintOwner { profile, unit: UnitId { layout: Layout::Flat, package: package.to_owned(), hash } })
}

/// Splits `<package>-<hash>`.
pub(crate) fn split_package_hash(name: &str) -> Option<PackageHash<'_>> {
    let (package, hash) = name.rsplit_once('-')?;
    if package.is_empty() {
        return None;
    }
    Some(PackageHash { package, hash: UnitHash::parse(hash)? })
}

/// An artifact found on disk: the paths that make it up, and when it last changed.
#[derive(Debug, Clone)]
pub struct DiskArtifact {
    pub id: ArtifactId,
    /// Everything to remove for it. The first path decides whether Cargo sees the unit: for a
    /// unit, it holds the fingerprint, so removing it first makes the unit dirty, never half
    /// present.
    pub paths: Vec<PathBuf>,
    /// The newest modification time of its fingerprint, or of its directory for an
    /// incremental cache: when Cargo or rustc last wrote it.
    pub modified: Option<SystemTime>,
}

/// Every artifact in a profile directory, in both layouts. Missing directories hold nothing.
pub fn scan(profile: &Path) -> io::Result<Vec<DiskArtifact>> {
    let mut artifacts = scan_split_units(profile)?;
    artifacts.extend(scan_flat_units(profile)?);
    artifacts.extend(scan_incremental(profile)?);
    Ok(artifacts)
}

fn scan_split_units(profile: &Path) -> io::Result<Vec<DiskArtifact>> {
    let package_dirs = subdirectories(&profile.join("build"))?;
    let per_package = parallel_map(&package_dirs, |package_dir| scan_split_package(package_dir));
    let mut units = Vec::new();
    for package in per_package {
        units.extend(package?);
    }
    Ok(units)
}

fn scan_split_package(package_dir: &Path) -> io::Result<Vec<DiskArtifact>> {
    let Some(package) = package_dir.file_name().and_then(OsStr::to_str) else { return Ok(Vec::new()) };
    let mut units = Vec::new();
    for hash_dir in subdirectories(package_dir)? {
        let Some(hash) = hash_dir.file_name().and_then(OsStr::to_str).and_then(UnitHash::parse) else {
            continue;
        };
        let modified = last_written(&hash_dir.join("fingerprint"));
        let id = ArtifactId::Unit(UnitId { layout: Layout::Split, package: package.to_owned(), hash });
        units.push(DiskArtifact { id, paths: vec![hash_dir], modified });
    }
    Ok(units)
}

fn scan_flat_units(profile: &Path) -> io::Result<Vec<DiskArtifact>> {
    let fingerprint_dirs = subdirectories(&profile.join(".fingerprint"))?;
    if fingerprint_dirs.is_empty() {
        return Ok(Vec::new());
    }
    let mut files_by_hash = files_by_unit_hash(&profile.join("deps"))?;
    for (hash, files) in files_by_unit_hash(&profile.join("examples"))? {
        files_by_hash.entry(hash).or_default().extend(files);
    }

    let build_dir = profile.join("build");
    let has_build_dir = is_real_dir(&build_dir);
    let modified = parallel_map(&fingerprint_dirs, |dir| last_written(dir));
    let mut units = Vec::new();
    for (fingerprint_dir, modified) in fingerprint_dirs.into_iter().zip(modified) {
        let Some(name) = fingerprint_dir.file_name().and_then(OsStr::to_str).map(str::to_owned) else {
            continue;
        };
        let Some(PackageHash { package, hash }) = split_package_hash(&name) else { continue };
        let mut paths = vec![fingerprint_dir];
        if has_build_dir {
            let build_script_dir = build_dir.join(&name);
            if is_real_dir(&build_script_dir) {
                paths.push(build_script_dir);
            }
        }
        paths.extend(files_by_hash.remove(&hash).unwrap_or_default());
        let id = ArtifactId::Unit(UnitId { layout: Layout::Flat, package: package.to_owned(), hash });
        units.push(DiskArtifact { id, paths, modified });
    }
    Ok(units)
}

/// The entries of a flat `deps/` or `examples/` directory, by the unit hash in their names.
fn files_by_unit_hash(dir: &Path) -> io::Result<BTreeMap<UnitHash, Vec<PathBuf>>> {
    let mut by_hash: BTreeMap<UnitHash, Vec<PathBuf>> = BTreeMap::new();
    for entry in entries(dir)? {
        let path = entry.path();
        if let Some(hash) = path.file_name().and_then(OsStr::to_str).and_then(unit_hash_in_file_name) {
            by_hash.entry(hash).or_default().push(path);
        }
    }
    Ok(by_hash)
}

/// The unit hash in a flat file name, like `libserde-855cbe78cdaa3efc.rlib` or
/// `app-79e076832f50e6da`: the first `-` followed by 16 hex digits, then `.` or the end.
fn unit_hash_in_file_name(name: &str) -> Option<UnitHash> {
    name.match_indices('-').find_map(|(dash, _)| {
        let candidate = name.get(dash + 1..dash + 17)?;
        let rest = &name[dash + 17..];
        (rest.is_empty() || rest.starts_with('.')).then(|| UnitHash::parse(candidate)).flatten()
    })
}

fn scan_incremental(profile: &Path) -> io::Result<Vec<DiskArtifact>> {
    let dirs = subdirectories(&profile.join("incremental"))?;
    let modified = parallel_map(&dirs, |dir| fs::symlink_metadata(dir).and_then(|m| m.modified()).ok());
    let mut caches = Vec::new();
    for (dir, modified) in dirs.into_iter().zip(modified) {
        let Some(name) = dir.file_name().and_then(OsStr::to_str).map(str::to_owned) else {
            continue;
        };
        caches.push(DiskArtifact { id: ArtifactId::Incremental(name), paths: vec![dir], modified });
    }
    Ok(caches)
}

/// Whether `path` is a real directory, not a symlink.
pub fn is_real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir())
}

/// Creates `path` as a single real directory, refusing a symlink already at `path`.
pub fn create_real_dir(path: &Path) -> io::Result<()> {
    match fs::create_dir(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
            if is_real_dir(path) {
                Ok(())
            } else {
                Err(io::Error::other(format!("{} is not a real directory", path.display())))
            }
        }
        Err(err) => Err(err),
    }
}

/// Refuses a profile directory whose own path or any directory or file cargo-gc reads or
/// writes is a symlink (or the wrong file kind), so nothing outside the build directory is
/// ever touched.
pub fn check_profile_dirs(profile: &Path) -> io::Result<()> {
    if !is_real_dir(profile) {
        return Err(io::Error::other(format!("{} is not a real directory", profile.display())));
    }
    let dirs = [
        profile.join("build"),
        profile.join(".fingerprint"),
        profile.join("deps"),
        profile.join("examples"),
        profile.join("incremental"),
        profile.join(".cargo-gc"),
        profile.join(".cargo-gc").join("trash"),
    ];
    for dir in dirs {
        match fs::symlink_metadata(&dir) {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => return Err(io::Error::other(format!("{} is not a real directory", dir.display()))),
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
    }
    let files = [
        profile.join(".cargo-lock"),
        profile.join(".cargo-build-lock"),
        profile.join(".cargo-artifact-lock"),
        profile.join(".cargo-gc").join("lock"),
        profile.join(".cargo-gc").join("state.json"),
    ];
    for file in files {
        match fs::symlink_metadata(&file) {
            Ok(metadata) if metadata.is_file() => {}
            Ok(_) => return Err(io::Error::other(format!("{} is not a regular file", file.display()))),
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

/// Whether `dir` looks like a profile directory Cargo builds into: it has Cargo's lock file
/// and units in either layout.
pub fn is_profile_dir(dir: &Path) -> bool {
    let locked = [".cargo-lock", ".cargo-build-lock"].iter().any(|lock| dir.join(lock).is_file());
    locked && (dir.join("build").is_dir() || dir.join(".fingerprint").is_dir())
}

/// The profile directories in a build directory: `<build-dir>/<profile>`, and
/// `<build-dir>/<target>/<profile>` for cross builds. `build_dir` itself may be a symlink;
/// directories inside it are not followed.
pub fn profile_dirs(build_dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut profiles = Vec::new();
    for child in direct_subdirectories(build_dir)? {
        if is_profile_dir(&child) {
            profiles.push(child);
            continue;
        }
        for grandchild in subdirectories(&child)? {
            if is_profile_dir(&grandchild) {
                profiles.push(grandchild);
            }
        }
    }
    Ok(profiles)
}

/// The real subdirectories of `dir`, allowing `dir` itself to be a symlink (as a workspace's
/// `target/` or `CARGO_TARGET_DIR` may be).
fn direct_subdirectories(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let read = match fs::read_dir(dir) {
        Ok(read) => read,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err),
    };
    let mut dirs = Vec::new();
    for entry in read {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            dirs.push(entry.path());
        }
    }
    dirs.sort();
    Ok(dirs)
}

/// Maps `f` over `items`, in order, on a few threads: work on a build directory is mostly
/// waiting for the file system, one call at a time.
pub(crate) fn parallel_map<T: Sync, R: Send>(items: &[T], f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    const MAX_THREADS: usize = 8;
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(MAX_THREADS);
    let chunk_len = items.len().div_ceil(threads).max(1);
    let f = &f;
    std::thread::scope(|scope| {
        let chunks: Vec<_> =
            items.chunks(chunk_len).map(|chunk| scope.spawn(move || chunk.iter().map(f).collect::<Vec<R>>())).collect();
        chunks.into_iter().flat_map(|chunk| chunk.join().expect("a thread mapping items panicked")).collect()
    })
}

/// The entries of `dir`, refusing to follow a symlink at `dir`. A missing directory has none.
pub(crate) fn entries(dir: &Path) -> io::Result<Vec<fs::DirEntry>> {
    match fs::symlink_metadata(dir) {
        Ok(metadata) if metadata.is_dir() => {}
        Ok(_) => return Err(io::Error::other(format!("{} is not a real directory", dir.display()))),
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err),
    }
    match fs::read_dir(dir) {
        Ok(read) => read.collect(),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(err) => Err(err),
    }
}

/// The directories in `dir`, not following symlinks at `dir` or among its entries.
pub(crate) fn subdirectories(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut dirs = Vec::new();
    for entry in entries(dir)? {
        if entry.file_type()?.is_dir() {
            dirs.push(entry.path());
        }
    }
    dirs.sort();
    Ok(dirs)
}

/// When Cargo last wrote a unit's fingerprint directory. Cargo rewrites `invoked.timestamp`
/// each time it compiles a unit, so one stat is enough; units without one, like build script
/// runs, rewrite their few fingerprint files instead.
fn last_written(fingerprint_dir: &Path) -> Option<SystemTime> {
    if !is_real_dir(fingerprint_dir) {
        return None;
    }
    match fs::symlink_metadata(fingerprint_dir.join("invoked.timestamp")) {
        Ok(metadata) if metadata.is_file() => metadata.modified().ok(),
        Ok(_) | Err(_) => newest_modification(fingerprint_dir),
    }
}

/// The newest modification time of `dir` and its entries, or `None` if it is missing or not a
/// real directory.
fn newest_modification(dir: &Path) -> Option<SystemTime> {
    let metadata = fs::symlink_metadata(dir).ok()?;
    if !metadata.is_dir() {
        return None;
    }
    let own = metadata.modified().ok()?;
    let entries = fs::read_dir(dir).ok()?;
    let newest_entry =
        entries.flatten().filter_map(|entry| fs::symlink_metadata(entry.path()).ok()?.modified().ok()).max();
    Some(newest_entry.map_or(own, |entry| entry.max(own)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const HASH_A: &str = "79e076832f50e6da";
    const HASH_B: &str = "855cbe78cdaa3efc";

    fn hash(text: &str) -> UnitHash {
        UnitHash::parse(text).unwrap()
    }

    fn touch(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, b"").unwrap();
    }

    #[test]
    fn unit_hashes_are_exactly_16_lowercase_hex_digits() {
        assert!(UnitHash::parse(HASH_A).is_some());
        assert!(UnitHash::parse("79E076832F50E6DA").is_none());
        assert!(UnitHash::parse("79e076832f50e6d").is_none());
        assert!(UnitHash::parse("79e076832f50e6dag").is_none());
        assert!(serde_json::from_str::<UnitHash>("\"nope\"").is_err());
    }

    #[test]
    fn fingerprints_map_to_units_in_both_layouts() {
        let split = Path::new("/t/debug/build/cr-probe/79e076832f50e6da/fingerprint/bin-cr-probe");
        assert_eq!(
            unit_of_fingerprint(split),
            Some(FingerprintOwner {
                profile: PathBuf::from("/t/debug"),
                unit: UnitId { layout: Layout::Split, package: "cr-probe".into(), hash: hash(HASH_A) }
            })
        );
        let flat = Path::new("/t/x86_64-unknown-linux-gnu/release/.fingerprint/cr-probe-79e076832f50e6da/lib-x");
        assert_eq!(
            unit_of_fingerprint(flat),
            Some(FingerprintOwner {
                profile: PathBuf::from("/t/x86_64-unknown-linux-gnu/release"),
                unit: UnitId { layout: Layout::Flat, package: "cr-probe".into(), hash: hash(HASH_A) }
            })
        );
        for other in [
            "/t/debug/build/cr-probe/not-a-hash/fingerprint/bin-cr-probe",
            "/t/debug/other/cr-probe/79e076832f50e6da/fingerprint/bin-cr-probe",
            "/t/debug/.fingerprint/79e076832f50e6da/lib-x",
            "/t/debug/.fingerprint/-79e076832f50e6da/lib-x",
            "relative",
        ] {
            assert_eq!(unit_of_fingerprint(Path::new(other)), None, "{other}");
        }
    }

    #[test]
    fn flat_file_names_carry_their_unit_hash() {
        let cases = [
            ("libserde-855cbe78cdaa3efc.rlib", Some(HASH_B)),
            ("serde-855cbe78cdaa3efc.serde.150fc7b4ff44cd44-cgu.0.rcgu.o", Some(HASH_B)),
            ("cr_probe-79e076832f50e6da", Some(HASH_A)),
            ("cr_probe-79e076832f50e6da.dSYM", Some(HASH_A)),
            ("tree-sitter-79e076832f50e6da.d", Some(HASH_A)),
            ("cr_probe", None),
            ("cr_probe-79e076832f50e6daa", None),
            ("cr_probe-79e076832f50e6da-x", None),
        ];
        for (name, expected) in cases {
            assert_eq!(unit_hash_in_file_name(name), expected.map(hash), "{name}");
        }
    }

    #[test]
    fn scanning_finds_each_unit_with_all_of_its_files() {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path();
        touch(&profile.join("build/app").join(HASH_A).join("fingerprint/bin-app"));
        touch(&profile.join("build/app").join(HASH_A).join("out/app"));
        touch(&profile.join(format!(".fingerprint/serde-{HASH_B}/lib-serde")));
        touch(&profile.join(format!("build/serde-{HASH_B}/out/generated.rs")));
        touch(&profile.join(format!("deps/libserde-{HASH_B}.rlib")));
        touch(&profile.join(format!("deps/serde-{HASH_B}.d")));
        touch(&profile.join(format!("deps/orphan-{HASH_A}.d")));
        touch(&profile.join("deps/unrelated.d"));
        touch(&profile.join("incremental/app-3te3wuv2wdylp/s-1.lock"));

        let mut found: Vec<(String, usize)> =
            scan(profile).unwrap().into_iter().map(|a| (a.id.to_string(), a.paths.len())).collect();
        found.sort();
        assert_eq!(
            found,
            vec![
                (format!("app-{HASH_A}"), 1),
                ("incremental/app-3te3wuv2wdylp".into(), 1),
                // Its fingerprint, its build script output, and both files in deps/.
                (format!("serde-{HASH_B}"), 4),
            ]
        );
    }

    #[test]
    fn profile_dirs_are_found_at_both_depths() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        touch(&root.join("debug/.cargo-lock"));
        fs::create_dir_all(root.join("debug/build")).unwrap();
        touch(&root.join("aarch64-apple-darwin/release/.cargo-build-lock"));
        fs::create_dir_all(root.join("aarch64-apple-darwin/release/.fingerprint")).unwrap();
        fs::create_dir_all(root.join("doc/build")).unwrap();
        fs::create_dir_all(root.join("tmp")).unwrap();
        let found = profile_dirs(root).unwrap();
        assert_eq!(found, vec![root.join("aarch64-apple-darwin/release"), root.join("debug")]);
    }
}
