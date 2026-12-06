//! Collecting one profile directory: observe what a run used, plan, and remove.

use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::hash::{Hash, Hasher};
use std::io;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::fingerprint::{self, Fingerprint};
use crate::layout::{self, ArtifactId, DiskArtifact, UnitId};
use crate::lockfile;
use crate::objects;
use crate::outdated::{self, Cache, Current, PackageVersion, UnitFacts};
use crate::state::{self, GcDir, Measured, State};
use crate::store::{Generation, Observation, Retention};

/// How to collect.
#[derive(Debug, Clone, Copy)]
pub struct Settings {
    pub retention: Retention,
    pub dry_run: bool,
}

/// What a wrapped Cargo command showed about one profile directory.
#[derive(Debug, Clone)]
pub struct RunEvidence {
    /// The units Cargo consulted.
    pub used: BTreeSet<ArtifactId>,
    /// Their package versions, as far as Cargo's log named them.
    pub packages: BTreeMap<UnitId, PackageVersion>,
    /// The lock files the run built from.
    pub lockfiles: BTreeSet<PathBuf>,
    pub started_at: SystemTime,
}

/// An artifact that was, or would be, removed.
#[derive(Debug, Clone)]
pub struct Removal {
    pub artifact: ArtifactId,
    pub bytes: u64,
    pub why: Why,
}

/// Why an artifact is removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    /// No run of the last `--keep` generations used it, or it is past the size cap.
    Aged(LastUsed),
    /// It was built from package versions or by a toolchain current builds no longer use.
    Outdated,
    /// An incremental cache beyond those its crate's units left can use.
    ExtraCache,
}

/// When a removed artifact was last used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LastUsed {
    GenerationsAgo(u64),
    /// No run cargo-gc observed used it.
    Never,
}

/// The object files of earlier rustc invocations in one unit that was kept.
#[derive(Debug, Clone)]
pub struct Superseded {
    pub unit: UnitId,
    pub files: Vec<PathBuf>,
    /// What removing them frees: hard links to files that stay free nothing.
    pub bytes: u64,
}

/// What collecting a profile directory did.
#[derive(Debug)]
pub struct Report {
    pub profile: PathBuf,
    pub generation: Generation,
    /// Artifacts left in the profile directory.
    pub kept: usize,
    /// What was removed, or would be with `dry_run`.
    pub removals: Vec<Removal>,
    /// Superseded object files removed, or that would be, from units that were kept.
    pub superseded: Vec<Superseded>,
    /// Removal was due but Cargo held the profile directory.
    pub busy: bool,
    pub dry_run: bool,
    pub warnings: Vec<String>,
}

/// Collects `profile`, recording what `run` used, if it was a wrapped command.
///
/// Every artifact written since the previous run looked counts as used too: that covers
/// builds that did not go through cargo-gc, as far as they rebuilt something.
pub fn collect_profile(profile: &Path, run: Option<&RunEvidence>, settings: Settings) -> io::Result<Report> {
    // Anything unknown is left alone: only a directory Cargo builds into is collected.
    if !layout::is_profile_dir(profile) {
        return Err(io::Error::other(format!("{} is not a directory Cargo builds into", profile.display())));
    }
    let gc_dir = GcDir::of(profile);
    if settings.dry_run {
        return dry_run(profile, &gc_dir, run, settings.retention);
    }
    gc_dir.create()?;
    let _state_lock = gc_dir.lock()?;
    let mut warnings = Vec::new();
    let mut state = load_state(&gc_dir, &mut warnings);

    // Hold Cargo's locks from before looking at the disk until removed artifacts are moved
    // away, so no build can start using one in between.
    let cargo_locks = state::try_lock_cargo(profile)?;
    let looked_at = SystemTime::now();
    let disk = scan_disk(profile)?;
    let scope = recompiled_since(&disk, run.and(state.observed_at));
    let Plan { mut removals, checked } = state.observe_and_plan(profile, &disk, run, settings.retention);
    let superseded = plan_superseded(profile, &removals, objects_scope(&scope))?;
    state.observed_at = Some(looked_at);
    let generation = state.store.generation();
    let report = |removals, superseded, kept, busy, warnings| Report {
        profile: profile.into(),
        generation,
        kept,
        removals,
        superseded,
        busy,
        dry_run: false,
        warnings,
    };

    let due = !removals.is_empty() || !superseded.is_empty();
    let busy = cargo_locks.is_none() && due;
    let Some(cargo_locks) = cargo_locks.filter(|_| due) else {
        state.outdated_checked = if busy { None } else { checked };
        state.save(&gc_dir.state_file())?;
        return Ok(report(removals, superseded, disk.len(), busy, warnings));
    };

    let trash = Trash::new(gc_dir.trash());
    let planned: Vec<ArtifactId> = removals.iter().map(|removal| removal.artifact.clone()).collect();
    let removed = move_to_trash(&planned, &disk, &trash, &mut warnings);
    let superseded = remove_superseded(superseded, &mut warnings);
    drop(cargo_locks);
    let all_removed = removals.iter().all(|removal| removed.contains(&removal.artifact));
    state.outdated_checked = if all_removed { checked } else { None };
    removals.retain(|removal| removed.contains(&removal.artifact));
    state.store.forget(&removed);
    state.sizes.retain(|artifact, _| !removed.contains(artifact));
    state.save(&gc_dir.state_file())?;
    if let Err(err) = trash.empty() {
        warnings.push(format!("could not empty {}: {err}", trash.dir.display()));
    }
    remove_empty_package_dirs(profile, &removed);
    Ok(report(removals, superseded, disk.len() - removed.len(), false, warnings))
}

