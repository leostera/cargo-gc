//! Object files that later rustc invocations superseded, inside units that are still used.
//!
//! With `split-debuginfo=unpacked`, the default for debug builds on macOS, rustc keeps each
//! codegen unit's object file next to a unit's outputs, for debuggers and backtraces to read
//! debug info from. With incremental compilation, also on by default for debug builds, it
//! names them `<crate>[-<hash>].<cgu>.<invocation>.rcgu.o`, with a suffix that differs per
//! invocation, and never deletes an earlier invocation's; without, each compile overwrites
//! `<crate>.<crate>.<hash>-cgu.<n>.rcgu.o`, which this module leaves alone. So every recompile
//! of a crate, after any change to its sources, leaves another full set of objects in the
//! same unit: a unit cargo-gc keeps, because builds still use it.
//!
//! The set the unit's current outputs belong to is the one written by its last invocation:
//! it holds an object written after the unit's `invoked.timestamp`, which Cargo touches just
//! before running rustc. Reused codegen units are hard links that keep their original
//! modification time, so a set is never judged by its oldest objects, and when no set has an
//! object that new, every set is kept. The others feed nothing Cargo builds from: rlibs carry
//! copies of their objects, and linked binaries were relinked with the current set. Only
//! out-of-date binaries lose debug info for the crates that changed, until they are rebuilt.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::layout::{self, Layout, UnitHash, UnitId};

/// A codegen unit's object file name, `<crate>[-<hash>].<cgu>.<invocation>.rcgu.{o,dwo}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectName {
    /// The unit hash in the name, which only flat layouts' shared directories need.
    pub unit_hash: Option<UnitHash>,
    pub invocation: String,
}

impl ObjectName {
    pub fn parse(name: &str) -> Option<Self> {
        let stem = name.strip_suffix(".rcgu.o").or_else(|| name.strip_suffix(".rcgu.dwo"))?;
        let mut parts = stem.rsplitn(3, '.');
        let invocation = parts.next()?;
        let cgu = parts.next()?;
        let prefix = parts.next()?;
        let base36 = |part: &str| !part.is_empty() && part.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'z'));
        if prefix.is_empty() || !base36(cgu) || !base36(invocation) {
            return None;
        }
        let unit_hash = prefix.rsplit_once('-').and_then(|(_, hash)| UnitHash::parse(hash));
        Some(Self { unit_hash, invocation: invocation.to_owned() })
    }
}

/// An object file on disk.
#[derive(Debug, Clone)]
pub struct Object {
    pub path: PathBuf,
    pub invocation: String,
    pub modified: SystemTime,
}

/// The object files of one unit, and when Cargo last ran rustc for it.
#[derive(Debug, Clone)]
pub struct UnitObjects {
    pub unit: UnitId,
    pub invoked: SystemTime,
    pub objects: Vec<Object>,
}

/// The objects of `unit` that belong to invocations before its last one; none when its last
/// invocation cannot be told apart.
pub fn superseded(unit: &UnitObjects) -> Vec<&Object> {
    let current: BTreeSet<&str> = unit
        .objects
        .iter()
        .filter(|object| object.modified >= unit.invoked)
        .map(|object| object.invocation.as_str())
        .collect();
    if current.is_empty() {
        return Vec::new();
    }
    unit.objects.iter().filter(|object| !current.contains(object.invocation.as_str())).collect()
}

/// Which units to look in. Earlier invocations' objects only appear when rustc compiles a
/// unit again, so after a run, the units written since the previous one looked are enough.
#[derive(Debug, Clone, Copy)]
pub enum Scope<'a> {
    All,
    Only(&'a BTreeSet<UnitId>),
}

/// Every unit in `scope` with objects from more than one invocation, in both layouts.
pub fn scan(profile: &Path, scope: Scope) -> io::Result<Vec<UnitObjects>> {
    let mut units = scan_split(profile, scope)?;
    units.extend(scan_flat(profile, scope)?);
    Ok(units)
}

/// An object file, and what its name says.
struct ObjectFile {
    path: PathBuf,
    name: ObjectName,
}

