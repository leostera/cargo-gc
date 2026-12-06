//! What cargo-gc keeps for a profile directory, in `<profile>/.cargo-gc/`, and the locks that
//! keep it and Cargo out of each other's way.
//!
//! - `state.json`: the store, written atomically. A missing, corrupt or newer-format file
//!   reads as an empty store, which adopts everything and removes nothing until it has seen
//!   generations of its own: losing it only delays collection.
//! - `lock`: held while a run reads and writes the state, so runs never lose each other's
//!   observations.
//! - `trash/`: where removed artifacts are moved, in one rename each, while Cargo's locks are
//!   held, to be deleted after they are released.
//!
//! Cargo locks a profile directory for the whole of a build (`.cargo-lock`, and in newer
//! versions `.cargo-build-lock` and `.cargo-artifact-lock`). Artifacts are only removed while
//! cargo-gc holds all of them, and it never waits for them: when Cargo is building, removal
//! waits for the next run.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::layout::{ArtifactId, UnitId};
use crate::outdated::PackageVersion;
use crate::store::{Entry, Generation, Store};

const FORMAT_VERSION: u32 = 1;
const CARGO_LOCKS: [&str; 3] = [".cargo-lock", ".cargo-build-lock", ".cargo-artifact-lock"];

/// `<profile>/.cargo-gc/`.
#[derive(Debug, Clone)]
pub struct GcDir {
    root: PathBuf,
}

impl GcDir {
    pub fn of(profile: &Path) -> Self {
        Self { root: profile.join(".cargo-gc") }
    }

    pub fn exists(&self) -> bool {
        self.root.is_dir()
    }

    pub fn create(&self) -> io::Result<()> {
        fs::create_dir_all(&self.root)
    }

    pub fn state_file(&self) -> PathBuf {
        self.root.join("state.json")
    }

    pub fn trash(&self) -> PathBuf {
        self.root.join("trash")
    }

    /// Takes the state lock, waiting for another cargo-gc run to finish with it.
    pub fn lock(&self) -> io::Result<File> {
        let file = OpenOptions::new().create(true).truncate(false).write(true).open(self.root.join("lock"))?;
        file.lock()?;
        Ok(file)
    }
}

/// When an artifact was measured, and how many bytes it took on disk then.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Measured {
    pub bytes: u64,
    /// The artifact's modification time when measured; a newer one means measure again.
    pub modified_ns: Option<u64>,
}

/// A profile directory's store, and what cargo-gc remembers alongside it.
#[derive(Debug, Clone, Default)]
pub struct State {
    pub store: Store<ArtifactId>,
    /// When the last run looked at the disk: anything written after it was used since.
    pub observed_at: Option<SystemTime>,
    pub sizes: BTreeMap<ArtifactId, Measured>,
    /// The package version of each unit a run used, from Cargo's log.
    pub packages: BTreeMap<UnitId, PackageVersion>,
    /// The lock files runs built from, each with the rustc hashes its last run built with.
    pub workspaces: BTreeMap<PathBuf, BTreeSet<u64>>,
    /// A digest of what finding outdated units depends on, when they were last found and
    /// removed: while it holds, there are none to find.
    pub outdated_checked: Option<u64>,
}

#[derive(Serialize, Deserialize)]
struct StateFile {
    version: u32,
    generation: Generation,
    observed_at_ns: Option<u64>,
    artifacts: Vec<ArtifactRecord>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    workspaces: Vec<WorkspaceRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    outdated_checked: Option<u64>,
}

#[derive(Serialize, Deserialize)]
struct WorkspaceRecord {
    lock: PathBuf,
    rustc: BTreeSet<u64>,
}

#[derive(Serialize, Deserialize)]
struct ArtifactRecord {
    artifact: ArtifactId,
    stamp: Generation,
    /// Whether any observed run used it; adopted artifacts have not.
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    ever_used: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    size: Option<Measured>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    package: Option<PackageVersion>,
}

fn yes() -> bool {
    true
}

fn is_true(value: &bool) -> bool {
    *value
}

/// Why a state file was not read; the run starts from an empty store.
#[derive(Debug)]
pub struct Unreadable(pub String);