/// What collecting would remove, without writing anything. A profile directory cargo-gc
/// never saw plans as its first run would.
fn dry_run(profile: &Path, gc_dir: &GcDir, run: Option<&RunEvidence>, retention: Retention) -> io::Result<Report> {
    let _state_lock = if gc_dir.exists() { Some(gc_dir.lock()?) } else { None };
    let mut warnings = Vec::new();
    let mut state = load_state(gc_dir, &mut warnings);
    let disk = scan_disk(profile)?;
    let scope = recompiled_since(&disk, run.and(state.observed_at));
    let removals = state.observe_and_plan(profile, &disk, run, retention).removals;
    let superseded = plan_superseded(profile, &removals, objects_scope(&scope))?;
    Ok(Report {
        profile: profile.into(),
        generation: state.store.generation(),
        kept: disk.len() - removals.len(),
        removals,
        superseded,
        busy: false,
        dry_run: true,
        warnings,
    })
}

/// The saved state, or an empty one and a warning saying why the saved one was unreadable.
fn load_state(gc_dir: &GcDir, warnings: &mut Vec<String>) -> State {
    let loaded = State::load(&gc_dir.state_file());
    if let Some(problem) = loaded.unreadable {
        warnings.push(format!("started over: the saved state was unreadable ({})", problem.0));
    }
    loaded.state
}

fn scan_disk(profile: &Path) -> io::Result<BTreeMap<ArtifactId, DiskArtifact>> {
    Ok(layout::scan(profile)?.into_iter().map(|artifact| (artifact.id.clone(), artifact)).collect())
}

/// The units written since `since`, which a run compiled; all of them without a time.
fn recompiled_since(disk: &BTreeMap<ArtifactId, DiskArtifact>, since: Option<SystemTime>) -> Option<BTreeSet<UnitId>> {
    let since = since?;
    Some(
        disk.values()
            .filter_map(|artifact| match &artifact.id {
                ArtifactId::Unit(unit) => {
                    artifact.modified.is_some_and(|modified| modified >= since).then(|| unit.clone())
                }
                ArtifactId::Incremental(_) => None,
            })
            .collect(),
    )
}

fn objects_scope(units: &Option<BTreeSet<UnitId>>) -> objects::Scope<'_> {
    units.as_ref().map_or(objects::Scope::All, objects::Scope::Only)
}

/// An artifact due for removal, and why.
struct Due {
    artifact: ArtifactId,
    why: Why,
}

/// What to remove, and the digest to record as checked for outdated units once all of it is.
struct Plan {
    removals: Vec<Removal>,
    checked: Option<u64>,
}

/// How many of a run's most recently compiled units say which toolchain built them: a build
/// rebuilds everything with a new one, so its newest units are built by the one it used.
const TOOLCHAIN_WITNESSES: usize = 8;