/// A split-layout unit and its directory, `build/<package>/<hash>/`.
struct UnitDir {
    unit: UnitId,
    dir: PathBuf,
}

/// `build/<package>/<hash>/out/`, with `fingerprint/invoked.timestamp` beside it.
fn scan_split(profile: &Path, scope: Scope) -> io::Result<Vec<UnitObjects>> {
    let mut unit_dirs = Vec::new();
    match scope {
        Scope::Only(units) => {
            for unit in units.iter().filter(|unit| unit.layout == Layout::Split) {
                let dir = profile.join("build").join(&unit.package).join(unit.hash.as_str());
                unit_dirs.push(UnitDir { unit: unit.clone(), dir });
            }
        }
        Scope::All => {
            for package_dir in layout::subdirectories(&profile.join("build"))? {
                let Some(package) = package_dir.file_name().and_then(|name| name.to_str()) else { continue };
                for unit_dir in layout::subdirectories(&package_dir)? {
                    let Some(hash) = unit_dir.file_name().and_then(|name| name.to_str()).and_then(UnitHash::parse)
                    else {
                        continue;
                    };
                    let unit = UnitId { layout: Layout::Split, package: package.to_owned(), hash };
                    unit_dirs.push(UnitDir { unit, dir: unit_dir });
                }
            }
        }
    }
    let found = layout::parallel_map(&unit_dirs, |UnitDir { unit, dir }| -> io::Result<Option<UnitObjects>> {
        if !layout::is_real_dir(dir) || !layout::is_real_dir(&dir.join("fingerprint")) {
            return Ok(None);
        }
        let Some(invoked) = modified(&dir.join("fingerprint").join("invoked.timestamp")) else { return Ok(None) };
        let mut files = Vec::new();
        for entry in layout::entries(&dir.join("out"))? {
            if !entry.file_type()?.is_file() {
                continue;
            }
            if let Some(name) = entry.file_name().to_str().and_then(ObjectName::parse) {
                files.push(ObjectFile { path: entry.path(), name });
            }
        }
        Ok(with_several_invocations(unit.clone(), invoked, files))
    });
    found.into_iter().filter_map(Result::transpose).collect()
}

/// `deps/` and `examples/`, shared by every unit, with `.fingerprint/<package>-<hash>/`.
fn scan_flat(profile: &Path, scope: Scope) -> io::Result<Vec<UnitObjects>> {
    let wanted: Option<BTreeSet<&UnitHash>> = match scope {
        Scope::All => None,
        Scope::Only(units) => {
            Some(units.iter().filter(|unit| unit.layout == Layout::Flat).map(|unit| &unit.hash).collect())
        }
    };
    if wanted.as_ref().is_some_and(BTreeSet::is_empty) {
        return Ok(Vec::new());
    }
    let mut files: BTreeMap<UnitHash, Vec<ObjectFile>> = BTreeMap::new();
    for dir in ["deps", "examples"] {
        for entry in layout::entries(&profile.join(dir))? {
            if !entry.file_type()?.is_file() {
                continue;
            }
            let Some(name) = entry.file_name().to_str().and_then(ObjectName::parse) else { continue };
            let Some(hash) = name.unit_hash.clone() else { continue };
            if wanted.as_ref().is_some_and(|wanted| !wanted.contains(&hash)) {
                continue;
            }
            files.entry(hash).or_default().push(ObjectFile { path: entry.path(), name });
        }
    }
    if files.is_empty() {
        return Ok(Vec::new());
    }
    let mut units = Vec::new();
    for fingerprint_dir in layout::subdirectories(&profile.join(".fingerprint"))? {
        let Some(layout::PackageHash { package, hash }) =
            fingerprint_dir.file_name().and_then(|name| name.to_str()).and_then(layout::split_package_hash)
        else {
            continue;
        };
        let Some(objects) = files.remove(&hash) else { continue };
        let Some(invoked) = modified(&fingerprint_dir.join("invoked.timestamp")) else { continue };
        let unit = UnitId { layout: Layout::Flat, package: package.to_owned(), hash };
        units.extend(with_several_invocations(unit, invoked, objects));
    }
    Ok(units)
}