/// A state read from its file, and why the saved one was not used, if it was not.
#[derive(Debug)]
pub struct Loaded {
    pub state: State,
    pub unreadable: Option<Unreadable>,
}

impl Loaded {
    fn fresh(unreadable: Option<Unreadable>) -> Self {
        Loaded { state: State::default(), unreadable }
    }
}

impl State {
    /// Reads the state at `path`. A missing file is an empty state; an unreadable one is an
    /// empty state and the reason.
    pub fn load(path: &Path) -> Loaded {
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Loaded::fresh(None),
            Err(err) => return Loaded::fresh(Some(Unreadable(err.to_string()))),
        };
        match serde_json::from_slice::<StateFile>(&bytes) {
            Ok(file) if file.version == FORMAT_VERSION => Loaded { state: State::from_file(file), unreadable: None },
            Ok(file) => Loaded::fresh(Some(Unreadable(format!("unknown format version {}", file.version)))),
            Err(err) => Loaded::fresh(Some(Unreadable(err.to_string()))),
        }
    }

    fn from_file(file: StateFile) -> State {
        let mut sizes = BTreeMap::new();
        let mut packages = BTreeMap::new();
        let mut entries = Vec::with_capacity(file.artifacts.len());
        for record in file.artifacts {
            if let Some(size) = record.size {
                sizes.insert(record.artifact.clone(), size);
            }
            if let (ArtifactId::Unit(unit), Some(package)) = (&record.artifact, record.package) {
                packages.insert(unit.clone(), package);
            }
            entries.push(Entry { key: record.artifact, stamp: record.stamp, ever_used: record.ever_used });
        }
        State {
            store: Store::from_parts(file.generation, entries),
            observed_at: file.observed_at_ns.map(|ns| UNIX_EPOCH + Duration::from_nanos(ns)),
            sizes,
            packages,
            workspaces: file.workspaces.into_iter().map(|record| (record.lock, record.rustc)).collect(),
            outdated_checked: file.outdated_checked,
        }
    }

    /// Writes the state to `path` atomically: readers see the old state or the new one. It is
    /// not synced to disk: a state lost in a crash only delays collection.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        let artifacts = self
            .store
            .entries()
            .map(|entry| ArtifactRecord {
                artifact: entry.key.clone(),
                stamp: entry.stamp,
                ever_used: entry.ever_used,
                size: self.sizes.get(entry.key).copied(),
                package: match entry.key {
                    ArtifactId::Unit(unit) => self.packages.get(unit).cloned(),
                    ArtifactId::Incremental(_) => None,
                },
            })
            .collect();
        // Paths are kept as text: one that is not would not round-trip.
        let workspaces = self
            .workspaces
            .iter()
            .filter(|(lock, _)| lock.to_str().is_some())
            .map(|(lock, rustc)| WorkspaceRecord { lock: lock.clone(), rustc: rustc.clone() })
            .collect();
        let file = StateFile {
            version: FORMAT_VERSION,
            generation: self.store.generation(),
            observed_at_ns: self.observed_at.and_then(unix_nanos),
            artifacts,
            workspaces,
            outdated_checked: self.outdated_checked,
        };
        let bytes = serde_json::to_vec(&file).map_err(io::Error::other)?;
        let tmp = path.with_extension(format!("json.tmp-{}", std::process::id()));
        let mut out = File::create(&tmp)?;
        out.write_all(&bytes)?;
        fs::rename(&tmp, path)
    }
}

pub fn unix_nanos(time: SystemTime) -> Option<u64> {
    u64::try_from(time.duration_since(UNIX_EPOCH).ok()?.as_nanos()).ok()
}

/// Cargo's locks on a profile directory, held by cargo-gc. Released when dropped.
#[derive(Debug)]
pub struct CargoLocks {
    _held: Vec<File>,
}