/// Recording runs and planning: how a run changes the state, and what follows from it.
impl State {
    /// Records the run, and plans what to remove under `retention`, with sizes.
    fn observe_and_plan(
        &mut self,
        profile: &Path,
        disk: &BTreeMap<ArtifactId, DiskArtifact>,
        run: Option<&RunEvidence>,
        retention: Retention,
    ) -> Plan {
        let observation = observe(disk, run, self.observed_at);
        self.store.observe(&observation, ArtifactId::starts_generation);
        self.sizes.retain(|artifact, _| disk.contains_key(artifact));
        self.packages.retain(|unit, _| disk.contains_key(&ArtifactId::Unit(unit.clone())));
        if let Some(run) = run {
            self.learn(profile, disk, run);
        }
        let current = self.current();
        if retention.max_bytes.is_some() {
            for artifact in disk.values() {
                size_of(artifact, &mut self.sizes);
            }
        }
        let sizes = &self.sizes;
        let aged = self.store.plan(retention, |artifact| sizes.get(artifact).map_or(0, |measured| measured.bytes));
        let generation = self.store.generation();
        let mut planned: Vec<Due> = aged
            .into_iter()
            .map(|artifact| {
                let last_used = if self.store.ever_used(&artifact) {
                    let stamp = self.store.stamp(&artifact).unwrap_or(generation);
                    LastUsed::GenerationsAgo(generation.get() - stamp.get())
                } else {
                    LastUsed::Never
                };
                Due { artifact, why: Why::Aged(last_used) }
            })
            .collect();
        // Outdated units and extra caches follow from which units and caches there are and what
        // is current: while those are as they were when none were left, there are none.
        let inputs = digest(disk.keys(), &current);
        let checked = if self.outdated_checked == Some(inputs) {
            // Removing aged units can leave a crate more caches than units.
            planned.is_empty().then_some(inputs)
        } else {
            let units: Vec<UnitId> = disk
                .keys()
                .filter_map(|artifact| match artifact {
                    ArtifactId::Unit(unit) => Some(unit.clone()),
                    ArtifactId::Incremental(_) => None,
                })
                .collect();
            let fingerprints = fingerprint::read_all(profile, &units);
            planned.extend(plan_outdated(self, &current, disk, &fingerprints, &observation.used, &planned));
            let removed: BTreeSet<&ArtifactId> = planned.iter().map(|due| &due.artifact).collect();
            Some(digest(disk.keys().filter(|artifact| !removed.contains(artifact)), &current))
        };
        let removals = planned
            .into_iter()
            .map(|Due { artifact, why }| Removal { bytes: size_of(&disk[&artifact], &mut self.sizes), why, artifact })
            .collect();
        Plan { removals, checked }
    }

    /// Records what the run showed: its units' package versions, the lock files it built from,
    /// and that they now build with the toolchain its newest units were built by.
    fn learn(&mut self, profile: &Path, disk: &BTreeMap<ArtifactId, DiskArtifact>, run: &RunEvidence) {
        for (unit, package) in &run.packages {
            if disk.contains_key(&ArtifactId::Unit(unit.clone())) {
                self.packages.insert(unit.clone(), package.clone());
            }
        }
        let mut newest: Vec<(Option<SystemTime>, &UnitId)> = run
            .used
            .iter()
            .filter_map(|artifact| match artifact {
                ArtifactId::Unit(unit) => Some((disk.get(artifact)?.modified, unit)),
                ArtifactId::Incremental(_) => None,
            })
            .collect();
        newest.sort_by(|a, b| b.cmp(a));
        let rustc: BTreeSet<u64> = newest
            .iter()
            .take(TOOLCHAIN_WITNESSES)
            .filter_map(|(_, unit)| fingerprint::read(&fingerprint::dir(profile, unit)).rustc)
            .collect();
        for lock in &run.lockfiles {
            let known = self.workspaces.entry(lock.clone()).or_default();
            if !rustc.is_empty() {
                *known = rustc.clone();
            }
        }
    }