/// The unit's objects, stat'ed, if they come from more than one invocation: a unit with
/// one has nothing superseded, and names alone tell, so most units cost no stat at all.
fn with_several_invocations(unit: UnitId, invoked: SystemTime, files: Vec<ObjectFile>) -> Option<UnitObjects> {
    let invocations: BTreeSet<&str> = files.iter().map(|file| file.name.invocation.as_str()).collect();
    if invocations.len() < 2 {
        return None;
    }
    let objects = files
        .into_iter()
        .filter_map(|ObjectFile { path, name }| {
            let modified = modified(&path)?;
            Some(Object { path, invocation: name.invocation, modified })
        })
        .collect();
    Some(UnitObjects { unit, invoked, objects })
}

fn modified(path: &Path) -> Option<SystemTime> {
    fs::symlink_metadata(path).and_then(|metadata| metadata.modified()).ok()
}

/// A file, whatever names link to it.
#[cfg(unix)]
#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct FileId {
    device: u64,
    inode: u64,
}

/// A file among the paths removed: how many of them name it, how many names it has in all,
/// and what it takes on disk.
#[cfg(unix)]
struct Inode {
    names: u64,
    links: u64,
    bytes: u64,
}

/// The bytes removing `paths` frees: a file that a name not among them links to frees nothing.
pub fn freed_bytes(paths: &[&Path]) -> u64 {
    #[cfg(unix)]
    {
        let mut files: BTreeMap<FileId, Inode> = BTreeMap::new();
        for path in paths {
            let Ok(metadata) = fs::symlink_metadata(path) else { continue };
            let id = FileId { device: metadata.dev(), inode: metadata.ino() };
            let file =
                files.entry(id).or_insert(Inode { names: 0, links: metadata.nlink(), bytes: metadata.blocks() * 512 });
            file.names += 1;
        }
        files.values().filter(|file| file.names >= file.links).map(|file| file.bytes).sum()
    }
    #[cfg(not(unix))]
    {
        paths.iter().filter_map(|path| fs::symlink_metadata(path).ok()).map(|metadata| metadata.len()).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use quickcheck::{Arbitrary, Gen, quickcheck};
    use std::time::Duration;

    #[test]
    fn object_names_carry_their_invocation_and_any_unit_hash() {
        let lib = ObjectName::parse("nu_command-236e628bd69f3822.f5a03cjf8of4uuw2mz8boluj4.03db8t1.rcgu.o").unwrap();
        assert_eq!(lib.invocation, "03db8t1");
        assert_eq!(lib.unit_hash, UnitHash::parse("236e628bd69f3822"));
        let bin = ObjectName::parse("demo.0jfvr1f9ontzjhb2u3m8veljg.048q04o.rcgu.o").unwrap();
        assert_eq!((bin.invocation.as_str(), bin.unit_hash), ("048q04o", None));
        assert!(ObjectName::parse("demo-0123456789abcdef.cgu.0abc.rcgu.dwo").is_some());
        // Older rustc names have no invocation; rlibs, binaries and anything else are no objects.
        for other in [
            "demo-0123456789abcdef.0jfvr1f9ontzjhb2u3m8veljg.rcgu.o",
            "libdemo-0123456789abcdef.rlib",
            "demo-0123456789abcdef",
            ".cgu.0abc.rcgu.o",
            "demo.CGU.0abc.rcgu.o",
            "demo.cgu.0abc.rcgu.o.tmp",
        ] {
            assert_eq!(ObjectName::parse(other), None, "{other}");
        }
    }

    fn at(seconds: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)
    }

    fn unit(invoked: u64, objects: &[(&str, u64)]) -> UnitObjects {
        UnitObjects {
            unit: UnitId {
                layout: Layout::Split,
                package: "p".into(),
                hash: UnitHash::parse("0123456789abcdef").unwrap(),
            },
            invoked: at(invoked),
            objects: objects
                .iter()
                .enumerate()
                .map(|(i, (invocation, modified))| Object {
                    path: PathBuf::from(format!("{i}-{invocation}.o")),
                    invocation: (*invocation).into(),
                    modified: at(*modified),
                })
                .collect(),
        }
    }

    fn invocations(objects: &[&Object]) -> BTreeSet<String> {
        objects.iter().map(|object| object.invocation.clone()).collect()
    }

    #[test]
    fn earlier_invocations_are_superseded_even_by_a_set_of_mostly_reused_objects() {
        // "b" reused two of "a"'s codegen units, hard links with their old times, and wrote one.
        let unit = unit(100, &[("a", 10), ("a", 11), ("a", 12), ("b", 10), ("b", 11), ("b", 101)]);
        assert_eq!(invocations(&superseded(&unit)), BTreeSet::from(["a".to_owned()]));
        assert_eq!(superseded(&unit).len(), 3);
    }

    #[test]
    fn nothing_is_superseded_when_the_last_invocation_cannot_be_told_apart() {
        // Every codegen unit reused: no object is newer than the invocation.
        assert!(superseded(&unit(100, &[("a", 10), ("b", 10)])).is_empty());
        assert!(superseded(&unit(100, &[])).is_empty());
    }

    #[derive(Debug, Clone)]
    struct Case(UnitObjects);

    impl Arbitrary for Case {
        fn arbitrary(g: &mut Gen) -> Self {
            let names = ["a", "b", "c", "d"];
            let objects: Vec<(&str, u64)> =
                (0..usize::arbitrary(g) % 12).map(|_| (*g.choose(&names).unwrap(), u64::arbitrary(g) % 20)).collect();
            Case(unit(u64::arbitrary(g) % 20, &objects))
        }
    }

    quickcheck! {
        /// No object of a set with any object written since the last invocation is removed,
        /// and a set is removed whole or not at all.
        fn the_current_set_is_never_superseded(case: Case) -> bool {
            let unit = &case.0;
            let removed = invocations(&superseded(unit));
            unit.objects.iter().all(|object| {
                let current = unit.objects.iter().any(|other| other.invocation == object.invocation && other.modified >= unit.invoked);
                !(current && removed.contains(&object.invocation))
            }) && unit.objects.iter().filter(|object| removed.contains(&object.invocation)).count() == superseded(unit).len()
        }

        /// Something is removed only when some set is current.
        fn only_a_known_current_set_supersedes(case: Case) -> bool {
            let unit = &case.0;
            superseded(unit).is_empty() || unit.objects.iter().any(|object| object.modified >= unit.invoked)
        }
    }

    #[cfg(unix)]
    #[test]
    fn hard_linked_objects_free_bytes_only_when_every_name_goes() {
        let dir = tempfile::tempdir().unwrap();
        let one = dir.path().join("one.o");
        fs::write(&one, vec![1u8; 64 * 1024]).unwrap();
        let linked = dir.path().join("linked.o");
        fs::hard_link(&one, &linked).unwrap();
        let alone = dir.path().join("alone.o");
        fs::write(&alone, vec![2u8; 64 * 1024]).unwrap();
        let size = |path: &Path| {
            use std::os::unix::fs::MetadataExt;
            fs::metadata(path).unwrap().blocks() * 512
        };
        assert_eq!(freed_bytes(&[&one]), 0);
        assert_eq!(freed_bytes(&[&one, &linked]), size(&one));
        assert_eq!(freed_bytes(&[&one, &alone]), size(&alone));
    }

    #[cfg(unix)]
    #[test]
    fn scan_refuses_a_symlinked_unit_out_directory() {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("debug");
        let unit_dir = profile.join("build/app/0123456789abcdef");
        fs::create_dir_all(unit_dir.join("fingerprint")).unwrap();
        fs::write(unit_dir.join("fingerprint/invoked.timestamp"), b"").unwrap();
        let victim = dir.path().join("victim");
        fs::create_dir(&victim).unwrap();
        fs::write(victim.join("app.cgu.0aaa.rcgu.o"), b"old").unwrap();
        fs::write(victim.join("app.cgu.0bbb.rcgu.o"), b"new").unwrap();
        std::os::unix::fs::symlink(&victim, unit_dir.join("out")).unwrap();

        assert!(scan(&profile, Scope::All).is_err());
    }
}