/// Takes every Cargo lock in `profile` without waiting. `None` if Cargo holds any of them.
///
/// A lock file that is missing is created and taken too: which ones a Cargo takes depends on
/// its version and on the layout. In a separate `build-dir`, Cargo 1.99 and newer take only
/// `.cargo-build-lock`, creating it on their first build there, so skipping it would let a
/// build-dir that an older Cargo left with only `.cargo-lock` be collected under that build
/// (specs/cargo_locks.spock). An empty lock file is what Cargo would create.
pub fn try_lock_cargo(profile: &Path) -> io::Result<Option<CargoLocks>> {
    let mut held = Vec::new();
    for name in CARGO_LOCKS {
        let file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(profile.join(name))?;
        match file.try_lock() {
            Ok(()) => held.push(file),
            Err(TryLockError::WouldBlock) => return Ok(None),
            Err(TryLockError::Error(err)) => return Err(err),
        }
    }
    Ok(Some(CargoLocks { _held: held }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::{Layout, UnitHash, UnitId};
    use crate::store::Observation;

    fn unit(hash: &str) -> ArtifactId {
        ArtifactId::Unit(UnitId { layout: Layout::Split, package: "app".into(), hash: UnitHash::parse(hash).unwrap() })
    }

    #[test]
    fn state_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let a = unit("79e076832f50e6da");
        let b = ArtifactId::Incremental("app-3te3wuv2wdylp".into());
        let mut state = State::default();
        let present = [a.clone(), b.clone()].into_iter().collect();
        let used = [a.clone()].into_iter().collect();
        state.store.observe(&Observation { present, used }, ArtifactId::starts_generation);
        state.sizes.insert(a.clone(), Measured { bytes: 42, modified_ns: Some(7) });
        state.observed_at = Some(UNIX_EPOCH + Duration::from_nanos(123));
        state.save(&path).unwrap();

        let Loaded { state: loaded, unreadable } = State::load(&path);
        assert!(unreadable.is_none());
        assert_eq!(loaded.store, state.store);
        assert_eq!(loaded.sizes, state.sizes);
        assert_eq!(loaded.observed_at, state.observed_at);
    }

    #[test]
    fn unreadable_state_starts_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        assert!(State::load(&path).unreadable.is_none());
        for content in ["{", "{\"version\":99,\"generation\":1,\"observed_at_ns\":null,\"artifacts\":[]}", "[]"] {
            fs::write(&path, content).unwrap();
            let Loaded { state, unreadable } = State::load(&path);
            assert!(unreadable.is_some(), "{content}");
            assert_eq!(state.store.generation(), Generation::default());
        }
        // A record with an invalid unit hash is not trusted either.
        fs::write(
            &path,
            r#"{"version":1,"generation":1,"observed_at_ns":null,"artifacts":[{"artifact":{"unit":{"layout":"split","package":"x","hash":"../../etc"}},"stamp":1}]}"#,
        )
        .unwrap();
        assert!(State::load(&path).unreadable.is_some());
    }

    #[test]
    fn cargo_locks_are_not_taken_while_cargo_holds_one() {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path();
        fs::write(profile.join(".cargo-lock"), b"").unwrap();
        fs::write(profile.join(".cargo-build-lock"), b"").unwrap();
        let cargo = File::options().read(true).write(true).open(profile.join(".cargo-build-lock")).unwrap();
        cargo.lock().unwrap();
        assert!(try_lock_cargo(profile).unwrap().is_none());
        drop(cargo);
        let held = try_lock_cargo(profile).unwrap().expect("nothing holds the locks");
        // Cargo would now wait for cargo-gc.
        let cargo = File::options().read(true).write(true).open(profile.join(".cargo-lock")).unwrap();
        assert!(matches!(cargo.try_lock(), Err(TryLockError::WouldBlock)));
        drop(held);
        cargo.try_lock().unwrap();
    }

    /// A build-dir an older Cargo built has `.cargo-lock` only; Cargo 1.99 and newer build
    /// there holding `.cargo-build-lock`, which they create.
    #[test]
    fn a_cargo_lock_file_that_is_missing_is_created_and_held() {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path();
        fs::write(profile.join(".cargo-lock"), b"").unwrap();
        let held = try_lock_cargo(profile).unwrap().expect("nothing holds the locks");
        for name in CARGO_LOCKS {
            let cargo = File::options().read(true).write(true).create(true).truncate(false).open(profile.join(name));
            assert!(matches!(cargo.unwrap().try_lock(), Err(TryLockError::WouldBlock)), "{name}");
        }
        drop(held);
        assert_eq!(fs::read(profile.join(".cargo-build-lock")).unwrap(), b"", "an empty lock file, as Cargo's");
    }
}