    /// What current builds use: the package versions in every lock file a run built from, and
    /// the toolchains their last runs built with. A lock file that is gone no longer counts; if
    /// one cannot be read, or a workspace's toolchain is not known, neither is what is current.
    fn current(&mut self) -> Current {
        let mut packages = Some(BTreeSet::new());
        self.workspaces.retain(|lock, _| match lockfile::read(lock) {
            lockfile::Read::Packages(listed) => {
                if let Some(packages) = packages.as_mut() {
                    packages.extend(listed);
                }
                true
            }
            lockfile::Read::Missing => false,
            lockfile::Read::Unknown => {
                packages = None;
                true
            }
        });
        if self.workspaces.is_empty() {
            return Current::default();
        }
        let rustc = (!self.workspaces.values().any(BTreeSet::is_empty))
            .then(|| self.workspaces.values().flatten().copied().collect());
        Current { packages, rustc }
    }
}

fn digest<'a>(artifacts: impl Iterator<Item = &'a ArtifactId>, current: &Current) -> u64 {
    let mut hasher = DefaultHasher::new();
    for artifact in artifacts {
        artifact.hash(&mut hasher);
    }
    current.hash(&mut hasher);
    hasher.finish()
}

/// The outdated units, and the incremental caches beyond what the units left can use, of
/// what `planned` does not already remove. Nothing `used` is planned.
fn plan_outdated(
    state: &State,
    current: &Current,
    disk: &BTreeMap<ArtifactId, DiskArtifact>,
    fingerprints: &BTreeMap<UnitId, Fingerprint>,
    used: &BTreeSet<ArtifactId>,
    planned: &[Due],
) -> Vec<Due> {
    let planned: BTreeSet<&ArtifactId> = planned.iter().map(|due| &due.artifact).collect();
    let facts: BTreeMap<ArtifactId, UnitFacts> = fingerprints
        .iter()
        .map(|(unit, fingerprint)| {
            let facts = UnitFacts {
                package: state.packages.get(unit).cloned(),
                fingerprint: fingerprint.hash,
                rustc: fingerprint.rustc,
                deps: fingerprint.deps.clone(),
            };
            (ArtifactId::Unit(unit.clone()), facts)
        })
        .collect();
    let outdated: BTreeSet<ArtifactId> =
        outdated::outdated(&facts, current, used).into_iter().filter(|unit| !planned.contains(unit)).collect();

    let mut units_left: BTreeMap<String, usize> = BTreeMap::new();
    for (unit, fingerprint) in fingerprints {
        let artifact = ArtifactId::Unit(unit.clone());
        if let Some(krate) = &fingerprint.krate
            && !planned.contains(&artifact)
            && !outdated.contains(&artifact)
        {
            *units_left.entry(krate.clone()).or_default() += 1;
        }
    }
    let caches: Vec<Cache<ArtifactId>> = disk
        .values()
        .filter_map(|artifact| match &artifact.id {
            ArtifactId::Incremental(name) => (!planned.contains(&artifact.id)).then(|| Cache {
                key: artifact.id.clone(),
                name: name.clone(),
                modified: artifact.modified,
            }),
            ArtifactId::Unit(_) => None,
        })
        .collect();
    let extra = outdated::extra_caches(&caches, &units_left, used);

    let outdated = outdated.into_iter().map(|artifact| Due { artifact, why: Why::Outdated });
    outdated.chain(extra.into_iter().map(|artifact| Due { artifact, why: Why::ExtraCache })).collect()
}

/// What is on disk, and what was used: what the run consulted, and whatever was written
/// after `since`.
fn observe(
    disk: &BTreeMap<ArtifactId, DiskArtifact>,
    run: Option<&RunEvidence>,
    since: Option<SystemTime>,
) -> Observation<ArtifactId> {
    let since = since.or(run.map(|run| run.started_at));
    let written_since = |artifact: &DiskArtifact| match (artifact.modified, since) {
        (Some(modified), Some(since)) => modified >= since,
        _ => false,
    };
    let mut used: BTreeSet<ArtifactId> =
        disk.values().filter(|artifact| written_since(artifact)).map(|artifact| artifact.id.clone()).collect();
    if let Some(run) = run {
        used.extend(run.used.iter().cloned());
    }
    Observation { present: disk.keys().cloned().collect(), used }
}

/// The bytes `artifact` takes on disk, from `sizes` if it was not written since it was
/// measured, and measured otherwise.
fn size_of(artifact: &DiskArtifact, sizes: &mut BTreeMap<ArtifactId, Measured>) -> u64 {
    let modified_ns = artifact.modified.and_then(state::unix_nanos);
    if let Some(measured) = sizes.get(&artifact.id)
        && measured.modified_ns.is_some()
        && measured.modified_ns == modified_ns
    {
        return measured.bytes;
    }
    let bytes = artifact.paths.iter().map(|path| disk_usage(path)).sum();
    sizes.insert(artifact.id.clone(), Measured { bytes, modified_ns });
    bytes
}

/// The bytes allocated to `path` and everything under it. Clones and hard links are counted
/// once per path, so this can be more than removing them frees.
fn disk_usage(path: &Path) -> u64 {
    let Ok(metadata) = fs::symlink_metadata(path) else { return 0 };
    let own = allocated(&metadata);
    if !metadata.is_dir() {
        return own;
    }
    let Ok(entries) = fs::read_dir(path) else { return own };
    own + entries.flatten().map(|entry| disk_usage(&entry.path())).sum::<u64>()
}

#[cfg(unix)]
fn allocated(metadata: &fs::Metadata) -> u64 {
    metadata.blocks() * 512
}

/// Windows reports no allocation without opening each file, so this is the file's length.
#[cfg(not(unix))]
fn allocated(metadata: &fs::Metadata) -> u64 {
    metadata.len()
}

/// The superseded object files in units that stay: those of removed units go with them.
fn plan_superseded(profile: &Path, removals: &[Removal], scope: objects::Scope) -> io::Result<Vec<Superseded>> {
    let removed: BTreeSet<&UnitId> = removals
        .iter()
        .filter_map(|removal| match &removal.artifact {
            ArtifactId::Unit(unit) => Some(unit),
            ArtifactId::Incremental(_) => None,
        })
        .collect();
    Ok(objects::scan(profile, scope)?
        .into_iter()
        .filter(|unit| !removed.contains(&unit.unit))
        .filter_map(|unit| {
            let files: Vec<PathBuf> =
                objects::superseded(&unit).into_iter().map(|object| object.path.clone()).collect();
            if files.is_empty() {
                return None;
            }
            let bytes = objects::freed_bytes(&files.iter().map(PathBuf::as_path).collect::<Vec<_>>());
            Some(Superseded { unit: unit.unit, files, bytes })
        })
        .collect())
}

/// Deletes superseded object files. Cargo never reads them, so each file can go on its own;
/// a unit where any could not counts as freeing nothing, so the report never overstates.
fn remove_superseded(planned: Vec<Superseded>, warnings: &mut Vec<String>) -> Vec<Superseded> {
    planned
        .into_iter()
        .filter_map(|mut set| {
            let mut failed = 0;
            set.files.retain(|path| match fs::remove_file(path) {
                Ok(()) => true,
                Err(err) if err.kind() == io::ErrorKind::NotFound => false,
                Err(err) => {
                    if failed == 0 {
                        warnings.push(format!("left object files of {} behind: {}: {err}", set.unit, path.display()));
                    }
                    failed += 1;
                    false
                }
            });
            if failed > 0 {
                set.bytes = 0;
            }
            (!set.files.is_empty()).then_some(set)
        })
        .collect()
}

/// Moves each planned artifact into the trash, its fingerprint first. Returns the artifacts
/// Cargo no longer sees: those whose first path moved.
fn move_to_trash(
    plan: &[ArtifactId],
    disk: &BTreeMap<ArtifactId, DiskArtifact>,
    trash: &Trash,
    warnings: &mut Vec<String>,
) -> BTreeSet<ArtifactId> {
    let mut removed = BTreeSet::new();
    for artifact in plan {
        let mut paths = disk[artifact].paths.iter();
        let Some(first) = paths.next() else { continue };
        if let Err(err) = trash.take(first) {
            warnings.push(format!("kept {artifact}: could not move {}: {err}", first.display()));
            continue;
        }
        removed.insert(artifact.clone());
        for path in paths {
            if let Err(err) = trash.take(path) {
                warnings.push(format!("left {} behind: {err}", path.display()));
            }
        }
    }
    removed
}

/// `build/<package>/` directories that removing split units left empty.
fn remove_empty_package_dirs(profile: &Path, removed: &BTreeSet<ArtifactId>) {
    let packages: BTreeSet<&str> = removed
        .iter()
        .filter_map(|artifact| match artifact {
            ArtifactId::Unit(unit) => (unit.layout == layout::Layout::Split).then_some(unit.package.as_str()),
            ArtifactId::Incremental(_) => None,
        })
        .collect();
    for package in packages {
        // Fails, as it should, when the directory still has units.
        let _ = fs::remove_dir(profile.join("build").join(package));
    }
}

/// `<profile>/.cargo-gc/trash/`: removing an artifact is one rename into it, and deleting
/// its contents can wait until Cargo's locks are released.
struct Trash {
    dir: PathBuf,
    next: std::cell::Cell<u64>,
}

impl Trash {
    fn new(dir: PathBuf) -> Self {
        Self { dir, next: std::cell::Cell::new(0) }
    }

    fn take(&self, path: &Path) -> io::Result<()> {
        fs::create_dir_all(&self.dir)?;
        loop {
            let n = self.next.get();
            self.next.set(n + 1);
            let destination = self.dir.join(format!("{}-{n}", std::process::id()));
            if fs::symlink_metadata(&destination).is_ok() {
                continue;
            }
            return fs::rename(path, destination);
        }
    }

    /// Deletes everything in the trash, including what an interrupted run left there.
    fn empty(&self) -> io::Result<()> {
        match fs::remove_dir_all(&self.dir) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOCK: &str = "version = 4\n\n[[package]]\nname = \"itoa\"\nversion = \"1.0.19\"\n";

    fn state_with(locks: &[(&Path, &[u64])]) -> State {
        let mut state = State::default();
        for (lock, rustc) in locks {
            state.workspaces.insert(lock.to_path_buf(), rustc.iter().copied().collect());
        }
        state
    }

    #[test]
    fn what_is_current_comes_from_every_lock_file_and_toolchain() {
        let dir = tempfile::tempdir().unwrap();
        let (one, two) = (dir.path().join("one.lock"), dir.path().join("two.lock"));
        fs::write(&one, LOCK).unwrap();
        fs::write(&two, LOCK.replace("itoa", "memchr")).unwrap();
        let mut state = state_with(&[(&one, &[7]), (&two, &[8])]);
        let current = state.current();
        let names: BTreeSet<String> = current.packages.unwrap().into_iter().map(|p| p.name).collect();
        assert_eq!(names, BTreeSet::from(["itoa".to_owned(), "memchr".to_owned()]));
        assert_eq!(current.rustc, Some(BTreeSet::from([7, 8])));
    }

    #[test]
    fn a_directory_cargo_does_not_build_into_is_not_collected() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("incremental/notes-2024")).unwrap();
        let settings = Settings { retention: Retention::default(), dry_run: false };
        assert!(collect_profile(dir.path(), None, settings).is_err());
        assert!(dir.path().join("incremental/notes-2024").is_dir());
        assert!(!dir.path().join(".cargo-gc").exists());
    }

    #[test]
    fn a_lock_file_that_is_gone_stops_counting() {
        let dir = tempfile::tempdir().unwrap();
        let (kept, gone) = (dir.path().join("kept.lock"), dir.path().join("gone.lock"));
        fs::write(&kept, LOCK).unwrap();
        let mut state = state_with(&[(&kept, &[7]), (&gone, &[8])]);
        let current = state.current();
        assert_eq!(current.packages.map(|packages| packages.len()), Some(1));
        assert_eq!(current.rustc, Some(BTreeSet::from([7])));
        assert!(!state.workspaces.contains_key(&gone));
        assert_eq!(State::default().current(), Current::default());
    }

    #[test]
    fn what_is_not_known_makes_nothing_current_to_compare_with() {
        let dir = tempfile::tempdir().unwrap();
        let (lock, unreadable) = (dir.path().join("Cargo.lock"), dir.path().join("unreadable"));
        fs::write(&lock, LOCK).unwrap();
        fs::create_dir(&unreadable).unwrap();
        // A lock file that cannot be read could list anything.
        let mut state = state_with(&[(&lock, &[7]), (&unreadable, &[7])]);
        assert_eq!(state.current().packages, None);
        // Nor is a toolchain known for a workspace no run has shown one for.
        let other = dir.path().join("other.lock");
        fs::write(&other, LOCK).unwrap();
        let mut state = state_with(&[(&lock, &[7]), (&other, &[])]);
        assert_eq!(state.current().rustc, None);
    }
}
